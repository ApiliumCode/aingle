// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

#![deny(missing_docs)]
//! Proxy transport module for kitsune-p2p

use derive_more::*;
use futures::future::FutureExt;
use ghost_actor::dependencies::must_future::MustBoxFuture;
use ghost_actor::GhostControlSender;
use kitsune_p2p_types::dependencies::ghost_actor;
use kitsune_p2p_types::dependencies::url2;
use kitsune_p2p_types::metrics::metric_task;
use kitsune_p2p_types::transport::*;
use kitsune_p2p_types::{tls::cert_digest, CertDigest};
use std::sync::Arc;

pub mod tx2;

mod proxy_url;
pub use proxy_url::*;

pub mod wire;
pub(crate) use wire::*;

mod wire_read;
mod wire_write;

mod tls_cli;
pub mod tls_file;
mod tls_srv;

#[cfg(test)]
mod tls_tests;

mod inner_listen;
pub use inner_listen::*;

mod config;
pub use config::*;
