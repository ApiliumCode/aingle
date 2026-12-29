// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! An operator approves both mappings in a single countersigned revision.
//! Only the approved observer can subsequently assert its side of a shared link.
use super::{
    denied, identifier, name, GraphDB, HashMap, NodeId, Result, TripleInsertPayload, TriplePattern,
};
use serde::Deserialize;

pub(super) const PREFIX: &str = "urn:aingle:approval:v1:";
const GRANT: &str = "urn:aingle:approval:v1:grant";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Side {
    source: String,
    feed: String,
    producer: String,
    field: String,
    predicate: String,
    entity: String,
}

impl Side {
    fn valid(&self, pins: &HashMap<String, String>) -> bool {
        name(&self.source)
            && name(&self.feed)
            && hex64(&self.producer)
            && pins.get(&self.source) == Some(&self.producer)
            && (1..=48).contains(&self.field.len())
            && !self.field.as_bytes()[0].is_ascii_digit()
            && self
                .field
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
            && identifier(&self.predicate)
            && identifier(&self.entity)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Grant {
    version: u8,
    scope: String,
    project: String,
    left: Side,
    right: Side,
}

pub(super) fn hex64(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn parse(
    scope: &str,
    literal: &str,
    project: &str,
    pins: &HashMap<String, String>,
) -> Result<Grant> {
    if !hex64(scope) || literal.len() > 16384 {
        return Err(denied());
    }
    // Serde also accepts positional arrays for structs. Require JSON objects
    // and deserialize the original text so duplicate keys are still rejected.
    let shape: serde_json::Value = serde_json::from_str(literal).map_err(|_| denied())?;
    if !shape.is_object() || !shape["left"].is_object() || !shape["right"].is_object() {
        return Err(denied());
    }
    let grant: Grant = serde_json::from_str(literal).map_err(|_| denied())?;
    let (a, b) = (&grant.left, &grant.right);
    if grant.version != 1
        || grant.scope != scope
        || grant.project != project
        || !a.valid(pins)
        || !b.valid(pins)
        || a.entity != b.entity
        || a.feed == b.feed
        || (a.source == b.source) != (a.producer == b.producer)
    {
        return Err(denied());
    }
    Ok(grant)
}

pub(super) fn check(
    row: &TripleInsertPayload,
    project: &str,
    pins: &HashMap<String, String>,
) -> Result<()> {
    if row.predicate != GRANT || row.provenance.is_some() {
        return Err(denied());
    }
    let scope = row.subject.strip_prefix(PREFIX).ok_or_else(denied)?;
    parse(
        scope,
        row.object.as_str().ok_or_else(denied)?,
        project,
        pins,
    )?;
    Ok(())
}

pub(super) fn authorize(
    graph: &GraphDB,
    event: &super::Event,
    project: &str,
    pins: &HashMap<String, String>,
) -> Result<()> {
    for link in &event.relations {
        let Some(shared) = link.object.strip_prefix(super::SHARED) else {
            if !super::valid_link(link, &event.source) {
                return Err(denied());
            }
            continue;
        };
        let (scope, target) = shared.split_once(':').ok_or_else(denied)?;
        let (entity, digest) = target.split_once(':').ok_or_else(denied)?;
        let predicate = link
            .predicate
            .strip_prefix(super::RELATION)
            .ok_or_else(denied)?;
        if !hex64(scope) || !hex64(digest) {
            return Err(denied());
        }
        let rows = graph.find(TriplePattern::subject(NodeId::named(format!(
            "{PREFIX}{scope}"
        ))))?;
        let [row] = rows.as_slice() else {
            return Err(denied());
        };
        let aingle_graph::Value::String(literal) = &row.object else {
            return Err(denied());
        };
        if row.predicate.as_str() != GRANT {
            return Err(denied());
        }
        let grant = parse(scope, literal, project, pins)?;
        // Same-producer pairs retain the original source-local entity namespace.
        if grant.left.producer == grant.right.producer
            || ![&grant.left, &grant.right].iter().any(|side| {
                side.source == event.source
                    && event.agent == format!("urn:aingle:observer:{}:{}", side.source, side.feed)
                    && side.predicate == predicate
                    && side.entity == entity
            })
        {
            return Err(denied());
        }
    }
    Ok(())
}
