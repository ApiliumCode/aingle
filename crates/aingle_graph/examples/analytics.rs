// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: MPL-2.0

//! Reproducible, validated CPU benchmark for the immutable graph kernels.
//! cargo run --release --locked -p aingle_graph --example analytics -- 100000 5
use aingle_graph::analytics::{Network, Path};
use serde_json::json;
use std::time::Instant;

fn main() {
    let mut args = std::env::args_os().skip(1);
    let n: usize = args.next().map_or(100_000, |x| {
        x.to_str()
            .expect("numeric argument")
            .parse()
            .expect("vertex count")
    });
    let samples: usize = args.next().map_or(5, |x| {
        x.to_str()
            .expect("numeric argument")
            .parse()
            .expect("repetitions")
    });
    assert!(
        args.next().is_none()
            && (1000..=1_000_000).contains(&n)
            && n.is_multiple_of(1000)
            && (1..=50).contains(&samples)
    );
    let start = Instant::now();
    // Disjoint 1000-vertex rings ensure a known component count. Eight
    // modular jumps and a local hub create unequal inbound degrees.
    let network = Network::from_edges(
        n,
        (0..n).flat_map(|u| {
            let base = u / 1000 * 1000;
            [1, 3, 7, 17, 31, 61, 127, 251, 509, 0]
                .into_iter()
                .enumerate()
                .map(move |(j, step)| {
                    let target = if step == 0 {
                        base
                    } else {
                        base + (u + step) % 1000
                    };
                    (u as u32, target as u32, u * 10 + j)
                })
        }),
    )
    .unwrap();
    assert_eq!(network.edges(), (n / 1000) * 9991);
    println!(
        "{}",
        json!({"kind":"projection","vertices":n,"assertions":n*10,"edges":network.edges(),"build_ms":start.elapsed().as_secs_f64()*1000.0})
    );
    for sample in 0..samples {
        let start = Instant::now();
        let rank = network.pagerank(20).unwrap();
        let pagerank = start.elapsed();
        assert!((rank.scores.iter().sum::<f64>() - 1.0).abs() < 1e-8);
        assert!(rank.scores[0] > rank.scores[1]);
        let start = Instant::now();
        let parts = network.weak_components();
        let components = start.elapsed();
        assert_eq!(parts.len(), n / 1000);
        assert!(parts.iter().all(|c| c.vertices == 1000 && c.edges == 9991));
        let start = Instant::now();
        let communities = network.communities(20).unwrap();
        let detected = start.elapsed();
        assert_eq!(
            communities.groups.iter().map(|g| g.vertices).sum::<usize>(),
            n
        );
        assert!(communities
            .membership
            .iter()
            .enumerate()
            .all(|(i, &r)| i / 1000 == (r as usize) / 1000));
        let start = Instant::now();
        let mut hops = 0;
        for i in 0..100 {
            let base = (i % (n / 1000)) * 1000;
            let source = base + (i * 37) % 1000;
            let destination = base + (i * 53 + 997) % 1000;
            let Path::Found(path) = network
                .shortest_path(source as u32, destination as u32, 16)
                .unwrap()
            else {
                panic!("missing route")
            };
            hops += path.len();
            assert!(path.len() <= 16);
        }
        let paths = start.elapsed();
        assert!(hops > 0);
        println!(
            "{}",
            json!({"kind":"measure","sample":sample,"iterations":20,"residual":rank.residual,
            "pagerank_ms":pagerank.as_secs_f64()*1000.0,"components_ms":components.as_secs_f64()*1000.0,
            "components":parts.len(),"communities":communities.groups.len(),"converged":communities.converged,"communities_ms":detected.as_secs_f64()*1000.0,"paths":100,"hops":hops,"paths_ms":paths.as_secs_f64()*1000.0})
        );
    }
}
