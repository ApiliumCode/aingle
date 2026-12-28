// Adapted from libp2p/if-watch. See ../UPSTREAM.md.
// SPDX-License-Identifier: Apache-2.0

//! IP address watching.
#![deny(missing_docs)]

pub use ipnet::{IpNet, Ipv4Net, Ipv6Net};

#[cfg(any(target_os = "macos", target_os = "ios"))]
#[path = "apple.rs"]
mod platform;
#[cfg(target_os = "linux")]
#[path = "linux.rs"]
mod platform;
#[cfg(target_os = "windows")]
#[path = "win.rs"]
mod platform;
#[cfg(not(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "windows",
    target_os = "linux"
)))]
#[path = "fallback.rs"]
mod platform;

pub use platform::tokio;

/// An address change event.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum IfEvent {
    /// A new local address has been added.
    Up(IpNet),
    /// A local address has been deleted.
    Down(IpNet),
}
