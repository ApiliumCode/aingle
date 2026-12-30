// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

#[path = "../dblp/build.rs"]
mod builder;

use aingle_cortex::sparql::native::{federation::partition, Snapshot};
use flate2::{write::GzEncoder, Compression};
use std::{
    fs::{self, File},
    io::{self, BufRead, BufReader, BufWriter, Read, Write},
    path::Path,
};

/// Stream one canonical RDF graph into independent, nonempty PSO/POS indexes.
/// Only a completed build publishes the ordered list of trusted digests.
pub fn build(input: &Path, dir: &Path, width: usize) -> io::Result<Vec<String>> {
    if !(1..=16).contains(&width) {
        return Err(io::Error::other("expected 1 to 16 partitions"));
    }
    let mut source = BufReader::new(File::open(input)?);
    fs::create_dir(dir)?;
    let mut outputs = (0..width)
        .map(|i| {
            File::create_new(dir.join(format!("{i}.nt.gz")))
                .map(|file| GzEncoder::new(BufWriter::new(file), Compression::fast()))
        })
        .collect::<io::Result<Vec<_>>>()?;
    let mut line = String::new();
    loop {
        line.clear();
        let size = source.by_ref().take(1_048_577).read_line(&mut line)?;
        if size == 0 {
            break;
        }
        if size > 1_048_576 {
            return Err(io::Error::other("N-Triples line exceeds 1 MiB"));
        }
        let text = line.trim();
        if text.is_empty() || text.starts_with('#') {
            continue;
        }
        let triple = text.parse::<oxrdf::Triple>().map_err(io::Error::other)?;
        let slot = partition(&triple.subject.to_string(), width)?;
        writeln!(outputs[slot], "{triple} .")?;
    }
    let mut digests = Vec::new();
    for (i, out) in outputs.into_iter().enumerate() {
        out.finish()?.flush()?;
        let path = dir.join(format!("index-{i}"));
        builder::run(&path, &dir.join(format!("{i}.nt.gz")), usize::MAX);
        let db = Snapshot::open(&path)?;
        if db.count == 0 {
            return Err(io::Error::other("empty partition, reduce the width"));
        }
        digests.push(db.digest.to_hex().to_string());
    }
    fs::write(dir.join("digests.json"), serde_json::to_vec(&digests)?)?;
    Ok(digests)
}
