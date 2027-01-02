// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: MPL-2.0

//! Pull only, while the returning voter's original directory is locked and
//! before it participates in elections. Peers independently serialize their
//! committed projections. The lower ID supplies the image, the other only a
//! keyed attestation. Both cover the fresh challenge and the exact same bytes.

use super::*;
use crate::log_store::InstallMode;
use std::future::Future;

/// Includes the response authenticator. Cap both serialization and reception.
pub const MAX_TRANSFER_BYTES: usize = 256 * 1024 * 1024;
const TAG: usize = 32;

#[derive(Clone)]
pub struct StateTransfer {
    id: u64,
    key: [u8; 32],
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransferRequest {
    target: u64,
    source: u64,
    nonce: [u8; 32],
    tag: [u8; TAG],
}

/// Can be obtained only after both responses authenticate the same image.
pub struct VerifiedTransfer {
    target: u64,
    bytes: Vec<u8>,
}

/// Result of checking a stopped voter against the two live sources.
#[derive(Debug, PartialEq, Eq)]
pub enum TransferOutcome {
    /// The replayed local state already matched. No generation was published.
    Current(u64),
    /// A strictly newer authenticated checkpoint was published.
    Installed(u64),
}

// Compare the local serialization with the authenticated image as we go.
// Avoid keeping another potentially 256 MiB buffer for a current voter.
struct Remaining<'a>(&'a [u8]);

impl io::Write for Remaining<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0 = self
            .0
            .strip_prefix(buf)
            .ok_or_else(|| invalid("Studio state differs at the same committed index"))?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn others(id: u64) -> [u64; 2] {
    match id {
        1 => [2, 3],
        2 => [1, 3],
        3 => [1, 2],
        _ => unreachable!("checked voter ID"),
    }
}

impl StateTransfer {
    /// Use a group-scoped secret distinct from bearer and checkpoint keys.
    pub fn new(id: u64, key: [u8; 32]) -> io::Result<Self> {
        if !(1..=3).contains(&id) {
            return Err(invalid("invalid Studio voter ID"));
        }
        Ok(Self { id, key })
    }

    fn request_tag(&self, source: u64, target: u64, nonce: &[u8; 32]) -> blake3::Hash {
        let mut mac = blake3::Hasher::new_keyed(&self.key);
        mac.update(b"studio-pull-v1");
        mac.update(&source.to_be_bytes());
        mac.update(&target.to_be_bytes());
        mac.update(nonce);
        mac.finalize()
    }

    fn response_tag(&self, request: &TransferRequest, body: &[u8]) -> blake3::Hash {
        let mut mac = blake3::Hasher::new_keyed(&self.key);
        mac.update(b"studio-image-v1");
        mac.update(&request.tag);
        mac.update(body);
        mac.finalize()
    }

    /// Supply fresh OS randomness for every attempt. Send requests to the
    /// other two pinned endpoints in ascending voter ID order.
    pub fn requests(&self, nonce: [u8; 32]) -> [TransferRequest; 2] {
        others(self.id).map(|source| TransferRequest {
            source,
            target: self.id,
            nonce,
            tag: *self.request_tag(source, self.id, &nonce).as_bytes(),
        })
    }

