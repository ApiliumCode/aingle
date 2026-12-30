// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

#[cfg(all(feature = "dag", feature = "sparql"))]
mod partition;

#[cfg(all(feature = "dag", feature = "sparql"))]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().collect();
    if args.len() != 4 {
        return Err("Usage: shard_build INPUT.nt NEW_DIRECTORY WIDTH".into());
    }
    let digests = partition::build(args[1].as_ref(), args[2].as_ref(), args[3].parse()?)?;
    println!("{}", serde_json::to_string(&digests)?);
    Ok(())
}

#[cfg(not(all(feature = "dag", feature = "sparql")))]
fn main() {
    panic!("shard_build requires the dag and sparql features")
}
