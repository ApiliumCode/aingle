// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! A synchronous second Sled volume for the private Studio writer. The standby
//! commits first. Only the already signed suffix can be replayed after a crash.
//! Neither a timer nor a local lock authorizes a second signing identity.
use super::*;
use aingle_graph::dag::DagSigningKey;
use std::{fs, io::Write};

#[cfg(test)]
mod tests;

pub(crate) struct Standby {
    graph: GraphDB,
    directory: PathBuf,
    binding: String,
    ready: bool,
}

pub(super) fn unavailable() -> Error {
    Error::Conflict("Studio standby unavailable. Restart and verify both histories.".into())
}

fn head(graph: &GraphDB) -> Result<DagActionHash> {
    let tips = graph.dag_store().ok_or_else(invalid)?.tips()?;
    match tips.as_slice() {
        [tip] => Ok(*tip),
        _ => Err(unavailable()),
    }
}

// Both histories have already been checked down to deterministic genesis.
// First prove ancestry without changing the destination. Keep hashes only.
fn replay(source: &GraphDB, target: &mut GraphDB, key: &DagVerifyingKey) -> Result<()> {
    let dag = source.dag_store().ok_or_else(invalid)?;
    let base = head(target)?;
    let mut cursor = head(source)?;
    let mut missing = Vec::new();
    while cursor != base {
        let action = dag.get(&cursor)?.ok_or_else(invalid)?;
        missing.push(cursor);
        cursor = *action.parents.first().ok_or_else(unavailable)?;
    }
    for hash in missing.into_iter().rev() {
        let action = dag.get(&hash)?.ok_or_else(invalid)?;
        if target.commit_revision(&action, key)? != hash {
            return Err(unavailable());
        }
    }
    Ok(())
}

impl Standby {
    pub(crate) fn open(
        primary: &mut GraphDB,
        key: &DagVerifyingKey,
        db: &Path,
        directory: &Path,
    ) -> Result<Self> {
        let pin = primary.studio_pair()?;
        if !directory.is_absolute() || matches!(pin, Some((true, _))) {
            return Err(unavailable());
        }
        recovery::verify_graph(primary, key)?;
        let db = db.canonicalize()?;
        if !directory.try_exists()? {
            if pin.is_some() {
                return Err(unavailable());
            }
            fs::create_dir_all(directory)?;
        }
        let directory = directory.canonicalize()?;
        if directory.starts_with(&db) || db.starts_with(&directory) {
            return Err(unavailable());
        }
        let marker = directory.join("pair");
        let store = directory.join("graph");
        let signer = key.to_hex();
        let id = if marker.try_exists()? {
            let binding = fs::read_to_string(&marker)?;
            let id = binding
                .strip_prefix(&format!("studio-ha-v1 {signer} "))
                .ok_or_else(unavailable)?;
            let id: [u8; 32] = hex::decode(id)
                .map_err(|_| unavailable())?
                .try_into()
                .map_err(|_| unavailable())?;
            if pin.is_some_and(|p| p != (false, id)) || (pin.is_some() && !store.is_dir()) {
                return Err(unavailable());
            }
            id
        } else {
            if pin.is_some() || fs::read_dir(&directory)?.next().is_some() {
                return Err(unavailable());
            }
            let id = rand::random::<[u8; 32]>();
            let mut file = fs::File::create_new(&marker)?;
            write!(file, "studio-ha-v1 {signer} {}", hex::encode(id))?;
            file.sync_all()?;
            #[cfg(unix)]
            fs::File::open(&directory)?.sync_all()?;
            id
        };
        let binding = format!("studio-ha-v1 {signer} {}", hex::encode(id));
        if fs::read_to_string(&marker)? != binding || store.is_symlink() {
            return Err(unavailable());
        }
        let mut graph = GraphDB::studio_writer(store.to_str().ok_or_else(invalid)?)?;
        let peer = graph.studio_pair()?;
        if peer.is_some_and(|p| p != (true, id)) || (pin.is_some() && peer.is_none()) {
            return Err(unavailable());
        }
        if peer.is_none() {
            graph.dag_store().ok_or_else(invalid)?.init_or_migrate(0)?;
        }
        recovery::verify_graph(&graph, key)?;
        if pin.is_some() {
            // A previously paired secondary cannot legitimately lag the primary.
            graph.require_user_revisions(key)?;
            replay(&graph, primary, key)?;
        } else {
            // A crash during initial enrollment can leave a partially seeded
            // copy. Never import an unknown branch into the original writer.
            if peer.is_some() && head(&graph)? != head(primary)? {
                return Err(unavailable());
            }
            replay(primary, &mut graph, key)?;
            graph.require_user_revisions(key)?;
        }
        if head(primary)? != head(&graph)? {
            return Err(unavailable());
        }
        graph.pin_studio_pair(true, id)?;
        primary.pin_studio_pair(false, id)?;
        Ok(Self {
            graph,
            directory,
            binding,
            ready: true,
        })
    }

