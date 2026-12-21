// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! Build a predicate-partitioned PSO/POS snapshot using bounded external sorting.
//! Input is the pinned DBLP N-Triples serialization (one space between terms).
use flate2::read::MultiGzDecoder;
use rayon::prelude::*;
use rustc_hash::FxHashMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::path::Path;
use std::sync::{
    atomic::{AtomicU32, AtomicUsize, Ordering::Relaxed},
    Mutex,
};
use std::time::Instant;

use aingle_cortex::sparql::native::{shard, SHARDS};
pub fn split(line: &[u8]) -> [&[u8]; 3] {
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    let line = line
        .strip_suffix(b" .")
        .expect("unexpected DBLP line ending");
    let mut words = line.splitn(3, |c| *c == b' ');
    [
        words.next().unwrap(),
        words.next().unwrap(),
        words.next().unwrap(),
    ]
}

fn writer(path: impl AsRef<Path>) -> BufWriter<File> {
    BufWriter::with_capacity(256 * 1024, File::create_new(path).unwrap())
}
fn encode(dir: &Path, file: &Path, limit: usize) {
    fs::create_dir(dir).expect("use a new snapshot directory");
    let temp = dir.join("tmp");
    fs::create_dir(&temp).unwrap();
    let start = Instant::now();
    let shards: Vec<_> = (0..SHARDS)
        .map(|i| Mutex::new(writer(temp.join(format!("lex{i}")))))
        .collect();
    let edges = Mutex::new(writer(temp.join("edges")));
    let n = AtomicU32::new(0);
    let count = AtomicUsize::new(0);
    let source: Box<dyn Read + Send> = if file == Path::new("-") {
        Box::new(std::io::stdin())
    } else {
        Box::new(File::open(file).unwrap())
    };
    let mut input = BufReader::with_capacity(
        1024 * 1024,
        MultiGzDecoder::new(BufReader::with_capacity(1024 * 1024, source)),
    );
    let mut remaining = limit;
    std::iter::from_fn(|| {
        if remaining == 0 {
            return None;
        }
        let mut buf = Vec::with_capacity(16 * 1024 * 1024 + 64 * 1024);
        input
            .by_ref()
            .take(16 * 1024 * 1024)
            .read_to_end(&mut buf)
            .unwrap();
        if buf.is_empty() {
            return None;
        }
        if buf.last() != Some(&b'\n') {
            input.read_until(b'\n', &mut buf).unwrap();
        }
        if remaining < buf.len() {
            if let Some((end, _)) = buf
                .iter()
                .enumerate()
                .filter(|(_, b)| **b == b'\n')
                .nth(remaining - 1)
            {
                buf.truncate(end + 1);
            }
        }
        remaining = remaining.saturating_sub(buf.iter().filter(|c| **c == b'\n').count());
        Some(buf)
    })
    .par_bridge()
    .for_each(|buf| {
        let mut local = FxHashMap::<&[u8], u32>::default();
        local.reserve(100_000);
        let mut triples = Vec::with_capacity(140_000);
        for line in buf
            .split(|c| *c == b'\n')
            .filter(|l| !l.is_empty() && l[0] != b'#')
        {
            triples.push(split(line).map(|term| {
                let len = local.len() as u32;
                *local.entry(term).or_insert(len)
            }));
        }
        let base = n.fetch_add(local.len() as u32, Relaxed);
        assert!(base.checked_add(local.len() as u32).is_some());
        let mut buckets = vec![Vec::<u8>::new(); SHARDS];
        for (term, slot) in local {
            let b = &mut buckets[shard(term)];
            b.extend_from_slice(&(slot + base).to_le_bytes());
            b.extend_from_slice(&(term.len() as u32).to_le_bytes());
            b.extend_from_slice(term);
        }
        for (i, b) in buckets.into_iter().enumerate() {
            shards[i].lock().unwrap().write_all(&b).unwrap();
        }
        for t in &mut triples {
            for v in t {
                *v += base;
            }
        }
        edges
            .lock()
            .unwrap()
            .write_all(bytemuck::cast_slice(&triples))
            .unwrap();
        let prev = count.fetch_add(triples.len(), Relaxed);
        if prev / 10_000_000 != (prev + triples.len()) / 10_000_000 {
            eprintln!(
                "input {} lines {:.1}s",
                prev + triples.len(),
                start.elapsed().as_secs_f64()
            );
        }
    });
    for b in shards {
        b.into_inner().unwrap().flush().unwrap();
    }
    edges.into_inner().unwrap().flush().unwrap();
    fs::write(temp.join("slots"), n.load(Relaxed).to_string()).unwrap();
    fs::write(dir.join("lines"), count.load(Relaxed).to_string()).unwrap();
}

