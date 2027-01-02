// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: MPL-2.0

//! Deterministic algorithms on a bounded, immutable, directed graph.
//! Assign dense vertex IDs in the desired tie-breaking order. Each input
//! edge includes a caller-owned evidence index. Parallel edges collapse to
//! one arc carrying the smallest index. Self-links and isolated vertices
//! are retained. The adjacency representation is compressed sparse row.

use crate::{Error, Result};
use std::collections::VecDeque;

pub const MAX_VERTICES: usize = 2_000_000;
pub const MAX_EDGES: usize = 10_000_000;
pub const MAX_ITERATIONS: usize = 100;
pub const MAX_HOPS: usize = 64;
pub const DAMPING: f64 = 0.85;
const MAX_VISITS: usize = 256_000_000;

#[derive(Debug)]
pub struct Network {
    offsets: Vec<u32>,
    targets: Vec<u32>,
    evidence: Vec<usize>,
}

#[derive(Debug)]
pub struct Ranking {
    /// Scores in vertex ID order.
    pub scores: Vec<f64>,
    /// L1 distance between the last two iterates.
    pub residual: f64,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Component {
    /// Least vertex ID in the group.
    pub representative: u32,
    pub vertices: usize,
    /// Number of directed arcs with both endpoints in the group.
    pub edges: usize,
}

#[derive(Debug)]
pub struct Partition {
    pub groups: Vec<Component>,
    /// Canonical representative for every vertex, in vertex ID order.
    pub membership: Vec<u32>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct DirectedDegree {
    pub incoming: u32,
    pub outgoing: u32,
}

#[derive(Debug)]
pub struct Communities {
    pub groups: Vec<Component>,
    /// Canonical representative for every vertex, in vertex ID order.
    pub membership: Vec<u32>,
    pub iterations: usize,
    pub converged: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Path {
    /// Evidence indices in forward order, empty for an identity path.
    Found(Vec<usize>),
    Unreachable,
    /// Unvisited neighbors existed beyond the hop budget.
    DepthLimit,
}

impl Network {
    /// Build a simple directed graph from (source, destination, evidence).
    /// The input bound applies before deduplication.
    pub fn from_edges(
        vertices: usize,
        edges: impl IntoIterator<Item = (u32, u32, usize)>,
    ) -> Result<Self> {
        if vertices > MAX_VERTICES {
            return Err(Error::Query("Analytics vertex budget exceeded".into()));
        }
        let mut arcs = Vec::new();
        for edge in edges {
            if arcs.len() == MAX_EDGES || edge.0 as usize >= vertices || edge.1 as usize >= vertices
            {
                return Err(Error::Query(
                    "Invalid endpoint or analytics edge budget exceeded".into(),
                ));
            }
            arcs.push(edge);
        }
        arcs.sort_unstable();
        arcs.dedup_by_key(|e| (e.0, e.1));
        let mut offsets = vec![0u32; vertices + 1];
        let mut targets = Vec::with_capacity(arcs.len());
        let mut evidence = Vec::with_capacity(arcs.len());
        for (u, v, id) in arcs {
            offsets[u as usize + 1] += 1;
            targets.push(v);
            evidence.push(id);
        }
        for i in 1..offsets.len() {
            offsets[i] += offsets[i - 1];
        }
        Ok(Self {
            offsets,
            targets,
            evidence,
        })
    }

    pub fn vertices(&self) -> usize {
        self.offsets.len() - 1
    }
    pub fn edges(&self) -> usize {
        self.targets.len()
    }

    fn outgoing(&self, u: usize) -> std::ops::Range<usize> {
        self.offsets[u] as usize..self.offsets[u + 1] as usize
    }

