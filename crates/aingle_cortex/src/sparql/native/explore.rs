// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! Read-only, bounded exploration of the same signed PSO/POS projection as SELECT.
use super::Snapshot;
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Request {
    IndexFact {
        terms: [String; 3],
    },
    IndexSlice {
        subjects: Vec<String>,
        predicates: Option<Vec<String>>,
    },
    IndexFrame {
        subject: Option<String>,
        #[serde(default)]
        offset: usize,
    },
    Overview {
        #[serde(default)]
        offset: usize,
    },
    RdfRoute {
        steps: Vec<super::route::Step>,
        rank: u32,
        label: Option<String>,
    },
    DblpSignaturePath {
        rank: u32,
    },
    Neighbors {
        term: String,
        #[serde(default)]
        incoming: bool,
        predicate: Option<String>,
        #[serde(default)]
        offset: usize,
        limit: usize,
        #[serde(default)]
        labels: Vec<String>,
    },
    Search {
        predicate: String,
        prefix: String,
        limit: usize,
    },
    Histogram {
        predicate: String,
    },
}

pub(super) fn postings(rows: &[u64], id: u32) -> &[u64] {
    let k = u64::from(id);
    &rows[rows.partition_point(|x| x >> 32 < k)..rows.partition_point(|x| x >> 32 <= k)]
}

impl Snapshot {
    fn label_values(&self, id: u32, labels: &[u32]) -> Value {
        let mut result = serde_json::Map::new();
        for &p in labels {
            if let Some(&v) = postings(self.rows(p, false), id).first() {
                result.insert(self.text(p).into(), json!(self.text(v as u32)));
            }
        }
        Value::Object(result)
    }

    /// The literal dictionary is sorted within each shard. POS uses the
    /// same ranks. Seek in each shard, then merge at most 64 bounded pages.
    fn search_literals(&self, p: u32, prefix: &str, limit: usize) -> Value {
        let rows = self.rows(p, true);
        // A space sorts before the closing quote in N-Triples. Fetch an exact
        // literal separately so that "Graph data" cannot crowd out "Graph".
        let exact = format!("{prefix}\"");
        let exact_rows = self
            .id(&exact)
            .filter(|&id| self.text(id) == exact)
            .map(|id| postings(rows, id))
            .unwrap_or_default();
        let mut matches = Vec::new();
        let mut total = 0;
        let mut start = rows.partition_point(|v| v >> 56 < 128);
        for shard in 128..super::SHARDS {
            let end = start + rows[start..].partition_point(|v| v >> 56 == shard as u64);
            let block = &rows[start..end];
            let after = &block[block.partition_point(|v| self.text((v >> 32) as u32) < prefix)..];
            let n = after.partition_point(|v| self.text((v >> 32) as u32).starts_with(prefix));
            total += n;
            matches.extend(
                after[..n.min(limit)]
                    .iter()
                    .map(|&pair| (self.text((pair >> 32) as u32), pair as u32)),
            );
            start = end;
        }
        // Appended workspace terms have stable IDs outside the sorted base shards.
        for &pair in &rows[start..] {
            let text = self.text((pair >> 32) as u32);
            if text != exact && text.starts_with(prefix) {
                total += 1;
                matches.push((text, pair as u32));
            }
        }
        matches.sort_unstable();
        let result = exact_rows
            .iter()
            .map(|&pair| (exact.as_str(), pair as u32))
            .chain(matches.into_iter().filter(|(label, _)| *label != exact))
            .take(limit)
            .map(|(label, id)| json!({"term":self.text(id),"label":label}))
            .collect::<Vec<_>>();
        json!({"total":total,"rows":result})
    }