    /// The leader must pass a live quorum read barrier. A follower can attest
    /// only to its own independently committed and applied projection.
    pub async fn export<F, Fut>(
        &self,
        studio: &StudioStateMachine,
        req: TransferRequest,
        read_index: F,
    ) -> io::Result<Vec<u8>>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = io::Result<()>>,
    {
        if req.source != self.id
            || !others(self.id).contains(&req.target)
            || self.request_tag(self.id, req.target, &req.nonce) != blake3::Hash::from(req.tag)
        {
            return Err(invalid("invalid Studio transfer request"));
        }
        let mut log = studio
            .persistence
            .as_ref()
            .ok_or(io::ErrorKind::Unsupported)?
            .log
            .clone();
        let vote = log
            .read_vote()
            .await?
            .ok_or_else(|| invalid("missing Studio vote"))?;
        if !vote.is_committed() || !others(req.target).contains(&vote.leader_id.node_id) {
            return Err(invalid("no active Studio leader among source voters"));
        }
        // Capture both peers' committed prefixes before the leader waits for
        // its quorum round trip. Later writes can proceed during that barrier
        // without changing the bytes we attest or invalidating this prefix.
        let journal = {
            let j = studio.journal.read().await;
            // A TripleId alone takes at least 65 JSON bytes (32 decimal
            // digits, 31 commas and brackets). Reject impossible images before
            // cloning a multi-million-row live map or sorting its keys.
            let minimum = j
                .live
                .len()
                .saturating_mul(65)
                .saturating_add(j.records.len().saturating_mul(64));
            let available = (MAX_TRANSFER_BYTES - TAG).checked_sub(minimum);
            if available
                .and_then(|n| {
                    j.live
                        .values()
                        .try_fold(n, |left, s| left.checked_sub(s.len()))
                })
                .is_none()
            {
                return Err(invalid("Studio projection exceeds transfer limit"));
            }
            j.clone()
        };
        let id = journal
            .applied
            .ok_or_else(|| invalid("empty Studio journal"))?;
        if id.leader_id != vote.leader_id
            || id.index == 0
            || journal.membership.log_id().is_none_or(|m| m.index != 0)
            || journal.membership.membership().voter_ids().ne(1..=3)
            || log
                .read_committed()
                .await?
                .is_none_or(|last| last.leader_id != id.leader_id || last.index < id.index)
        {
            return Err(invalid("Studio voter has no stable current-term commit"));
        }
        if vote.leader_id.node_id == self.id {
            read_index().await?;
        }
        if log.read_vote().await? != Some(vote) {
            return Err(invalid("Studio leadership changed during transfer"));
        }
        let projection = Projection {
            version: 1,
            project: studio.project.clone(),
            signer: studio.signer.clone(),
            binding: studio.binding.clone(),
            journal,
        };
        let source = self.clone();
        spawn_blocking(move || {
            let mut bytes = Vec::new();
            serde_json::to_writer(
                &mut PageWriter(&mut bytes, MAX_TRANSFER_BYTES - TAG),
                &projection,
            )?;
            let tag = source.response_tag(&req, &bytes);
            if source.id == others(req.target)[1] {
                return Ok(tag.as_bytes().to_vec());
            }
            bytes.extend_from_slice(tag.as_bytes());
            Ok(bytes)
        })
        .await?
    }

    /// Authenticate both sources before attempting to decode the image.
    /// WouldBlock means the witness did not attest these bytes. A concurrent
    /// commit and a bad witness are indistinguishable. Discard both responses
    /// and use a fresh challenge if retrying.
    pub fn verify(
        &self,
        nonce: [u8; 32],
        mut image: Vec<u8>,
        witness: &[u8],
    ) -> io::Result<VerifiedTransfer> {
        if !(TAG + 1..=MAX_TRANSFER_BYTES).contains(&image.len()) || witness.len() != TAG {
            return Err(invalid("invalid Studio transfer size"));
        }
        let [a, b] = self.requests(nonce);
        let (body, tag) = image.split_at(image.len() - TAG);
        let tag: [u8; TAG] = tag.try_into().map_err(|_| invalid("invalid image tag"))?;
        let witness: [u8; TAG] = witness.try_into().map_err(|_| invalid("invalid witness"))?;
        if self.response_tag(&a, body) != blake3::Hash::from(tag) {
            return Err(invalid("Studio image authentication failed"));
        }
        if self.response_tag(&b, body) != blake3::Hash::from(witness) {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "Studio witness did not authenticate the same image",
            ));
        }
        image.truncate(image.len() - TAG);
        Ok(VerifiedTransfer {
            target: self.id,
            bytes: image,
        })
    }
}

impl VerifiedTransfer {
    /// Consumes the fully replayed, exclusively locked original voter. Never
    /// enroll a missing directory, regress a vote or replace a committed fork.
    pub async fn install(self, local: StudioStateMachine) -> io::Result<u64> {
        match self.reconcile(local).await? {
            TransferOutcome::Installed(index) => Ok(index),
            TransferOutcome::Current(_) => Err(invalid("expected a newer Studio image")),
        }
    }