    /// Uniform initial scores, uniform teleport and uniform redistribution
    /// of dangling mass. Use exactly the requested number of power iterations.
    pub fn pagerank(&self, iterations: usize) -> Result<Ranking> {
        let n = self.vertices();
        if !(1..=MAX_ITERATIONS).contains(&iterations) || n + self.edges() > MAX_VISITS / iterations
        {
            return Err(Error::Query(
                "Invalid PageRank iterations or work budget exceeded".into(),
            ));
        }
        if n == 0 {
            return Ok(Ranking {
                scores: vec![],
                residual: 0.0,
            });
        }
        let mut scores = vec![1.0 / n as f64; n];
        let mut next = vec![0.0; n];
        let mut residual = 0.0;
        for _ in 0..iterations {
            let mut dangling = 0.0;
            next.fill(0.0);
            for (u, &score) in scores.iter().enumerate() {
                let links = &self.targets[self.outgoing(u)];
                if links.is_empty() {
                    dangling += score;
                    continue;
                }
                let share = DAMPING * score / links.len() as f64;
                for &v in links {
                    next[v as usize] += share;
                }
            }
            let uniform = ((1.0 - DAMPING) + DAMPING * dangling) / n as f64;
            residual = 0.0;
            for (new, old) in next.iter_mut().zip(&scores) {
                *new += uniform;
                residual += (*new - *old).abs();
            }
            std::mem::swap(&mut scores, &mut next);
        }
        Ok(Ranking { scores, residual })
    }

    /// Union by size with path halving. Representatives are canonical even
    /// when a component's internal tree is rooted at a different vertex.
    pub fn weak_components(&self) -> Vec<Component> {
        fn root(parent: &mut [u32], mut x: usize) -> usize {
            while parent[x] as usize != x {
                parent[x] = parent[parent[x] as usize];
                x = parent[x] as usize;
            }
            x
        }
        let n = self.vertices();
        let mut parent: Vec<_> = (0..n as u32).collect();
        let mut sizes = vec![1u32; n];
        for u in 0..n {
            for &v in &self.targets[self.outgoing(u)] {
                let (mut a, mut b) = (root(&mut parent, u), root(&mut parent, v as usize));
                if a == b {
                    continue;
                }
                if sizes[a] < sizes[b] {
                    std::mem::swap(&mut a, &mut b);
                }
                parent[b] = a as u32;
                sizes[a] += sizes[b];
            }
        }
        let mut components = Vec::new();
        sizes.fill(u32::MAX);
        for u in 0..n {
            let r = root(&mut parent, u);
            if sizes[r] == u32::MAX {
                sizes[r] = components.len() as u32;
                components.push(Component {
                    representative: u as u32,
                    vertices: 0,
                    edges: 0,
                });
            }
            let group = &mut components[sizes[r] as usize];
            group.vertices += 1;
            group.edges += self.outgoing(u).len();
        }
        components
    }

    /// Counts on the simple directed projection in vertex ID order. A loop
    /// contributes one incoming and one outgoing arc to the same vertex.
    pub fn directed_degrees(&self) -> Vec<DirectedDegree> {
        let mut degrees = vec![DirectedDegree::default(); self.vertices()];
        for (u, degree) in degrees.iter_mut().enumerate() {
            degree.outgoing = self.offsets[u + 1] - self.offsets[u];
        }
        for &v in &self.targets {
            degrees[v as usize].incoming += 1;
        }
        degrees
    }

