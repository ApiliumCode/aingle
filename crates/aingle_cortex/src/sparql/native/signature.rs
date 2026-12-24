// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! A snapshot-local join for DBLP credits. Keep one directory entry per
//! publication, using the existing POS column for individual credits.
use super::{counts::runs, explore::postings, Snapshot};
use rayon::prelude::*;
use serde_json::{json, Value};

const MISSING: u32 = u32::MAX; // dictionary shard 255 is outside the format
const PAGE: usize = 7;

struct Schema {
    class: u32,
    rdf_type: u32,
    publication: u32,
    fields: [u32; 3],
    title: u32,
    name: u32,
}

impl Schema {
    fn read(db: &Snapshot) -> Option<Self> {
        let term = |name| db.id(&format!("<https://dblp.org/rdf/schema#{name}>"));
        let s = Self {
            class: term("Signature")?,
            rdf_type: db.id("<http://www.w3.org/1999/02/22-rdf-syntax-ns#type>")?,
            publication: term("signaturePublication")?,
            fields: [
                term("bibtexType")?,
                term("yearOfPublication")?,
                term("publishedIn")?,
            ],
            title: term("title")?,
            name: term("signatureDblpName")?,
        };
        // A path must be a partition. Never pick an arbitrary first value
        // from a multivalued facet or multiply credits across branches.
        for p in s.fields.into_iter().chain([s.publication]) {
            let column = db.columns.get(&p)?;
            if column.distinct[0] != column.rows(false).len() {
                return None;
            }
        }
        let links = db.columns.get(&s.publication)?;
        let n = links.rows(false).len();
        (n > 0 && n <= 40_000_000 && links.distinct[1] <= 12_000_000 && s.credits(db).len() == n)
            .then_some(s)
    }

    fn credits<'a>(&self, db: &'a Snapshot) -> &'a [u64] {
        postings(db.rows(self.rdf_type, true), self.class)
    }
}

pub(super) fn available(db: &Snapshot) -> bool {
    Schema::read(db).is_some()
}

#[derive(Clone, Copy, Debug)]
struct Group {
    value: u32,
    first: u32,
    size: u32,
    count: u32,
}

impl Group {
    fn children(self) -> std::ops::Range<usize> {
        self.first as usize..(self.first + self.size) as usize
    }
}

#[derive(Clone, Copy)]
struct Work {
    path: [u32; 3],
    id: u32,
    first: u32,
    count: u32,
}

#[derive(Default)]
pub(super) struct Tree {
    layers: [Vec<Group>; 4],
}

// Linear merge of sorted subject columns. Missing values retain their own
// bucket so the sum of child counts always equals the parent count.
fn advance(rows: &mut &[u64], id: u32) -> u32 {
    while rows.first().is_some_and(|v| (v >> 32) < u64::from(id)) {
        *rows = &rows[1..];
    }
    rows.first()
        .filter(|v| (**v >> 32) == u64::from(id))
        .map_or(MISSING, |v| *v as u32)
}

impl Tree {
    fn build(db: &Snapshot, schema: &Schema) -> Option<Self> {
        let links = db.columns.get(&schema.publication)?;
        // Both sides are sorted by credit ID. Check exact set equality.
        if !schema
            .credits(db)
            .iter()
            .map(|x| *x as u32)
            .eq(links.rows(false).iter().map(|x| (x >> 32) as u32))
        {
            return None;
        }
        let mut columns = schema.fields.map(|p| db.rows(p, false));
        let mut works = Vec::with_capacity(links.distinct[1]);
        let mut first = 0;
        for (id, count) in runs(links.rows(true)) {
            let path = std::array::from_fn(|i| advance(&mut columns[i], id));
            works.push(Work {
                path,
                id,
                first,
                count: count as u32,
            });
            first += count as u32;
        }
        works.par_sort_unstable_by_key(|w| (w.path, w.id));
        let mut tree = Self::default();
        tree.layers[3].reserve_exact(works.len());
        let total = tree.collect(0, &works);
        (total as usize == schema.credits(db).len()).then_some(tree)
    }

    fn collect(&mut self, depth: usize, works: &[Work]) -> u32 {
        if depth == 3 {
            self.layers[3].extend(works.iter().map(|w| Group {
                value: w.id,
                first: w.first,
                size: w.count,
                count: w.count,
            }));
            return works.iter().map(|w| w.count).sum();
        }
        let start = self.layers[depth].len();
        let mut total = 0;
        for part in works.chunk_by(|a, b| a.path[depth] == b.path[depth]) {
            let first = self.layers[depth + 1].len();
            let count = self.collect(depth + 1, part);
            self.layers[depth].push(Group {
                value: part[0].path[depth],
                first: first as u32,
                size: (self.layers[depth + 1].len() - first) as u32,
                count,
            });
            total += count;
        }
        self.layers[depth][start..].sort_unstable_by_key(|g| (std::cmp::Reverse(g.count), g.value));
        total
    }

