// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! Per-request reasoning over a single verified revision. The only persisted
//! facts in the reply are the signed premises, identified by origin and ID.
use super::*;
use aingle_logic::{
    engine::entailment::{Statement, Step, Term, MAX_DEPTH, MAX_INPUT},
    RuleEngine,
};
use std::collections::{BTreeSet, VecDeque};

const INPUT_BYTES: usize = 1024 * 1024;
// Bound repeated joins and proof construction even for legacy actions with
// a single, very large literal. The Studio term limit is 2048 characters.
const MAX_TERM_BYTES: usize = 8192;
const MAX_PROOF: usize = 64;
const REPLY_BYTES: usize = 2 * 1024 * 1024;

impl Wire {
    fn within_reasoning_bounds(&self) -> bool {
        let object = match &self.object {
            Object::Node { node } => node.len(),
            Object::Literal(value) => value.len(),
        };
        self.subject.len().max(self.predicate.len()).max(object) <= MAX_TERM_BYTES
    }

    fn assertion(&self) -> Statement<'_> {
        Statement {
            subject: &self.subject,
            predicate: &self.predicate,
            object: match &self.object {
                Object::Node { node } => Term::Iri(node),
                Object::Literal(value) => Term::Literal(value),
            },
        }
    }
}

fn payload(statement: Statement<'_>) -> TripleInsertPayload {
    TripleInsertPayload {
        subject: statement.subject.into(),
        predicate: statement.predicate.into(),
        object: match statement.object {
            Term::Iri(node) => json!({"node":node}),
            Term::Literal(s) => json!(s),
        },
        provenance: None,
    }
}

