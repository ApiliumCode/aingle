// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! One signed change against a single expected tip on a shared Sled database.
use super::*;
use crate::{dag::DagVerifyingKey, Error, GraphDB, Predicate, Result, Triple, TripleId};
use sled::transaction::{ConflictableTransactionError, Transactional};

fn storage(e: impl std::fmt::Display) -> Error {
    Error::Storage(e.to_string())
}

impl GraphDB {
    /// Append a verified insert, retraction, or mixed revision to a local persistent graph.
    /// The signed payload is the only source of mutations. Both trees commit together,
    /// before the exclusively borrowed graph publishes its updated in-memory indexes.
    pub fn commit_revision(
        &mut self,
        action: &DagAction,
        key: &DagVerifyingKey,
    ) -> Result<DagActionHash> {
        let dag = self
            .dag_store
            .as_mut()
            .ok_or_else(|| storage("Missing DAG"))?;
        if action.parents.len() != 1 || action.parents != dag.tips()? || !key.verify(action)? {
            return Err(storage("Invalid signature or stale revision"));
        }
        let parent = action.parents[0];
        let previous = dag.get(&parent)?.ok_or_else(|| storage("Missing parent"))?;
        if previous.compute_hash() != parent
            || (!previous.is_genesis() && !key.verify(&previous)?)
        {
            return Err(storage("Invalid parent"));
        }
        let ops = match &action.payload {
            DagPayload::Batch { ops } => ops.as_slice(),
            op => std::slice::from_ref(op),
        };
        let mut seen = HashSet::new();
        let mut changes = vec![];
        for op in ops {
            match op {
                DagPayload::TripleInsert { triples } => {
                    for row in triples {
                        let triple = Triple::new(
                            NodeId::named(&row.subject),
                            Predicate::named(&row.predicate),
                            json_to_graph_value(&row.object),
                        );
                        let id = triple.id();
                        if !seen.insert(id.clone())
                            || self.store.get(&id)?.is_some()
                            || Triple::from_bytes(&triple.to_bytes()).is_none()
                        {
                            return Err(storage("Duplicate or unsupported triple"));
                        }
                        changes.push((id, triple, true));
                    }
                }
                DagPayload::TripleDelete {
                    triple_ids,
                    subjects,
                } if subjects.len() == triple_ids.len() => {
                    for (raw, subject) in triple_ids.iter().zip(subjects) {
                        let id = TripleId::new(*raw);
                        let old = self
                            .store
                            .get(&id)?
                            .ok_or_else(|| storage("Missing triple"))?;
                        if !seen.insert(id.clone())
                            || old.subject.as_name() != Some(subject.as_str())
                        {
                            return Err(storage("Invalid retraction"));
                        }
                        changes.push((id, old, false));
                    }
                }
                _ => return Err(storage("Unsupported revision operation")),
            }
        }
        if changes.is_empty() {
            return Err(storage("Empty revision"));
        }
        let (db, index) = self.store.revision_parts()?;
        let data = db.open_tree("triples").map_err(storage)?;
        let log = db.open_tree("dag").map_err(storage)?;
        let hash = action.compute_hash();
        let author = (action.author.to_string(), action.seq);
        let authors = dag.author_index.get_mut().map_err(storage)?;
        let affected = dag.affected_index.get_mut().map_err(storage)?;
        let subjects = dag.subject_index.get_mut().map_err(storage)?;
        let tips = dag.tips.get_mut().map_err(storage)?;
        let count = dag.count.get_mut().map_err(storage)?;
        if authors
            .keys()
            .any(|(a, s)| a == &author.0 && *s >= action.seq)
        {
            return Err(storage("Non-monotonic author sequence"));
        }
        let mut writes = sled::Batch::default();
        for (id, triple, insert) in &changes {
            if *insert {
                writes.insert(id.as_bytes().as_slice(), triple.to_bytes());
            } else {
                writes.remove(id.as_bytes().as_slice());
            }
        }
        let key = action_key(&hash.0);
        let bytes = action.to_bytes();
        let parent_key = action_key(&parent.0);
        let parent_bytes = previous.to_bytes();
        let next = serialize_tips(&[hash.0]);
        (&data, &log)
            .transaction(|(triples, history)| {
                if history.get(TIPS_KEY)?.as_deref() != Some(parent.0.as_slice())
                    || history.get(&parent_key)?.as_deref() != Some(parent_bytes.as_slice())
                    || history.get(&key)?.is_some()
                {
                    return Err(ConflictableTransactionError::Abort(
                        "Stale or duplicate action",
                    ));
                }
                triples.apply_batch(&writes)?;
                history.insert(key.as_slice(), bytes.as_slice())?;
                history.insert(TIPS_KEY, next.as_slice())?;
                Ok(())
            })
            .map_err(storage)?;
        for (id, triple, insert) in changes {
            if insert {
                index.insert(&triple, id);
            } else {
                index.remove(&triple, &id);
            }
        }
        authors.insert(author, hash.0);
        for id in extract_affected_triple_ids(&action.payload) {
            affected.entry(id).or_default().push(hash.0);
        }
        for id in extract_subject_hashes(&action.payload) {
            subjects.entry(id).or_default().push(hash.0);
        }
        tips.advance(hash, &action.parents);
        *count += 1;
        db.flush().map_err(storage)?;
        Ok(hash)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dag::{DagSigningKey, TripleInsertPayload};
    use crate::{NodeId, Predicate, Triple, TriplePattern, Value};
    use aingle_time::Timestamp;

    #[test]
    fn revisions_preserve_old_edges_and_reject_stale_tampered_or_partial_edits() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_str().unwrap();
        let mut graph = GraphDB::sled_with_dag(path).unwrap();
        let root = graph.dag_store().unwrap().init_or_migrate(0).unwrap();
        let key = DagSigningKey::generate();
        let pk = key.verifying_key();
        let make = |parent, seq, payload| {
            let mut action = DagAction {
                author: NodeId::named("node:local"),
                parents: vec![parent],
                seq,
                payload,
                timestamp: Timestamp::now(),
                signature: None,
            };
            key.sign(&mut action);
            action
        };
        let add = |name| DagPayload::TripleInsert {
            triples: vec![TripleInsertPayload {
                subject: "urn:a".into(),
                predicate: "urn:p".into(),
                object: serde_json::json!({"node": name}),
                provenance: None,
            }],
        };
        let first = make(root, 1, add("urn:b"));
        let h1 = graph.commit_revision(&first, &pk).unwrap();
        let id = Triple::new(
            NodeId::named("urn:a"),
            Predicate::named("urn:p"),
            Value::Node(NodeId::named("urn:b")),
        )
        .id();
        let remove = DagPayload::TripleDelete {
            triple_ids: vec![*id.as_bytes()],
            subjects: vec!["urn:a".into()],
        };
        assert!(graph
            .commit_revision(&make(root, 2, add("urn:c")), &pk)
            .is_err());
        let mut changed = make(h1, 2, add("urn:c"));
        changed.payload = add("urn:bad");
        assert!(graph.commit_revision(&changed, &pk).is_err());
        let invalid = make(
            h1,
            2,
            DagPayload::Batch {
                ops: vec![
                    add("urn:c"),
                    DagPayload::TripleDelete {
                        triple_ids: vec![[0; 32]],
                        subjects: vec!["urn:a".into()],
                    },
                ],
            },
        );
        assert!(graph.commit_revision(&invalid, &pk).is_err());
        assert_eq!(graph.count(), 1);
        assert!(graph.get(&id).unwrap().is_some());
        assert_eq!(graph.dag_store().unwrap().tips().unwrap(), vec![h1]);
        let edit = make(
            h1,
            2,
            DagPayload::Batch {
                ops: vec![remove, add("urn:c")],
            },
        );
        let h2 = graph.commit_revision(&edit, &pk).unwrap();
        assert_eq!(
            graph
                .dag_store()
                .unwrap()
                .history(id.as_bytes(), 10)
                .unwrap()
                .len(),
            2
        );
        drop(graph);
        let graph = GraphDB::sled_with_dag(path).unwrap();
        assert_eq!(graph.dag_store().unwrap().tips().unwrap(), vec![h2]);
        assert_eq!(graph.dag_store().unwrap().action_count(), 3);
        assert_eq!(
            first.to_bytes(),
            graph
                .dag_store()
                .unwrap()
                .get(&h1)
                .unwrap()
                .unwrap()
                .to_bytes()
        );
        assert!(graph.dag_at(&h1).unwrap().0.get(&id).unwrap().is_some());
        assert!(graph.get(&id).unwrap().is_none());
        let current = graph.find(TriplePattern::any()).unwrap();
        assert_eq!(current.len(), 1);
        assert_eq!(current[0].object, Value::Node(NodeId::named("urn:c")));
        assert_eq!(
            graph
                .dag_at(&h2)
                .unwrap()
                .0
                .find(TriplePattern::any())
                .unwrap()[0]
                .id(),
            current[0].id()
        );
    }
}