    fn first_credit(&self, mut group: Group, depth: usize, pos: &[u64]) -> u32 {
        for layer in &self.layers[depth + 1..] {
            group = layer[group.first as usize];
        }
        pos[group.first as usize] as u32
    }
}

fn object(db: &Snapshot, p: u32, subject: u32) -> u32 {
    postings(db.rows(p, false), subject)
        .first()
        .map_or(MISSING, |x| *x as u32)
}

pub(super) fn path(db: &Snapshot, rank: u32) -> Option<Value> {
    let schema = Schema::read(db)?;
    let credits = schema.credits(db);
    let credit = *credits.get(rank.checked_sub(1)? as usize)? as u32;
    let tree = db
        .signature_tree
        .get_or_init(|| Tree::build(db, &schema))
        .as_ref()?;
    let pos = db.rows(schema.publication, true);
    let work = object(db, schema.publication, credit);
    let values = schema.fields.map(|p| object(db, p, work));
    let mut parent = Group {
        value: schema.class,
        first: 0,
        size: tree.layers[0].len() as u32,
        count: credits.len() as u32,
    };
    let mut levels = Vec::with_capacity(5);
    for (depth, value) in values.into_iter().chain([work, credit]).enumerate() {
        let group = |i: usize| {
            let index = parent.first as usize + i;
            if depth == 4 {
                Group {
                    value: pos[index] as u32,
                    first: index as u32,
                    size: 1,
                    count: 1,
                }
            } else {
                tree.layers[depth][index]
            }
        };
        let idx = match depth {
            4 => pos[parent.children()]
                .binary_search_by_key(&credit, |x| *x as u32)
                .ok()?,
            3 => tree.layers[3][parent.children()]
                .binary_search_by_key(&work, |g| g.value)
                .ok()?,
            _ => tree.layers[depth][parent.children()]
                .iter()
                .position(|g| g.value == value)?,
        };
        let representative = |i: usize| -> Option<usize> {
            if i == idx {
                return Some(rank as usize);
            }
            let g = group(i);
            let id = if depth == 4 {
                g.value
            } else {
                tree.first_credit(g, depth, pos)
            };
            credits
                .binary_search_by_key(&id, |x| *x as u32)
                .ok()
                .map(|n| n + 1)
        };
        let start = idx / PAGE * PAGE;
        let end = (start + PAGE).min(parent.size as usize);
        let mut groups = Vec::with_capacity(end - start);
        for i in start..end {
            let g = group(i);
            let label = match depth {
                3 => object(db, schema.title, g.value),
                4 => object(db, schema.name, g.value),
                _ => g.value,
            };
            let text = |id| (id != MISSING).then(|| db.text(id));
            groups.push(
                json!({"term":text(g.value),"label":text(label).or_else(||text(g.value)),
                "rank":representative(i)?,"count":g.count}),
            );
        }
        let prev = if start > 0 {
            Some(representative(start - PAGE)?)
        } else {
            None
        };
        let next = if end < parent.size as usize {
            Some(representative(end)?)
        } else {
            None
        };
        let predicate = schema
            .fields
            .get(depth)
            .copied()
            .unwrap_or(schema.publication);
        levels.push(json!({"predicate":db.text(predicate),"inverse":depth==4,
            "total":parent.count,"size":parent.size,"start":start,"active":idx-start,
            "prev":prev,"next":next,"groups":groups}));
        parent = group(idx);
    }
    Some(json!({"rank":rank,"total":credits.len(),"levels":levels}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn signatures_preserve_counts_missing_facets_and_pos_offsets() {
        let mut columns: &[u64] = &[1 << 32 | 42, 3 << 32 | 44];
        assert_eq!(advance(&mut columns, 1), 42);
        assert_eq!(advance(&mut columns, 2), MISSING);
        assert_eq!(advance(&mut columns, 3), 44);
        let works = [
            Work {
                path: [1, 2, 3],
                id: 5,
                first: 1,
                count: 2,
            },
            Work {
                path: [1, 2, 3],
                id: 8,
                first: 3,
                count: 4,
            },
            Work {
                path: [1, MISSING, 3],
                id: 2,
                first: 0,
                count: 1,
            },
            Work {
                path: [4, 2, 3],
                id: 10,
                first: 7,
                count: 9,
            },
        ];
        let mut tree = Tree::default();
        assert_eq!(tree.collect(0, &works), 16);
        let kinds = &tree.layers[0];
        assert_eq!((kinds[0].value, kinds[0].count), (4, 9));
        let years = &tree.layers[1][kinds[1].children()];
        assert_eq!(years[1].value, MISSING);
        assert_eq!(years[0].count, 6);
        let pos = vec![0, 12, 13, 14, 15, 16, 17, 18];
        assert_eq!(tree.first_credit(kinds[1], 0, &pos), 12);
        assert_eq!(tree.first_credit(kinds[0], 0, &pos), 18);
    }
}
