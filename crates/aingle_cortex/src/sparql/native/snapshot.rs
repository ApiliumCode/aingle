// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: MPL-2.0

//! Memory mapped PSO/POS indexes. The first 8 bits of a snapshot-local ID
//! identify a dictionary shard, the low 24 its rank within the shard.
use super::{shard, SHARDS};
use memmap2::Mmap;
use oxrdf::Term;
use rayon::prelude::*;
use rustc_hash::FxHashMap;
use spareval::{InternalQuad, QueryableDataset};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io;
use std::path::Path;
use std::sync::Arc;
#[cfg(feature = "dag")]
mod overlay;

fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}
fn map(path: impl AsRef<Path>) -> io::Result<Mmap> {
    let file = File::open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(invalid("expected a regular index file"));
    }
    if metadata.len() == 0 {
        return Err(invalid("empty index component"));
    }
    // SAFETY: the operator must keep the published directory immutable
    // for the lifetime of the mapping. The builder creates new files only.
    // File-backed mappings require unsafe even for a read-only file.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    unsafe { Mmap::map(&file) }
}
struct Dictionary {
    offsets: Mmap,
    text: Option<Mmap>,
}
impl Dictionary {
    fn len(&self) -> usize {
        self.offsets.len() / 4 - 1
    }
    fn get(&self, rank: usize) -> &[u8] {
        let offsets: &[u32] = bytemuck::cast_slice(&self.offsets);
        &self.text.as_deref().unwrap_or_default()
            [offsets[rank] as usize..offsets[rank + 1] as usize]
    }
}
#[derive(Clone)]
pub(super) struct StringStats {
    pub min: u32,
    pub max: u32,
    pub chars: u64,
    pub plain: bool,
    pub languages: Option<BTreeMap<String, u64>>,
}

#[derive(Clone)]
pub struct Column {
    pso: Arc<Mmap>,
    pos: Arc<Mmap>,
    pub distinct: [usize; 2],
    pub(super) strings: Option<StringStats>,
    pub histogram: Option<Vec<(u32, u64)>>,
}
impl Column {
    pub fn rows(&self, reverse: bool) -> &[u64] {
        bytemuck::cast_slice(if reverse {
            &self.pos[..]
        } else {
            &self.pso[..]
        })
    }
    fn select(&self, s: Option<u32>, o: Option<u32>) -> (&[u64], bool) {
        let rev = s.is_none() && o.is_some();
        let data = self.rows(rev);
        let Some(k) = s.or(o) else { return (data, rev) };
        let base = (k as u64) << 32;
        let (lo, hi) = match (s, o) {
            (Some(_), Some(b)) => (base + b as u64, base + b as u64),
            _ => (base, base | 0xffff_ffff),
        };
        let start = data.partition_point(|&v| v < lo);
        let end = data.partition_point(|&v| v <= hi);
        (&data[start..end], rev)
    }
}
pub struct Snapshot {
    #[cfg(feature = "dag")]
    pub(super) route: std::sync::Mutex<Option<super::route::Projection>>,
    #[cfg(feature = "dag")]
    pub(super) signature_tree: std::sync::OnceLock<Option<super::signature::Tree>>,
    dict: Arc<Vec<Dictionary>>,
    extension: Vec<String>,
    pub columns: BTreeMap<u32, Column>,
    pub count: usize,
    pub digest: blake3::Hash,
    aliases: std::collections::HashMap<String, u32>,
    pub distinct: [usize; 2],
    pub profiles: FxHashMap<Vec<(u32, u32)>, u64>,
}