    /// As for install, but permit normal startup on an exact match. An equal
    /// index alone cannot establish that the signed state or fence agrees.
    pub async fn reconcile(self, local: StudioStateMachine) -> io::Result<TransferOutcome> {
        let p = local.persistence.ok_or(io::ErrorKind::Unsupported)?;
        let mut log = p.log;
        let old = local.journal.into_inner();
        let applied = old.applied.ok_or_else(|| invalid("empty Studio voter"))?;
        if log.read_committed().await? != Some(applied) {
            return Err(invalid("expected a replayed, enrolled Studio voter"));
        }
        let tail = log.get_log_state().await?.last_log_id;
        let ballot = log.read_vote().await?;
        let log = Arc::try_unwrap(log).map_err(|_| invalid("Studio target is still in use"))?;
        spawn_blocking(move || {
            let projection: Projection = serde_json::from_slice(&self.bytes)?;
            let j = projection.journal;
            let id = j.applied.ok_or_else(|| invalid("empty Studio image"))?;
            if projection.version != 1
                || projection.project != local.project
                || projection.signer != local.signer
                || projection.binding != local.binding
                || !others(self.target).contains(&id.leader_id.node_id)
                || id.index == 0
                || id.index == u64::MAX
                || j.membership != old.membership
                || j.membership.log_id().is_none_or(|m| m.index != 0)
                || j.membership.membership().voter_ids().ne(1..=3)
                || j.epoch < old.epoch
                || (j.epoch == old.epoch && j.owner != old.owner)
                || j.records.len() < old.records.len()
                || (old.user_required && !j.user_required)
            {
                return Err(invalid(
                    "mismatched Studio image identity, membership or fence",
                ));
            }
            // Never let peers reclassify post-claim edits as legacy records
            // without an individual proof. A partially imported local voter
            // already pins the maximum length of that legacy prefix.
            let required_from = if old.user_required {
                old.records.len() as u64
            } else {
                old.import_target.as_ref().map_or(u64::MAX, |(_, n)| *n)
            };
            j.validate_chain_from(&local.signer, required_from)?;
            let vote = VoteOf::<C>::new_committed(id.leader_id.term, id.leader_id.node_id);
            if id.index == applied.index {
                if id != applied || tail != Some(id) || ballot != Some(vote) {
                    return Err(invalid(
                        "Studio vote or log differs at the same committed index",
                    ));
                }
                // Include every field, including pending reservations and
                // partially imported state. Live rows serialize in key order.
                let local = Projection {
                    version: 1,
                    project: local.project,
                    signer: local.signer,
                    binding: local.binding,
                    journal: old,
                };
                let mut expected = Remaining(&self.bytes);
                serde_json::to_writer(&mut expected, &local)?;
                if !expected.0.is_empty() {
                    return Err(invalid("Studio state differs at the same committed index"));
                }
                return Ok(TransferOutcome::Current(id.index));
            }
            for (prev, next) in old.records.iter().zip(&j.records) {
                if serde_json::to_vec(prev)? != serde_json::to_vec(next)? {
                    return Err(invalid("Studio transfer would replace signed history"));
                }
            }
            if let Some((tip, n)) = &old.import_target {
                let matches = if j.epoch == 0 {
                    j.import_target == old.import_target
                } else {
                    usize::try_from(*n)
                        .ok()
                        .and_then(|n| n.checked_sub(1))
                        .and_then(|i| j.records.get(i))
                        .is_some_and(|r| r.hash == *tip)
                };
                if !matches {
                    return Err(invalid("Studio transfer changed pinned import target"));
                }
            }
            let meta = SnapshotMetaOf::<C> {
                last_log_id: Some(id),
                last_membership: j.membership,
            };
            log.compact_studio(&p.key, &meta, vote, &self.bytes, InstallMode::CatchUp)?;
            Ok(TransferOutcome::Installed(id.index))
        })
        .await?
    }
}
