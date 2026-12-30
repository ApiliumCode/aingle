// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: MPL-2.0

//! Raft consensus for AIngle clustering.
//!
//! Uses openraft for leader election and log replication,
//! backed by the AIngle WAL for durable log storage.

pub mod consistency;
pub mod log_store;
pub mod network;
pub mod snapshot_builder;
pub mod state_machine;
#[cfg(feature = "dag")]
pub mod studio;
pub mod types;

pub use consistency::ConsistencyLevel;
pub use types::{CortexNode, CortexRequest, CortexResponse, CortexTypeConfig, NodeId};
