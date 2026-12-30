// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! Predicate-partitioned RDF projections and exact aggregate operators.
pub mod aggregate;
mod counts;
mod literals;
mod snapshot;
pub use snapshot::Snapshot;
#[cfg(feature = "dag")]
mod explore;
#[cfg(feature = "dag")]
mod http;
#[cfg(feature = "dag")]
mod path_select;
#[cfg(feature = "dag")]
mod route;
#[cfg(feature = "dag")]
mod scan_select;
#[cfg(feature = "dag")]
mod signature;
#[cfg(feature = "dag")]
pub use http::mount;
#[cfg(feature = "dag")]
pub(crate) use http::{explore, project, provenance, select, shard_counts, Mount};
#[cfg(feature = "dag")]
pub mod federation;
#[cfg(feature = "dag")]
mod provenance;
#[cfg(feature = "dag")]
pub use provenance::IndexProof;
#[cfg(feature = "dag")]
mod client;
#[cfg(feature = "dag")]
pub use client::IndexClient;

#[cfg(feature = "dag")]
pub(super) const EXPLORE_LIMIT: usize = 16 * 1024;
#[cfg(feature = "dag")]
pub(super) const PROJECTION_LIMIT: usize = 32 * 1024 * 1024;

pub const SHARDS: usize = 192;
pub fn shard(term: &[u8]) -> usize {
    use std::hash::{Hash, Hasher};
    let mut h = rustc_hash::FxHasher::default();
    term.hash(&mut h);
    let kind = match term[0] {
        b'<' => 0,
        b'_' => 1,
        b'"' => 2,
        _ => panic!("invalid term"),
    };
    kind * 64 + (h.finish() as usize & 63)
}
