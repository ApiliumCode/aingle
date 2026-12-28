# Witness transport sources

The public Córtex API still uses libp2p 0.57.1. The Tokio transports below
are private modules, built for the default `witness-internet` feature.
Cargo does not propagate workspace patches to registry consumers. The
registry's if-watch 3.2.2 uses netlink-packet-core 0.8.2 and pulls in the
unmaintained paste macro on Linux (RUSTSEC-2024-0436).

| Directory | Source | License |
| --- | --- | --- |
| tcp | [libp2p-tcp 0.45.0](https://github.com/libp2p/rust-libp2p/tree/7171dce2f90c05ba7892d4ba926abb1881db27c7/transports/tcp/src) | MIT, notices in source |
| quic | [libp2p-quic 0.14.0](https://github.com/libp2p/rust-libp2p/tree/7171dce2f90c05ba7892d4ba926abb1881db27c7/transports/quic/src) | MIT, notices in source |
| if_watch | [if-watch 3.2.2, netlink update](https://github.com/libp2p/if-watch/tree/b30a9c1a43a1553710ca247fa5707d28ab9dd179/src) by David Craven and Parity Technologies Limited | Apache-2.0 option, see LICENSE-APACHE |

Local changes adapt module paths, Tokio feature gates, private exports,
edition 2021 syntax, error construction and formatting. Standalone examples,
unused setters, dummy runtime and smol support are omitted. The TCP and
QUIC tests run as Córtex tests. The watcher uses the same netlink 0.9 stack
as the 0.13.0 source build. Noise, TLS, QUIC, Yamux and peer identity
implementations remain registry dependencies.

The builder in mod.rs keeps the libp2p 0.57.1 transport order, authentication,
multiplexing, and ten-second connection timeout. Enable Tokio on libp2p-swarm
directly. The facade's Tokio feature also resolves optional transport packages
in the packaged lockfile.

## Updating

The registry job audits both the packaged lockfile and the separately tracked
upstream versions in `scripts/audit-witness-sources.sh`. Update the inventory
and this table together. Review upstream fixes on every release. Once
[if-watch #55](https://github.com/libp2p/if-watch/pull/55) or an equivalent
fix ships, try the upstream Tokio builder again. Remove these private modules
and the inventory when the isolated archive and fresh consumer pass strict
RustSec checks, signed relay tests and both direct transport tests.
