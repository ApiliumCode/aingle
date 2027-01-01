// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: MPL-2.0

//! Graph analytics over a single verified revision.
use super::*;
use aingle_graph::analytics::{
    Component, Network, Path as SearchPath, DAMPING, MAX_EDGES, MAX_HOPS, MAX_ITERATIONS,
    MAX_VERTICES,
};

const MAX_SCAN: usize = 20_000_000;
const MAX_TERM: usize = 1024;
const MAX_TERM_BYTES: usize = 128 * 1024 * 1024;
const MAX_RESULTS: usize = 128;

#[derive(Clone, Copy, Default, Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Direction {
    In,
    Out,
    #[default]
    Total,
}

#[derive(Deserialize)]
#[serde(tag = "algorithm", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Analysis {
    Pagerank {
        iterations: Option<usize>,
        limit: Option<usize>,
    },
    Components {
        limit: Option<usize>,
    },
    StrongComponents {
        limit: Option<usize>,
    },
    Degree {
        #[serde(default)]
        direction: Direction,
        limit: Option<usize>,
    },
    Communities {
        iterations: Option<usize>,
        limit: Option<usize>,
    },
    ShortestPath {
        source: String,
        destination: String,
        max_hops: Option<usize>,
    },
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= MAX_TERM
}

fn limit(raw: Option<usize>) -> Result<usize> {
    let n = raw.unwrap_or(20);
    if !(1..=MAX_RESULTS).contains(&n) {
        return Err(invalid());
    }
    Ok(n)
}

impl Analysis {
    pub(super) fn validate(&self, predicates: &[String]) -> Result<()> {
        if predicates.is_empty()
            || predicates.len() > 16
            || predicates.iter().any(|p| !valid_name(p))
            || predicates.iter().collect::<HashSet<_>>().len() != predicates.len()
        {
            return Err(invalid());
        }
        match self {
            Self::Pagerank {
                iterations,
                limit: n,
            }
            | Self::Communities {
                iterations,
                limit: n,
            } => {
                limit(*n)?;
                if !(1..=MAX_ITERATIONS).contains(&iterations.unwrap_or(20)) {
                    return Err(invalid());
                }
            }
            Self::Components { limit: n }
            | Self::StrongComponents { limit: n }
            | Self::Degree { limit: n, .. } => {
                limit(*n)?;
            }
            Self::ShortestPath {
                source,
                destination,
                max_hops,
            } => {
                if !valid_name(source)
                    || !valid_name(destination)
                    || !(1..=MAX_HOPS).contains(&max_hops.unwrap_or(16))
                {
                    return Err(invalid());
                }
            }
        }
        Ok(())
    }
}

fn overflow() -> Error {
    Error::ValidationError(
        "Analytics projection exceeds its budget. Narrow the predicate selection or revision."
            .into(),
    )
}

fn group_rows(
    names: &[&str],
    mut parts: Vec<Component>,
    membership: Option<&[u32]>,
    limit: usize,
) -> Vec<Value> {
    let order = |c: &Component| (std::cmp::Reverse(c.vertices), c.representative);
    if parts.len() > limit {
        parts.select_nth_unstable_by_key(limit, order);
        parts.truncate(limit);
    }
    parts.sort_unstable_by_key(order);
    let mut rows = parts.iter().map(|c| json!({
        "representative":names[c.representative as usize],"vertices":c.vertices,"edges":c.edges
    })).collect::<Vec<_>>();
    if let Some(membership) = membership {
        // Show bounded lexical member samples for returned groups.
        let positions: HashMap<_, _> = parts
            .iter()
            .enumerate()
            .map(|(i, c)| (c.representative, i))
            .collect();
        let mut samples = vec![Vec::new(); parts.len()];
        for (id, group) in membership.iter().enumerate() {
            if let Some(&i) = positions.get(group) {
                if samples[i].len() < 4 {
                    samples[i].push(names[id]);
                }
            }
        }
        for (i, sample) in samples.into_iter().enumerate() {
            rows[i]["membersTruncated"] = json!(parts[i].vertices > sample.len());
            rows[i]["members"] = json!(sample);
        }
    }
    rows
}