    pub(super) fn explore(&self, request: Request) -> Option<Value> {
        match request {
            Request::IndexFact { terms: [s, p, o] } => {
                let present = match (self.id(&s), self.id(&p), self.id(&o)) {
                    (Some(s), Some(p), Some(o)) => self
                        .rows(p, false)
                        .binary_search(&((u64::from(s) << 32) | u64::from(o)))
                        .is_ok(),
                    _ => false,
                };
                Some(json!({"present":present}))
            }
            Request::IndexSlice {
                subjects,
                predicates,
            } => {
                if subjects.is_empty()
                    || subjects.len() > 8
                    || predicates.as_ref().is_some_and(|p| p.len() > 6)
                {
                    return None;
                }
                let ids = subjects
                    .iter()
                    .filter_map(|s| self.id(s))
                    .collect::<std::collections::BTreeSet<_>>();
                let columns = predicates.map(|names| {
                    names
                        .iter()
                        .filter_map(|p| self.id(p))
                        .collect::<std::collections::BTreeSet<_>>()
                });
                let mut rows = Vec::new();
                let mut bytes = 0;
                for (&p, c) in &self.columns {
                    if columns.as_ref().is_some_and(|ps| !ps.contains(&p)) {
                        continue;
                    }
                    for &s in &ids {
                        let found = postings(c.rows(false), s);
                        if rows.len() + found.len() > 192 {
                            return Some(json!({"overflow":true}));
                        }
                        for &v in found {
                            let row = [self.text(s), self.text(p), self.text(v as u32)];
                            bytes += row.iter().map(|t| t.len()).sum::<usize>();
                            if bytes > 1_000_000 {
                                return Some(json!({"overflow":true}));
                            }
                            rows.push(row);
                        }
                    }
                }
                Some(json!({"rows":rows,"overflow":false}))
            }
            Request::IndexFrame { subject, offset } => {
                if !offset.is_multiple_of(8) {
                    return None;
                }
                let filter = match subject.as_deref() {
                    None => None,
                    Some(term) => match self.id(term) {
                        Some(id) => Some(id),
                        None => {
                            return Some(json!({"total":0,"offset":offset,"next":null,"rows":[]}))
                        }
                    },
                };
                let (mut skip, mut total) = (offset, 0);
                let mut rows = Vec::new();
                // Use PSO column lengths and binary searches even at the last page.
                for (&p, c) in &self.columns {
                    let page = c.rows(false);
                    let list = filter.map_or(page, |id| postings(page, id));
                    total += list.len();
                    for &pair in list.iter().skip(skip).take(8 - rows.len()) {
                        rows.push([
                            self.text((pair >> 32) as u32),
                            self.text(p),
                            self.text(pair as u32),
                        ]);
                    }
                    skip = skip.saturating_sub(list.len());
                }
                let end = offset.saturating_add(rows.len());
                Some(
                    json!({"total":total,"offset":offset,"next":(end<total).then_some(end),"rows":rows}),
                )
            }
            Request::RdfRoute { steps, rank, label } => {
                super::route::path(self, steps, rank, label)
            }
            Request::DblpSignaturePath { rank } => super::signature::path(self, rank),
            Request::Overview { offset } => {
                if offset > self.columns.len() {
                    return None;
                }
                let columns = self
                    .columns
                    .iter()
                    .skip(offset)
                    .take(512)
                    .map(|(&p, c)| {
                        json!({
                            "predicate": self.text(p),
                            "triples": c.rows(false).len(),
                            "subjects": c.distinct[0],
                            "objects": c.distinct[1],
                            "histogram": c.histogram.is_some()
                        })
                    })
                    .collect::<Vec<_>>();
                Some(json!({
                    "rdf_routes":true,
                    "seed":self.columns.values().find_map(|c|c.rows(false).first()).map(|pair|self.text((pair >> 32) as u32)),
                    "dblp_signature_path": super::signature::available(self),
                    "subjects": self.distinct[0],
                    "objects": self.distinct[1],
                    "triples": self.count,
                    "predicates": self.columns.len(),
                    "columns": columns
                }))
            }
            Request::Histogram { predicate } => {
                let c = self.columns.get(&self.id(&predicate)?)?;
                let rows = c.histogram.as_ref()?;
                if rows.len() > 512 {
                    return None;
                }
                Some(json!(rows
                    .iter()
                    .map(|&(id, n)| json!({"term":self.text(id),"count":n}))
                    .collect::<Vec<_>>()))
            }
            Request::Search {
                predicate,
                prefix,
                limit,
            } => {
                if !(1..=25).contains(&limit) || prefix.trim().is_empty() || prefix.len() > 256 {
                    return None;
                }
                let p = self.id(&predicate)?;
                self.columns.get(&p)?;
                let mut key = oxrdf::Literal::new_simple_literal(prefix).to_string();
                key.pop();
                Some(self.search_literals(p, &key, limit))
            }
            Request::Neighbors {
                term,
                incoming,
                predicate,
                mut offset,
                limit,
                labels,
            } => {
                if !(1..=100).contains(&limit) || labels.len() > 4 || term.len() > 4096 {
                    return None;
                }
                let id = self.id(&term)?;
                let fields: Vec<_> = labels.iter().filter_map(|s| self.id(s)).collect();
                let filter = match predicate {
                    Some(s) => Some(self.id(&s)?),
                    None => None,
                };
                let mut rows = Vec::new();
                let mut facets = Vec::new();
                let mut total = 0;
                let skip = offset;
                for (&p, c) in &self.columns {
                    let list = postings(c.rows(incoming), id);
                    if list.is_empty() {
                        continue;
                    }
                    if facets.len() < 512 {
                        facets.push(json!({"predicate":self.text(p),"count":list.len()}));
                    }
                    if filter.is_some_and(|x| x != p) {
                        continue;
                    }
                    total += list.len();
                    for &pair in list.iter().skip(offset).take(limit - rows.len()) {
                        let other = pair as u32;
                        rows.push(json!({
                            "predicate": self.text(p),
                            "term": self.text(other),
                            "fields": self.label_values(other, &fields)
                        }));
                    }
                    offset = offset.saturating_sub(list.len());
                }
                let next = skip.saturating_add(rows.len());
                Some(json!({
                    "term": self.text(id),
                    "fields": self.label_values(id, &fields),
                    "incoming": incoming,
                    "total": total,
                    "next": (next < total).then_some(next),
                    "facets": facets,
                    "rows": rows
                }))
            }
        }
    }
}