// Exact predicate multiplicities per subject. Subjects with identical
// profiles are interchangeable only when the query needs no object values.
// Build one shard at a time per worker to bound the temporary allocation.
fn profiles(
    dict: &[Dictionary],
    columns: &BTreeMap<u32, Column>,
) -> FxHashMap<Vec<(u32, u32)>, u64> {
    (0..128usize)
        .into_par_iter()
        .map(|shard| {
            let lists: Vec<_> = columns
                .iter()
                .filter_map(|(&p, c)| {
                    let rows = c.rows(false);
                    let start = rows.partition_point(|x| *x >> 56 < shard as u64);
                    let end = rows.partition_point(|x| *x >> 56 <= shard as u64);
                    (end > start).then_some((p, &rows[start..end]))
                })
                .collect();
            let mut offsets = vec![0usize; dict[shard].len() + 1];
            for &(_, rows) in &lists {
                for (id, _) in super::counts::runs(rows) {
                    offsets[(id & 0xffffff) as usize] += 1;
                }
            }
            let mut end = 0;
            for v in &mut offsets {
                end += *v;
                *v = end;
            }
            let mut entries = vec![(0u32, 0u32); end];
            for (p, rows) in lists.into_iter().rev() {
                for (id, n) in super::counts::runs(rows) {
                    let i = &mut offsets[(id & 0xffffff) as usize];
                    *i -= 1;
                    entries[*i] = (p, u32::try_from(n).unwrap());
                }
            }
            let mut groups = FxHashMap::<Vec<(u32, u32)>, u64>::default();
            for span in offsets.windows(2) {
                let profile = &entries[span[0]..span[1]];
                if profile.is_empty() {
                    continue;
                }
                if let Some(n) = groups.get_mut(profile) {
                    *n += 1;
                } else {
                    groups.insert(profile.to_vec(), 1);
                }
            }
            groups
        })
        .reduce(FxHashMap::default, |mut a, b| {
            for (key, n) in b {
                *a.entry(key).or_default() += n;
            }
            a
        })
}
impl Snapshot {
    /// Open an immutable directory generated by the PSO/POS builder.
    /// Pin the digest from the trusted build before exposing it over HTTP.
    pub fn open(dir: &Path) -> io::Result<Self> {
        if cfg!(target_endian = "big") || usize::BITS < 64 {
            return Err(invalid("native index v1 requires 64-bit little endian"));
        }
        let ps: Vec<u32> = serde_json::from_slice(&fs::read(dir.join("predicates"))?)?;
        if !ps.windows(2).all(|w| w[0] < w[1]) {
            return Err(invalid("unordered predicate ids"));
        }
        let mut digest = blake3::Hasher::new();
        digest.update(b"aingle.pso-pos.v1\0");
        let mut aliases = Vec::new();
        let dict: Vec<_> = (0..SHARDS)
            .into_par_iter()
            .map(|i| -> io::Result<_> {
                let offsets = map(dir.join(format!("{i}.offsets")))?;
                let ranks: &[u32] = bytemuck::try_cast_slice(&offsets)
                    .map_err(|_| invalid("invalid dictionary offsets"))?;
                let path = dir.join(format!("{i}.nt"));
                let len = fs::metadata(&path)?.len();
                if ranks.first() != Some(&0)
                    || ranks.len() > (1 << 24) + 1
                    || ranks.last().copied().map(u64::from) != Some(len)
                    || !ranks.windows(2).all(|w| w[0] < w[1])
                {
                    return Err(invalid("dictionary bounds"));
                }
                let text = if len == 0 { None } else { Some(map(path)?) };
                let d = Dictionary { offsets, text };
                let mut aliases = Vec::new();
                for j in 0..d.len() {
                    let b = d.get(j);
                    if !matches!(b.first(), Some(b'<' | b'_' | b'"'))
                        || shard(b) != i
                        || (j > 0 && d.get(j - 1) >= b)
                    {
                        return Err(invalid("invalid dictionary order, type or encoding"));
                    }
                    // Validate RDF syntax before the first request. SPARQL constants
                    // use canonical spelling even if N-Triples used Unicode escapes.
                    let text = std::str::from_utf8(b).map_err(|_| invalid("invalid UTF-8"))?;
                    let term = text
                        .parse::<Term>()
                        .map_err(|_| invalid("invalid RDF term"))?;
                    if b.contains(&b'\\') || (i >= 128 && !b.ends_with(b"\"")) {
                        let canonical = term.to_string();
                        if canonical != text {
                            aliases.push((canonical, ((i as u32) << 24) | j as u32));
                        }
                    }
                }
                let hashes = [
                    blake3::hash(&d.offsets),
                    blake3::hash(d.text.as_deref().unwrap_or_default()),
                ];
                Ok((d, hashes, aliases))
            })
            .collect::<io::Result<Vec<_>>>()?
            .into_iter()
            .map(|(d, h, alt)| {
                aliases.extend(alt);
                for hash in h {
                    digest.update(hash.as_bytes());
                }
                d
            })
            .collect();
        let valid = |id: u32| {
            dict.get((id >> 24) as usize)
                .is_some_and(|d| ((id & 0xffffff) as usize) < d.len())
        };
        let parts = ps
            .into_par_iter()
            .map(|p| -> io::Result<_> {
                if !valid(p) || p >= 0x40000000 {
                    return Err(invalid("invalid predicate"));
                }
                let c = Column {
                    pso: Arc::new(map(dir.join(format!("{p}.pso")))?),
                    pos: Arc::new(map(dir.join(format!("{p}.pos")))?),
                    distinct: [0; 2],
                    strings: None,
                    histogram: None,
                };
                if c.pso.len() != c.pos.len() || !c.pso.len().is_multiple_of(8) {
                    return Err(invalid("inconsistent PSO/POS lengths"));
                }
                for rev in [false, true] {
                    let mut prev = None;
                    for &pair in c.rows(rev) {
                        let x = if rev { pair.rotate_left(32) } else { pair };
                        if prev.is_some_and(|k| k >= pair)
                            || x >> 63 != 0
                            || !valid((x >> 32) as u32)
                            || !valid(x as u32)
                        {
                            return Err(invalid("invalid posting order or term id"));
                        }
                        prev = Some(pair);
                    }
                }
                let hashes = [blake3::hash(&c.pso), blake3::hash(&c.pos)];
                Ok((p, c, hashes))
            })
            .collect::<io::Result<Vec<_>>>()?;
        let mut columns: BTreeMap<_, _> = parts
            .into_iter()
            .map(|(p, c, h)| {
                digest.update(&p.to_le_bytes());
                for hash in h {
                    digest.update(hash.as_bytes());
                }
                (p, c)
            })
            .collect();
        let count: usize = columns.values().map(|col| col.rows(false).len()).sum();
        if fs::read_to_string(dir.join("count"))?.parse::<usize>().ok() != Some(count) {
            return Err(invalid("triple count mismatch"));
        }
        digest.update(&(count as u64).to_le_bytes());
        let digest = digest.finalize();
        // Build general index statistics once at open. No query corpus or
        // query-specific constants are needed to construct them.
        let mut distinct = [0; 2];
        for (i, total) in distinct.iter_mut().enumerate() {
            let mut seen: Vec<_> = dict
                .iter()
                .map(|d| vec![0u64; d.len().div_ceil(64)])
                .collect();
            for col in columns.values_mut() {
                let mut n = 0;
                let mut freq = Vec::new();
                let mut strings = i == 1;
                let mut bounds: Option<StringStats> = None;
                let mut min = None;
                let mut max = None;
                for (id, m) in super::counts::runs(col.rows(i == 1)) {
                    let rank = (id & 0xffffff) as usize;
                    seen[(id >> 24) as usize][rank / 64] |= 1u64 << (rank & 63);
                    if strings {
                        let b = dict[(id >> 24) as usize].get(rank);
                        let text = std::str::from_utf8(b).map_err(|_| invalid("invalid UTF-8"))?;
                        let literal = (id >= 0x80000000)
                            .then(|| super::literals::lexical(text))
                            .flatten();
                        if let Some((value, language)) = literal {
                            let stats = bounds.get_or_insert_with(|| StringStats {
                                min: id,
                                max: id,
                                chars: 0,
                                plain: true,
                                languages: Some(BTreeMap::new()),
                            });
                            stats.chars += m * value.chars().count() as u64;
                            if let Some(language) = language {
                                stats.plain = false;
                                if let Some(counts) = &mut stats.languages {
                                    *counts.entry(language).or_default() += m;
                                    if counts.len() > 64 {
                                        stats.languages = None;
                                    }
                                }
                            }
                            if stats.plain {
                                if min.as_ref().is_none_or(|v| value < *v) {
                                    min = Some(value.clone());
                                    stats.min = id;
                                }
                                if max.as_ref().is_none_or(|v| value > *v) {
                                    max = Some(value);
                                    stats.max = id;
                                }
                            }
                        } else {
                            strings = false;
                        }
                    }
                    if i == 1 && n < 4096 {
                        freq.push((id, m));
                    }
                    n += 1;
                }
                if strings {
                    col.strings = bounds;
                }
                col.distinct[i] = n;
                if i == 1 && n <= 4096 {
                    col.histogram = Some(freq);
                }
            }
            *total = seen.iter().flatten().map(|x| x.count_ones() as usize).sum();
        }
        let profiles = profiles(&dict, &columns);
        if profiles.values().copied().sum::<u64>() != distinct[0] as u64 {
            return Err(invalid("inconsistent subject profiles"));
        }
        let mut db = Self {
            #[cfg(feature = "dag")]
            route: Default::default(),
            #[cfg(feature = "dag")]
            signature_tree: Default::default(),
            dict: Arc::new(dict),
            extension: Vec::new(),
            columns,
            count,
            distinct,
            profiles,
            digest,
            aliases: Default::default(),
        };
        for (canonical, id) in aliases {
            if db.id(&canonical).is_some() {
                return Err(invalid("conflicting RDF term spellings"));
            }
            db.aliases.insert(canonical, id);
        }
        Ok(db)
    }
    pub fn text(&self, id: u32) -> &str {
        if id >= EXTENSION {
            return &self.extension[(id - EXTENSION) as usize];
        }
        std::str::from_utf8(self.dict[(id >> 24) as usize].get((id & 0xffffff) as usize)).unwrap()
    }
    pub fn id(&self, s: &str) -> Option<u32> {
        if let Some(id) = self.aliases.get(s) {
            return Some(*id);
        }
        let b = s.as_bytes();
        if !matches!(b.first(), Some(b'<' | b'_' | b'"')) {
            return None;
        }
        let sh = shard(b);
        let d = &self.dict[sh];
        let mut lo = 0;
        let mut hi = d.len();
        while lo < hi {
            let mid = (lo + hi) / 2;
            match d.get(mid).cmp(b) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => return Some(((sh as u32) << 24) | mid as u32),
            }
        }
        None
    }
    pub fn rows(&self, p: u32, rev: bool) -> &[u64] {
        self.columns.get(&p).map_or(&[], |c| c.rows(rev))
    }
    pub fn dataset(&self) -> View<'_> {
        View {
            db: self,
            extra: RefCell::default(),
            ids: RefCell::default(),
        }
    }
}
pub struct View<'a> {
    db: &'a Snapshot,
    extra: RefCell<Vec<Term>>,
    ids: RefCell<std::collections::HashMap<Term, u32>>,
}
const EXTENSION: u32 = 0xc0000000;
const EXTRA: u32 = 0xe0000000;
impl<'a> QueryableDataset<'a> for View<'a> {
    type InternalTerm = u32;
    type Error = io::Error;
    fn internal_quads_for_pattern(
        &self,
        subject: Option<&u32>,
        predicate: Option<&u32>,
        object: Option<&u32>,
        graph: Option<Option<&u32>>,
    ) -> impl Iterator<Item = Result<InternalQuad<u32>, io::Error>> + use<'a> {
        let (s, p, o) = (subject.copied(), predicate.copied(), object.copied());
        let range = if graph != Some(None) {
            0..=0
        } else if let Some(p) = p {
            p..=p
        } else {
            0..=u32::MAX
        };
        let db = self.db;
        let is_default = graph == Some(None);
        db.columns
            .range(range)
            .filter(move |_| is_default)
            .flat_map(move |(&p, c)| {
                let (rows, rev) = c.select(s, o);
                rows.iter().map(move |&x| {
                    let pair = if rev { x.rotate_left(32) } else { x };
                    Ok(InternalQuad {
                        subject: (pair >> 32) as u32,
                        predicate: p,
                        object: pair as u32,
                        graph_name: None,
                    })
                })
            })
    }
    fn internalize_term(&self, term: Term) -> io::Result<u32> {
        if let Some(id) = self.db.id(&term.to_string()) {
            return Ok(id);
        }
        let mut extra = self.extra.borrow_mut();
        if let Some(id) = self.ids.borrow().get(&term) {
            return Ok(*id);
        }
        let id = EXTRA
            .checked_add(extra.len() as u32)
            .ok_or_else(|| invalid("too many temporary terms"))?;
        self.ids.borrow_mut().insert(term.clone(), id);
        extra.push(term);
        Ok(id)
    }
    fn externalize_term(&self, id: u32) -> io::Result<Term> {
        if id >= EXTRA {
            return Ok(self.extra.borrow()[(id - EXTRA) as usize].clone());
        }
        self.db.text(id).parse::<Term>().map_err(io::Error::other)
    }
}