// The index is held immutably throughout projection and calculation. IDs are
// assigned lexically so heap allocation and hash iteration cannot break ties.
impl Index {
    pub(super) fn analyze(
        &self,
        rev: usize,
        predicates: &[String],
        analysis: Analysis,
    ) -> Result<Value> {
        let eligible = self.all.limit(rev);
        if eligible > MAX_SCAN {
            return Err(overflow());
        }
        let filter: HashSet<_> = predicates.iter().map(String::as_str).collect();
        let mut vertices = BTreeMap::<&str, u32>::new();
        let mut remaining = MAX_TERM_BYTES;
        let mut selected = Vec::new();
        for pos in 0..eligible {
            let fact = &self.rows[pos];
            let wire = &fact.wire;
            let Object::Node { node } = &wire.object else {
                continue;
            };
            if !filter.contains(wire.predicate.as_ref())
                || (!self.history.is_empty() && self.at(&fact.id, rev) != Some(pos))
            {
                continue;
            }
            if selected.len() == MAX_EDGES {
                return Err(overflow());
            }
            for name in [wire.subject.as_ref(), node.as_ref()] {
                if !valid_name(name) {
                    return Err(overflow());
                }
                if let std::collections::btree_map::Entry::Vacant(slot) = vertices.entry(name) {
                    remaining = remaining.checked_sub(name.len()).ok_or_else(overflow)?;
                    slot.insert(0);
                }
            }
            if vertices.len() > MAX_VERTICES {
                return Err(overflow());
            }
            selected.push(pos);
        }
        let names: Vec<_> = vertices
            .iter_mut()
            .enumerate()
            .map(|(i, (&name, id))| {
                *id = i as u32;
                name
            })
            .collect();
        let assertions = selected.len();
        let graph = Network::from_edges(
            names.len(),
            selected.into_iter().map(|pos| {
                let row = &self.rows[pos].wire;
                let Object::Node { node } = &row.object else {
                    unreachable!("only node links selected")
                };
                (vertices[row.subject.as_ref()], vertices[node.as_ref()], pos)
            }),
        )
        .map_err(|_| overflow())?;
        let mut reply = match analysis {
            Analysis::Pagerank {
                iterations,
                limit: raw,
            } => {
                let iterations = iterations.unwrap_or(20);
                let limit = limit(raw)?;
                let rank = graph.pagerank(iterations).map_err(|_| overflow())?;
                let mut top: Vec<_> = rank.scores.into_iter().enumerate().collect();
                let order =
                    |a: &(usize, f64), b: &(usize, f64)| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0));
                if top.len() > limit {
                    top.select_nth_unstable_by(limit, order);
                    top.truncate(limit);
                }
                top.sort_unstable_by(order);
                let rows = top
                    .into_iter()
                    .map(|(i, score)| json!({"node":names[i],"score":score}))
                    .collect::<Vec<_>>();
                json!({"algorithm":"pagerank","damping":DAMPING,"iterations":iterations,"residual":rank.residual,
                       "truncated":graph.vertices()>limit,"ranks":rows})
            }
            Analysis::Degree {
                direction,
                limit: raw,
            } => {
                let limit = limit(raw)?;
                let degrees = graph.directed_degrees();
                let score = |id: u32| {
                    let d = degrees[id as usize];
                    match direction {
                        Direction::In => d.incoming,
                        Direction::Out => d.outgoing,
                        Direction::Total => d.incoming + d.outgoing,
                    }
                };
                let order = |&id: &u32| (std::cmp::Reverse(score(id)), id);
                let mut top: Vec<_> = (0..graph.vertices() as u32).collect();
                if top.len() > limit {
                    top.select_nth_unstable_by_key(limit, order);
                    top.truncate(limit);
                }
                top.sort_unstable_by_key(order);
                let rows = top
                    .into_iter()
                    .map(|id| {
                        let d = degrees[id as usize];
                        json!({"node":names[id as usize],"score":score(id),"inDegree":d.incoming,
                        "outDegree":d.outgoing,"totalDegree":d.incoming + d.outgoing})
                    })
                    .collect::<Vec<_>>();
                json!({"algorithm":"degree","direction":direction,"truncated":graph.vertices()>limit,"ranks":rows})
            }
            Analysis::Components { limit: raw } => {
                let limit = limit(raw)?;
                let parts = graph.weak_components();
                let total = parts.len();
                let rows = group_rows(&names, parts, None, limit);
                json!({"algorithm":"components","mode":"weak","total":total,"truncated":total>limit,"components":rows})
            }
            Analysis::StrongComponents { limit: raw } => {
                let limit = limit(raw)?;
                let parts = graph.strong_components();
                let total = parts.groups.len();
                let rows = group_rows(&names, parts.groups, Some(&parts.membership), limit);
                json!({"algorithm":"strong_components","mode":"strong","total":total,"truncated":total>limit,"components":rows})
            }
            Analysis::Communities {
                iterations,
                limit: raw,
            } => {
                let limit = limit(raw)?;
                let detected = graph
                    .communities(iterations.unwrap_or(20))
                    .map_err(|_| overflow())?;
                let total = detected.groups.len();
                let rows = group_rows(&names, detected.groups, Some(&detected.membership), limit);
                json!({"algorithm":"communities","mode":"label_propagation","total":total,"truncated":total>limit,
                    "iterations":detected.iterations,"converged":detected.converged,"communities":rows})
            }
            Analysis::ShortestPath {
                source,
                destination,
                max_hops,
            } => {
                let hops = max_hops.unwrap_or(16);
                let mut steps = Vec::new();
                let status = match (
                    vertices.get(source.as_str()),
                    vertices.get(destination.as_str()),
                ) {
                    (Some(&u), Some(&v)) => {
                        match graph.shortest_path(u, v, hops).map_err(|_| invalid())? {
                            SearchPath::Found(path) => {
                                for pos in path {
                                    let f = &self.rows[pos];
                                    steps.push(json!({"subject":f.wire.subject.as_ref(),"predicate":f.wire.predicate.as_ref(),
                                    "object":f.wire.object, "id":f.id.to_hex(),"origin":self.hashes[f.born]}));
                                }
                                "found"
                            }
                            SearchPath::Unreachable => "unreachable",
                            SearchPath::DepthLimit => "depth_limit",
                        }
                    }
                    _ => "unknown_vertex",
                };
                json!({"algorithm":"shortest_path","source":source,"destination":destination,"max_hops":hops,
                       "status":status,"distance":(status=="found").then_some(steps.len()),"steps":steps})
            }
        };
        reply["target"] = json!(self.hashes[rev]);
        reply["predicates"] = json!(predicates);
        reply["vertices"] = json!(graph.vertices());
        reply["edges"] = json!(graph.edges());
        reply["assertions"] = json!(assertions);
        Ok(reply)
    }
}
