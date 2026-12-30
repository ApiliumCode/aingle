// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: MPL-2.0

#[cfg(all(feature = "dag", feature = "sparql"))]
mod partition;

#[cfg(all(feature = "dag", feature = "sparql"))]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use clap::Parser;

    #[derive(Parser)]
    #[command(name = "shard_build", about = "Partition RDF into a new directory")]
    struct Options {
        input: std::path::PathBuf,
        new_directory: std::path::PathBuf,
        width: usize,
    }

    let options = Options::parse();
    let digests = partition::build(&options.input, &options.new_directory, options.width)?;
    println!("{}", serde_json::to_string(&digests)?);
    Ok(())
}

#[cfg(not(all(feature = "dag", feature = "sparql")))]
fn main() {
    panic!("shard_build requires the dag and sparql features")
}