// Stop before allocating a large JSON tree. A bounded proof is returned in
// full or omitted, so there are no dangling premise IDs in partial results.
fn proof(steps: &[Step<'_>], goal: usize) -> Option<BTreeSet<usize>> {
    let mut pending = vec![goal];
    let mut needed = BTreeSet::new();
    while let Some(i) = pending.pop() {
        if needed.insert(i) {
            if needed.len() > MAX_PROOF {
                return None;
            }
            pending.extend(&steps[i].premises);
        }
    }
    Some(needed)
}

impl Index {
    fn reason_input(&self, rev: usize, subject: &str) -> (Vec<usize>, bool) {
        let total = self.all.prefix(self.rows.len(), rev);
        if total <= MAX_INPUT && self.summaries[rev].bytes <= INPUT_BYTES {
            let positions: Vec<_> = (0..total)
                .map(|i| self.all.select(i, rev))
                .filter(|&i| self.rows[i].wire.within_reasoning_bounds())
                .collect();
            let partial = positions.len() != total;
            return (positions, partial);
        }
        // Never iterate all 10M rows to answer one local question. Visit the
        // seed, its predicates (schema), and reachable named objects in order.
        // Incoming-only edges may be outside this scope, even when it fits.
        let mut positions = Vec::new();
        let mut seen = HashSet::new();
        let mut queue = VecDeque::from([subject]);
        let mut budget = INPUT_BYTES;
        let mut visited = 0;
        while let Some(name) = queue.pop_front() {
            if !seen.insert(name) {
                continue;
            }
            let Some(ranks) = self.subjects.get(name) else {
                continue;
            };
            for i in 0..ranks.prefix(ranks.slots.len(), rev).min(256) {
                if visited == MAX_INPUT {
                    return (positions, true);
                }
                visited += 1;
                let pos = ranks.select(i, rev);
                if !self.rows[pos].wire.within_reasoning_bounds() {
                    continue;
                }
                let row = self.rows[pos].wire.assertion();
                let object = match row.object {
                    Term::Iri(s) | Term::Literal(s) => s,
                };
                let bytes = row.subject.len() + row.predicate.len() + object.len();
                if bytes > budget {
                    return (positions, true);
                }
                positions.push(pos);
                budget -= bytes;
                queue.push_back(row.predicate);
                if let Term::Iri(node) = row.object {
                    queue.push_back(node);
                }
            }
        }
        (positions, true)
    }

    pub(super) fn reason(
        &self,
        rev: usize,
        subject: &str,
        depth: Option<usize>,
        limit: Option<usize>,
    ) -> Result<Value> {
        let depth = depth.unwrap_or(6);
        let limit = limit.unwrap_or(32);
        if !(1..=MAX_DEPTH).contains(&depth)
            || !(1..=64).contains(&limit)
            || subject.is_empty()
            || subject.len() > 4096
            || !["urn:", "http://", "https://"]
                .iter()
                .any(|prefix| subject.starts_with(prefix) && subject.len() > prefix.len())
            || subject
                .chars()
                .any(|c| c <= ' ' || r#"<>"{}|\^`"#.contains(c))
        {
            return Err(invalid());
        }
        let (positions, local) = self.reason_input(rev, subject);
        let input: Vec<_> = positions
            .iter()
            .map(|&i| self.rows[i].wire.assertion())
            .collect();
        let mut engine = RuleEngine::new();
        engine.set_max_depth(depth);
        let closure = engine.entail(&input).map_err(|_| invalid())?;
        let mut truncated = local || closure.truncated;
        let mut rows = Vec::new();
        let mut included = HashSet::new();
        let mut inferences = Vec::new();
        // Include ample room for the subject, signature, revision IDs and
        // array separators added by the temporal envelope.
        let mut remaining = REPLY_BYTES - 16 * 1024;
        for (i, step) in closure.steps.iter().enumerate() {
            if step.source.is_some() || step.statement.subject != subject {
                continue;
            }
            let conclusion = payload(step.statement);
            let id = identity(&conclusion)?;
            if self.at(&id, rev).is_some() {
                continue;
            }
            if inferences.len() == limit {
                truncated = true;
                break;
            }
            let Some(needed) = proof(&closure.steps, i) else {
                truncated = true;
                continue;
            };
            let mut support = Vec::new();
            let mut rules = Vec::new();
            let mut evidence = Vec::new();
            let mut explanation = Vec::new();
            let mut ids = HashMap::new();
            for node in needed {
                let part = &closure.steps[node];
                if let Some(source) = part.source {
                    let pos = positions[source];
                    let fact = &self.rows[pos];
                    let key = fact.id.to_hex();
                    if !included.contains(&pos) {
                        let row = json!({"subject":fact.wire.subject.as_ref(), "predicate":fact.wire.predicate.as_ref(),
                            "object":fact.wire.object, "id":key, "origin":self.hashes[fact.born]});
                        evidence.push((pos, row));
                    }
                    support.push(key.clone());
                    ids.insert(node, key);
                } else {
                    let fact = payload(part.statement);
                    let key = identity(&fact)?.to_hex();
                    let premises: Vec<_> = part.premises.iter().map(|n| &ids[n]).collect();
                    explanation.push(
                        json!({"id":key,"subject":fact.subject,"predicate":fact.predicate,
                        "object":fact.object,"rule":part.rule,"premises":premises}),
                    );
                    rules.push(part.rule);
                    ids.insert(node, key);
                }
            }
            let result = json!({"id":id.to_hex(),"subject":subject,"predicate":conclusion.predicate,
              "object":conclusion.object,"rule":step.rule,"depth":step.depth,
              "support":support,"rules":rules,"steps":explanation});
            let bytes = serde_json::to_vec(&result).map_err(|_| invalid())?.len()
                + serde_json::to_vec(&evidence).map_err(|_| invalid())?.len();
            if bytes > remaining {
                truncated = true;
                break;
            }
            remaining -= bytes;
            for (pos, row) in evidence {
                included.insert(pos);
                rows.push(row);
            }
            inferences.push(result);
        }
        Ok(
            json!({"target":self.hashes[rev],"subject":subject,"depth":depth,"limit":limit,
            "scope":if local {"neighborhood"} else {"revision"}, "examined":input.len(),
            "truncated":truncated,"inferences":inferences,"rows":rows}),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aingle_logic::engine::entailment::{RDF_TYPE, SUBCLASS};

    fn edge(s: &str, p: &str, o: &str) -> TripleInsertPayload {
        payload(Statement {
            subject: s,
            predicate: p,
            object: Term::Iri(o),
        })
    }

    fn snapshot(triples: Vec<TripleInsertPayload>) -> Index {
        let mut index = Index::default();
        index.hashes.push("a".repeat(64));
        index.summaries.push(Default::default());
        index
            .change(0, &DagPayload::TripleInsert { triples })
            .unwrap();
        index
    }

    #[test]
    fn large_revision_uses_signed_order_neighborhood_and_complete_proofs() {
        let mut rows: Vec<_> = (0..MAX_INPUT + 1)
            .map(|i| edge("urn:other", "urn:p", &format!("urn:{i}")))
            .collect();
        rows.extend([
            edge("urn:x", RDF_TYPE, "urn:a"),
            edge("urn:a", SUBCLASS, "urn:b"),
            edge("urn:b", SUBCLASS, "urn:c"),
        ]);
        let index = snapshot(rows);
        let report = index.reason(0, "urn:x", None, None).unwrap();
        assert_eq!(report["truncated"], true);
        assert_eq!(report["scope"], "neighborhood");
        assert_eq!(report["examined"], 3);
        assert_eq!(report["rows"].as_array().unwrap().len(), 3);
        let inferred = report["inferences"].as_array().unwrap();
        assert_eq!(inferred.len(), 2);
        assert_eq!(inferred[1]["object"]["node"], "urn:c");
        assert_eq!(inferred[1]["support"].as_array().unwrap().len(), 3);
        let mut ids: HashSet<_> = report["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["id"].as_str().unwrap())
            .collect();
        for step in inferred[1]["steps"].as_array().unwrap() {
            assert!(step["premises"]
                .as_array()
                .unwrap()
                .iter()
                .all(|id| ids.contains(id.as_str().unwrap())));
            assert!(ids.insert(step["id"].as_str().unwrap()));
        }
        let one = index.reason(0, "urn:x", None, Some(1)).unwrap();
        assert_eq!(one["inferences"], json!([inferred[0]]));
        assert_eq!(one["rows"].as_array().unwrap().len(), 2);
        let broad = index.reason(0, "urn:other", None, None).unwrap();
        assert_eq!(broad["examined"], 256);
    }

    #[test]
    fn escaped_literal_expansion_stays_in_the_response_budget() {
        use aingle_logic::engine::entailment::SUBPROPERTY;
        let mut rows: Vec<_> = (0..64)
            .map(|i| edge("urn:p", SUBPROPERTY, &format!("urn:q{i}")))
            .collect();
        let mut data = edge("urn:x", "urn:p", "urn:unused");
        data.object = json!("\u{1}".repeat(MAX_TERM_BYTES));
        rows.push(data);
        let report = snapshot(rows).reason(0, "urn:x", None, Some(64)).unwrap();
        let count = report["inferences"].as_array().unwrap().len();
        assert!((1..64).contains(&count));
        assert_eq!(report["truncated"], true);
        assert_eq!(report["scope"], "revision");
        // Exactly one shared data row and one distinct schema row per proof.
        assert_eq!(report["rows"].as_array().unwrap().len(), count + 1);
        assert!(serde_json::to_vec(&report).unwrap().len() < REPLY_BYTES);
    }

    #[test]
    fn oversized_legacy_terms_never_reach_the_closure() {
        let index = snapshot(vec![edge(
            "urn:x",
            RDF_TYPE,
            &"a".repeat(MAX_TERM_BYTES + 1),
        )]);
        let report = index.reason(0, "urn:x", None, None).unwrap();
        assert_eq!(report["truncated"], true);
        assert_eq!(report["examined"], 0);
        assert_eq!(report["inferences"], json!([]));
    }
}