// Each term is resolved by full byte equality. Hashes only choose a shard.
// Term IDs are local to the snapshot and never replace AIngle TripleIds.
fn dictionary(dir: &Path) {
    let temp = dir.join("tmp");
    let slots: usize = fs::read_to_string(temp.join("slots"))
        .unwrap()
        .parse()
        .unwrap();
    let ids: Vec<_> = (0..slots).map(|_| AtomicU32::new(0)).collect();
    let terms: usize = (0..SHARDS)
        .into_par_iter()
        .map(|shard| {
            let buf = fs::read(temp.join(format!("lex{shard}"))).unwrap();
            let mut rows = Vec::new();
            let mut rest = &buf[..];
            while !rest.is_empty() {
                let index = u32::from_le_bytes(rest[..4].try_into().unwrap());
                let len = u32::from_le_bytes(rest[4..8].try_into().unwrap()) as usize;
                rows.push((&rest[8..8 + len], index));
                rest = &rest[8 + len..];
            }
            rows.sort_unstable_by(|a, b| a.0.cmp(b.0));
            let mut text = writer(dir.join(format!("{shard}.nt")));
            let mut offsets = vec![0u32];
            let mut last = &[][..];
            for (term, slot) in rows {
                if last != term {
                    text.write_all(term).unwrap();
                    offsets.push(
                        offsets
                            .last()
                            .unwrap()
                            .checked_add(term.len() as u32)
                            .unwrap(),
                    );
                    last = term;
                }
                let rank = offsets.len() - 2;
                assert!(rank < 1 << 24);
                ids[slot as usize].store(((shard as u32) << 24) | rank as u32, Relaxed);
            }
            text.flush().unwrap();
            fs::write(
                dir.join(format!("{shard}.offsets")),
                bytemuck::cast_slice(&offsets),
            )
            .unwrap();
            offsets.len() - 1
        })
        .sum();
    eprintln!("{terms} distinct terms");
    let mut edges = BufReader::new(File::open(temp.join("edges")).unwrap());
    let mut columns = FxHashMap::default();
    let mut buf = vec![[0u32; 3]; 256 * 1024];
    let mut left = edges.get_ref().metadata().unwrap().len() as usize / 12;
    while left > 0 {
        let n = left.min(buf.len());
        edges
            .read_exact(bytemuck::cast_slice_mut(&mut buf[..n]))
            .unwrap();
        for row in &buf[..n] {
            let [s, p, o] = row.map(|slot| ids[slot as usize].load(Relaxed));
            let out = columns
                .entry(p)
                .or_insert_with(|| writer(temp.join(format!("{p}.raw"))));
            out.write_all(&(((s as u64) << 32) | o as u64).to_le_bytes())
                .unwrap();
        }
        left -= n;
    }
    for f in columns.values_mut() {
        f.flush().unwrap();
    }
    fs::write(
        temp.join("predicates"),
        serde_json::to_vec(&columns.keys().collect::<Vec<_>>()).unwrap(),
    )
    .unwrap();
}

fn sort(dir: &Path) {
    let temp = dir.join("tmp");
    let mut ps: Vec<u32> =
        serde_json::from_slice(&fs::read(temp.join("predicates")).unwrap()).unwrap();
    ps.sort_unstable();
    let total: usize = ps
        .par_iter()
        .map(|p| {
            let mut file = File::open(temp.join(format!("{p}.raw"))).unwrap();
            let mut edges = vec![0u64; file.metadata().unwrap().len() as usize / 8];
            file.read_exact(bytemuck::cast_slice_mut(&mut edges))
                .unwrap();
            edges.sort_unstable();
            edges.dedup();
            fs::write(dir.join(format!("{p}.pso")), bytemuck::cast_slice(&edges)).unwrap();
            for edge in &mut edges {
                *edge = edge.rotate_left(32);
            }
            edges.sort_unstable();
            fs::write(dir.join(format!("{p}.pos")), bytemuck::cast_slice(&edges)).unwrap();
            edges.len()
        })
        .sum();
    eprintln!("{} predicates, {total} indexed triples", ps.len());
    fs::write(dir.join("count"), total.to_string()).unwrap();
    fs::write(dir.join("predicates"), serde_json::to_vec(&ps).unwrap()).unwrap();
}

pub fn run(dir: &Path, file: &Path, limit: usize) {
    const { assert!(cfg!(target_endian = "little")) };
    let start = Instant::now();
    if !dir.join("tmp/slots").is_file() {
        encode(dir, file, limit);
    }
    eprintln!("encoded {:.2}s", start.elapsed().as_secs_f64());
    if !dir.join("tmp/predicates").is_file() {
        dictionary(dir);
    }
    eprintln!("dictionary {:.2}s", start.elapsed().as_secs_f64());
    assert!(!dir.join("predicates").is_file());
    sort(dir);
    eprintln!("complete {:.2}s", start.elapsed().as_secs_f64());
}
