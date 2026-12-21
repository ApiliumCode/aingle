// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! Profile the shipping GraphDB on the same prefix as the snapshot.
use aingle_cortex::sparql::{execute_query, parse_sparql};
use aingle_graph::{GraphDB, NodeId, Predicate, Triple, TriplePattern, Value};
use flate2::read::MultiGzDecoder;
use oxrdf::{vocab::xsd, Term};
use rustc_hash::FxHashMap;
use std::{
    fs::File,
    io::{BufRead, BufReader},
    path::Path,
    time::Instant,
};

fn node(raw: &str, blanks: &mut FxHashMap<String, u64>) -> NodeId {
    if raw.starts_with('<') {
        return NodeId::named(&raw[1..raw.len() - 1]);
    }
    assert!(raw.starts_with("_:"));
    let next = blanks.len() as u64;
    NodeId::Blank(*blanks.entry(raw.into()).or_insert(next))
}

pub fn run(path: &Path, n: usize) {
    let graph = GraphDB::memory().unwrap();
    let mut blanks = FxHashMap::default();
    let mut batch = Vec::new();
    let mut inserted = 0.0;
    let start = Instant::now();
    for line in BufReader::new(MultiGzDecoder::new(BufReader::new(
        File::open(path).unwrap(),
    )))
    .lines()
    .take(n)
    {
        let line = line.unwrap();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let [s, p, o] =
            super::build::split(line.as_bytes()).map(|b| std::str::from_utf8(b).unwrap());
        let object = if o.starts_with('"') {
            let Term::Literal(l) = o.parse::<Term>().unwrap() else {
                unreachable!()
            };
            match l.datatype() {
                xsd::STRING => Value::literal(l.value()),
                xsd::INTEGER => Value::Integer(l.value().parse().unwrap()),
                _ if l.language().is_some() => Value::LangString {
                    value: l.value().into(),
                    lang: l.language().unwrap().into(),
                },
                other => Value::typed(l.value(), other.as_str()),
            }
        } else {
            Value::Node(node(o, &mut blanks))
        };
        batch.push(Triple::new(
            node(s, &mut blanks),
            Predicate::named(&p[1..p.len() - 1]),
            object,
        ));
        if batch.len() == 8192 {
            let t = Instant::now();
            graph.insert_batch(std::mem::take(&mut batch)).unwrap();
            inserted += t.elapsed().as_secs_f64();
        }
    }
    let t = Instant::now();
    graph.insert_batch(batch).unwrap();
    inserted += t.elapsed().as_secs_f64();
    println!(
        "lines {n} triples {} wall {:.3}s insert {:.3}s",
        graph.count(),
        start.elapsed().as_secs_f64(),
        inserted
    );
    let p = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
    let pred = Predicate::named(p);
    for r in 0..4 {
        let t = Instant::now();
        let rows = graph
            .find(TriplePattern {
                subject: None,
                predicate: Some(pred.clone()),
                object: None,
            })
            .unwrap();
        println!(
            "find(type) {r} {} {:.3}ms",
            rows.len(),
            t.elapsed().as_secs_f64() * 1000.
        );
        let first = &rows[0];
        let t = Instant::now();
        for row in rows.iter().take(10000) {
            std::hint::black_box(
                graph
                    .find(TriplePattern {
                        subject: Some(row.subject.clone()),
                        predicate: Some(pred.clone()),
                        object: None,
                    })
                    .unwrap(),
            );
        }
        println!("10000 SP {r} {:.3}ms", t.elapsed().as_secs_f64() * 1000.);
        std::hint::black_box(first);
    }
    for q in ["SELECT (COUNT(*) AS ?n) WHERE { ?s ?p ?o }","SELECT (COUNT(?s) AS ?n) WHERE { ?s a ?o }","SELECT ?s ?o WHERE { ?s a ?o } LIMIT 10","SELECT (COUNT(*) AS ?n) WHERE { ?s a ?o . ?s <https://dblp.org/rdf/schema#hasSignature> ?sig }"] {
        let parsed=parse_sparql(q).unwrap();
        let mut times=Vec::new();
        for r in 0..4 {
            let t=Instant::now();
            let results=execute_query(&graph,&parsed).unwrap();
            if r>0 {times.push(t.elapsed().as_secs_f64()*1000.);}
            if r==0 {println!("{q} {:?}",results.bindings.unwrap().first());}
        }
        times.sort_by(f64::total_cmp);
        println!("median {:.3}ms {:?}",times[1],times);
    }
}