    /// Iterative Tarjan traversal. O(V + E) time and O(V) auxiliary space,
    /// without transposing the graph or growing the process call stack.
    pub fn strong_components(&self) -> Partition {
        const UNSET: u32 = u32::MAX;
        let n = self.vertices();
        let mut labels = vec![UNSET; n];
        let mut discovered = vec![UNSET; n];
        let mut low = vec![0; n];
        let mut clock = 0;
        let mut active = Vec::new();
        // Each frame stores the vertex and the next CSR offset to visit.
        let mut frames = Vec::new();
        for root in 0..n {
            if discovered[root] != UNSET {
                continue;
            }
            frames.push((root as u32, self.offsets[root]));
            while let Some(&mut (vertex, ref mut next)) = frames.last_mut() {
                let u = vertex as usize;
                if discovered[u] == UNSET {
                    discovered[u] = clock;
                    low[u] = clock;
                    clock += 1;
                    active.push(vertex);
                }
                if *next < self.offsets[u + 1] {
                    let target = self.targets[*next as usize];
                    *next += 1;
                    let v = target as usize;
                    if discovered[v] == UNSET {
                        frames.push((target, self.offsets[v]));
                    } else if labels[v] == UNSET {
                        // Only edges into the active stack affect a low link.
                        low[u] = low[u].min(discovered[v]);
                    }
                    continue;
                }
                frames.pop();
                if low[u] == discovered[u] {
                    while let Some(member) = active.pop() {
                        labels[member as usize] = vertex;
                        if member == vertex {
                            break;
                        }
                    }
                }
                if let Some(&(parent, _)) = frames.last() {
                    let p = parent as usize;
                    low[p] = low[p].min(low[u]);
                }
            }
        }
        drop((discovered, low, active, frames));
        self.partition(&labels)
    }

    /// Asynchronous label propagation in vertex order over the undirected
    /// simple projection. Self-links do not vote. A vertex keeps its current
    /// label on a tie, otherwise the smallest tied label wins. This makes
    /// every change strictly increase the number of agreeing neighbor pairs.
    pub fn communities(&self, iterations: usize) -> Result<Communities> {
        let n = self.vertices();
        if !(1..=MAX_ITERATIONS).contains(&iterations) || n + self.edges() > MAX_VISITS / iterations
        {
            return Err(Error::Query(
                "Invalid community iterations or work budget exceeded".into(),
            ));
        }
        let mut neighbors = Vec::with_capacity(self.edges() * 2);
        for u in 0..n as u32 {
            for &v in &self.targets[self.outgoing(u as usize)] {
                if u != v {
                    neighbors.push((u, v));
                    neighbors.push((v, u));
                }
            }
        }
        neighbors.sort_unstable();
        neighbors.dedup();
        let mut labels: Vec<_> = (0..n as u32).collect();
        let mut counts = vec![0usize; n];
        let mut touched = Vec::new();
        let mut rounds = 0;
        let mut converged = n == 0;
        while !converged && rounds < iterations {
            rounds += 1;
            converged = true;
            for group in neighbors.chunk_by(|a, b| a.0 == b.0) {
                let u = group[0].0 as usize;
                for &(_, v) in group {
                    let label = labels[v as usize] as usize;
                    if counts[label] == 0 {
                        touched.push(label);
                    }
                    counts[label] += 1;
                }
                let current = labels[u] as usize;
                let mut best = current;
                for &label in &touched {
                    if counts[label] > counts[best]
                        || (counts[label] == counts[best] && best != current && label < best)
                    {
                        best = label;
                    }
                }
                if best != current {
                    labels[u] = best as u32;
                    converged = false;
                }
                for label in touched.drain(..) {
                    counts[label] = 0;
                }
            }
        }
        drop((neighbors, counts, touched));
        let Partition { groups, membership } = self.partition(&labels);
        Ok(Communities {
            groups,
            membership,
            iterations: rounds,
            converged,
        })
    }

    // Both algorithms assign arbitrary vertex IDs as labels. Visiting
    // vertices in ascending order makes the first member canonical.
    fn partition(&self, labels: &[u32]) -> Partition {
        let n = self.vertices();
        let mut groups = Vec::new();
        let mut slots = vec![u32::MAX; n];
        let mut membership = Vec::with_capacity(n);
        for (u, &label) in labels.iter().enumerate() {
            let slot = &mut slots[label as usize];
            if *slot == u32::MAX {
                *slot = groups.len() as u32;
                groups.push(Component {
                    representative: u as u32,
                    vertices: 0,
                    edges: 0,
                });
            }
            let group = &mut groups[*slot as usize];
            membership.push(group.representative);
            group.vertices += 1;
            group.edges += self.targets[self.outgoing(u)]
                .iter()
                .filter(|&&v| labels[v as usize] == label)
                .count();
        }
        Partition { groups, membership }
    }

