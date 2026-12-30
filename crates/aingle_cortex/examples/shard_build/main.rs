// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: MPL-2.0

#[cfg(all(feature = "dag", feature = "sparql"))]
mod partition;

#[cfg(all(feature = "dag", feature = "sparql"))]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let [input, output, width] = args.as_slice() else {
        return Err("Usage: shard_build INPUT.nt NEW_DIRECTORY WIDTH".into());
    };
    let width = width.to_str().ok_or("WIDTH must be a number")?.parse()?;
    let digests = partition::build(input.as_ref(), output.as_ref(), width)?;
    println!("{}", serde_json::to_string(&digests)?);
    Ok(())
}

#[cfg(not(all(feature = "dag", feature = "sparql")))]
fn main() {
    panic!("shard_build requires the dag and sparql features")
}
