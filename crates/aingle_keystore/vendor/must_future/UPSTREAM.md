# must_future 0.1.2

Source [neonphog/must_future](https://github.com/neonphog/must_future/tree/d8f2ea08928f5a13c603dd0cb90211e4621bd24f), Apache-2.0.
The crates.io archive has SHA-256 `a160ffed3c2f98d2906c67a9b6e4e1f09cca7e17e3f780286a349061459eeebe`.

The local copy projects the pinned future using pin-project-lite, which also
generates the conditional Unpin implementation. It no longer needs pin-utils.
The tests use Tokio 1. The public future types are shared by all legacy actor
clients. Remove this copy when upstream drops pin-utils.