    fn available(&self, parent: DagActionHash) -> bool {
        self.ready
            && self.directory.join("graph").is_dir()
            && fs::read_to_string(self.directory.join("pair")).is_ok_and(|s| s == self.binding)
            && head(&self.graph).is_ok_and(|h| h == parent)
    }

    pub(super) fn commit(
        &mut self,
        primary: &mut GraphDB,
        mut action: DagAction,
        signer: &DagSigningKey,
    ) -> Result<DagActionHash> {
        let parent = head(primary)?;
        if !self.available(parent) || action.parents != [parent] {
            self.ready = false;
            return Err(unavailable());
        }
        // Reject malformed edits before entering the uncertain I/O window.
        let DagPayload::Batch { ops } = &action.payload else {
            return Err(invalid());
        };
        let mut ids = HashSet::new();
        for op in ops {
            match op {
                DagPayload::TripleInsert { triples } => {
                    for row in triples {
                        let id = temporal::identity(row)?;
                        if primary.get(&id)?.is_some() || !ids.insert(id) {
                            return Err(invalid());
                        }
                    }
                }
                DagPayload::TripleDelete { triple_ids, .. } => {
                    for id in triple_ids {
                        if !ids.insert(TripleId::new(*id)) {
                            return Err(invalid());
                        }
                    }
                }
                DagPayload::Custom { .. } => {}
                _ => return Err(invalid()),
            }
        }
        if ids.is_empty() {
            return Err(invalid());
        }
        // No await or cancellation point between the two flushed transactions.
        // An ambiguous error poisons the writer until the next verified open.
        self.ready = false;
        signer.sign(&mut action);
        let key = signer.verifying_key();
        let hash = self.graph.commit_revision(&action, &key)?;
        if primary.commit_revision(&action, &key)? != hash {
            return Err(unavailable());
        }
        self.ready = true;
        Ok(hash)
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Status {
    enabled: bool,
    ready: bool,
    tip: String,
    standby_tip: Option<String>,
    signer: String,
    actions: usize,
}

pub(super) async fn status(State(state): State<AppState>) -> Result<Json<Status>> {
    let graph = state.graph.read().await;
    let tip = head(&graph)?;
    let standby = state
        .studio_standby
        .as_ref()
        .map(|s| s.lock().map_err(|_| unavailable()))
        .transpose()?;
    Ok(Json(Status {
        enabled: standby.is_some(),
        ready: standby.as_ref().is_some_and(|s| s.available(tip))
            && !state.witness_group.as_ref().is_some_and(|g| g.conflict()),
        tip: tip.to_hex(),
        standby_tip: standby
            .as_ref()
            .map(|s| head(&s.graph).map(|h| h.to_hex()))
            .transpose()?,
        signer: state.dag_verifying_key().ok_or_else(invalid)?.to_hex(),
        actions: graph.dag_store().ok_or_else(invalid)?.action_count(),
    }))
}