    /// Directed breadth-first search, breaking equal-length ties by the
    /// lexicographic sequence of vertex IDs. Report a cutoff separately.
    pub fn shortest_path(&self, source: u32, destination: u32, max_hops: usize) -> Result<Path> {
        let n = self.vertices();
        if source as usize >= n || destination as usize >= n || !(1..=MAX_HOPS).contains(&max_hops)
        {
            return Err(Error::Query("Invalid path endpoint or hop budget".into()));
        }
        if source == destination {
            return Ok(Path::Found(vec![]));
        }
        let mut parent = vec![(u32::MAX, 0u32); n];
        parent[source as usize].0 = source;
        let mut queue = VecDeque::from([(source, 0usize)]);
        let mut cutoff = false;
        while let Some((u, depth)) = queue.pop_front() {
            for i in self.outgoing(u as usize) {
                let v = self.targets[i];
                if parent[v as usize].0 != u32::MAX {
                    continue;
                }
                if depth == max_hops {
                    cutoff = true;
                    continue;
                }
                parent[v as usize] = (u, i as u32);
                if v == destination {
                    let mut path = Vec::with_capacity(depth + 1);
                    let mut current = v;
                    while current != source {
                        let (previous, edge) = parent[current as usize];
                        path.push(self.evidence[edge as usize]);
                        current = previous;
                    }
                    path.reverse();
                    return Ok(Path::Found(path));
                }
                queue.push_back((v, depth + 1));
            }
        }
        Ok(if cutoff {
            Path::DepthLimit
        } else {
            Path::Unreachable
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directed_diamond_preserves_one_witness_and_distinguishes_cutoffs() {
        let edges = [
            (0, 2, 12),
            (2, 3, 23),
            (0, 1, 7),
            (1, 3, 13),
            (0, 1, 5),
            (3, 3, 33),
            (4, 5, 45),
        ];
        for order in [edges.to_vec(), edges.into_iter().rev().collect()] {
            let db = Network::from_edges(7, order).unwrap();
            assert_eq!(db.edges(), 6);
            assert_eq!(db.shortest_path(0, 3, 2).unwrap(), Path::Found(vec![5, 13]));
            assert_eq!(db.shortest_path(3, 0, 2).unwrap(), Path::Unreachable);
            assert_eq!(db.shortest_path(0, 3, 1).unwrap(), Path::DepthLimit);
            assert_eq!(db.shortest_path(6, 6, 1).unwrap(), Path::Found(vec![]));
            assert_eq!(
                db.weak_components(),
                vec![
                    Component {
                        representative: 0,
                        vertices: 4,
                        edges: 5
                    },
                    Component {
                        representative: 4,
                        vertices: 2,
                        edges: 1
                    },
                    Component {
                        representative: 6,
                        vertices: 1,
                        edges: 0
                    },
                ]
            );
        }
    }

    #[test]
    fn strong_components_agree_with_mutual_reachability_on_all_four_vertex_digraphs() {
        let pairs: Vec<_> = (0..4u32)
            .flat_map(|u| (0..4u32).map(move |v| (u, v)))
            .filter(|(u, v)| u != v)
            .collect();
        for mask in 0..(1 << pairs.len()) {
            let edges = pairs
                .iter()
                .enumerate()
                .filter(|(i, _)| mask & (1 << i) != 0)
                .map(|(i, &(u, v))| (u, v, i));
            let graph = Network::from_edges(4, edges).unwrap();
            let result = graph.strong_components();
            let reachable = |u, v| matches!(graph.shortest_path(u, v, 4).unwrap(), Path::Found(_));
            for u in 0..4 {
                let expected = (0..4)
                    .find(|&v| reachable(u, v) && reachable(v, u))
                    .unwrap();
                assert_eq!(
                    result.membership[u as usize], expected,
                    "mask {mask}, vertex {u}"
                );
            }
        }
    }

    #[test]
    fn strong_components_use_a_heap_stack_on_deep_paths() {
        let n = 100_000u32;
        let edges = (1..n).map(|v| (v - 1, v, 0)).chain([(n - 1, 0, 0)]);
        let graph = Network::from_edges(n as usize, edges).unwrap();
        assert_eq!(
            graph.strong_components().groups,
            vec![Component {
                representative: 0,
                vertices: n as usize,
                edges: n as usize,
            }]
        );
        let empty = Network::from_edges(0, []).unwrap();
        assert!(empty.strong_components().groups.is_empty());
        assert!(empty.directed_degrees().is_empty());
    }

    #[test]
    fn internal_arc_counts_exclude_bridges_while_degrees_count_each_loop_in_both_directions() {
        let graph = Network::from_edges(4, [(0, 2, 0), (0, 2, 1), (2, 1, 2), (1, 2, 3), (1, 1, 4)])
            .unwrap();
        let groups = graph.strong_components();
        assert_eq!(groups.membership, [0, 1, 1, 3]);
        assert_eq!(
            groups.groups,
            [
                Component {
                    representative: 0,
                    vertices: 1,
                    edges: 0
                },
                Component {
                    representative: 1,
                    vertices: 2,
                    edges: 3
                },
                Component {
                    representative: 3,
                    vertices: 1,
                    edges: 0
                },
            ]
        );
        let degrees: Vec<_> = graph
            .directed_degrees()
            .iter()
            .map(|d| (d.incoming, d.outgoing))
            .collect();
        assert_eq!(degrees, [(0, 1), (2, 2), (2, 1), (0, 0)]);
    }

    #[test]
    fn pagerank_conserves_dangling_mass_and_is_reproducible() {
        let db = Network::from_edges(2, [(0, 1, 0)]).unwrap();
        let once = db.pagerank(1).unwrap();
        assert!((once.scores[0] - 0.2875).abs() < 1e-12);
        assert!((once.scores[1] - 0.7125).abs() < 1e-12);
        let steady = db.pagerank(40).unwrap();
        assert!((steady.scores.iter().sum::<f64>() - 1.0).abs() < 1e-12);
        assert!((steady.scores[0] - 1.0 / 2.85).abs() < 1e-12);
        assert!(steady.residual < 1e-12);
        assert_eq!(steady.scores, db.pagerank(40).unwrap().scores);
        assert!(Network::from_edges(0, [])
            .unwrap()
            .pagerank(1)
            .unwrap()
            .scores
            .is_empty());
    }

    #[test]
    fn communities_split_two_triangles_despite_a_bridge() {
        let edges = [
            (0, 1, 1),
            (1, 2, 2),
            (2, 0, 3),
            (3, 4, 4),
            (4, 5, 5),
            (5, 3, 6),
            (2, 5, 7),
            (5, 2, 8),
            (2, 2, 9),
        ];
        let graph = Network::from_edges(6, edges).unwrap();
        assert_eq!(graph.weak_components().len(), 1);
        assert!(!graph.communities(1).unwrap().converged);
        let result = graph.communities(20).unwrap();
        assert!(result.converged);
        assert_eq!(result.membership, vec![0, 0, 0, 3, 3, 3]);
        assert_eq!(result.groups[0].edges, 4);
        assert_eq!(result.groups[1].edges, 3);
        assert_eq!(
            result.membership,
            Network::from_edges(6, edges.into_iter().rev())
                .unwrap()
                .communities(20)
                .unwrap()
                .membership
        );
        assert!(graph.communities(0).is_err());
    }

    #[test]
    fn invalid_inputs_fail_before_large_allocations() {
        assert!(Network::from_edges(MAX_VERTICES + 1, []).is_err());
        assert!(Network::from_edges(1, [(0, 1, 1)]).is_err());
        let db = Network::from_edges(1, []).unwrap();
        assert!(db.pagerank(0).is_err());
        assert!(db.pagerank(MAX_ITERATIONS + 1).is_err());
        assert!(db.shortest_path(0, 1, 1).is_err());
        assert!(db.shortest_path(0, 0, MAX_HOPS + 1).is_err());
    }
}
