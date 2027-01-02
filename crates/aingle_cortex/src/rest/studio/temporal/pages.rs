// Copyright 2019-2027 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: MPL-2.0

//! A disposable, signed accelerator for the current writer head. Only a
//! verified temporal replay can publish it. Historical queries, previews and
//! write authorization never consume it.
use super::*;
use aingle_graph::dag::DagSigningKey;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};

const DOMAIN: &str = "AIngle Studio writer page index v1";
const FILE: &str = "studio-pages-v1";
// Signed header: tip, ordinal, live count, estimated bytes, shapes, body and journal digests.
const HEADER: usize = 128;
// Live rows in signed order: triple id, origin, predicate byte length.
// The explicit length binds the boundary between predicate and object.
const ROW: usize = 68;
// Sorted lexicographically by subject digest and then big-endian global rank.
const POSTING: usize = 36;

pub(super) fn limit(offset: usize, limit: Option<usize>) -> Result<usize> {
    if limit.is_none() && !offset.is_multiple_of(8) {
        return Err(invalid());
    }
    let limit = limit.unwrap_or(8);
    (1..=512)
        .contains(&limit)
        .then_some(limit)
        .ok_or_else(invalid)
}

pub(super) fn frame(
    target: &str,
    rev: usize,
    total: usize,
    offset: usize,
    rows: Vec<Value>,
    summary: Summary,
) -> Value {
    let end = offset.saturating_add(rows.len());
    json!({
        "target":target,"ordinal":rev,"total":total,"offset":offset,
        "next":(end<total).then_some(end),"rows":rows,"paged":true,
        "maxEditableFacts":MAX_EDITABLE_FACTS, "archiveByAction":true,
        "estimatedBytes":summary.bytes, "hasShapes":summary.shapes > 0
    })
}

fn digest(key: &DagVerifyingKey, header: &[u8; HEADER]) -> DagActionHash {
    let mut hasher = blake3::Hasher::new_derive_key(DOMAIN);
    hasher.update(&key.as_bytes());
    hasher.update(header);
    DagActionHash(*hasher.finalize().as_bytes())
}

fn number(bytes: &[u8]) -> Result<usize> {
    u64::from_be_bytes(bytes.try_into().map_err(|_| invalid())?)
        .try_into()
        .map_err(|_| invalid())
}

pub(super) struct Snapshot {
    tip: DagActionHash,
    signer: DagVerifyingKey,
    rev: usize,
    count: usize,
    summary: Summary,
    body: Vec<u8>,
}

impl Snapshot {
    fn open(
        path: &Path,
        graph: &GraphDB,
        key: &DagVerifyingKey,
        tip: DagActionHash,
    ) -> Result<Option<Self>> {
        match fs::symlink_metadata(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
            Ok(m) if !m.is_file() => return Err(invalid()),
            _ => {}
        }
        let mut file = File::open(path)?;
        let mut header = [0; HEADER];
        let mut signature = [0; 64];
        file.read_exact(&mut header).map_err(|_| invalid())?;
        file.read_exact(&mut signature).map_err(|_| invalid())?;
        // Never allocate according to untrusted on-disk lengths.
        key.verify_digest(&digest(key, &header), &signature)
            .map_err(|_| invalid())?;
        let count = number(&header[40..48])?;
        let size = count.checked_mul(ROW + POSTING).ok_or_else(invalid)?;
        if count > MAX_EDITABLE_FACTS
            || file.metadata()?.len() != (HEADER + signature.len() + size) as u64
        {
            return Err(invalid());
        }
        if header[..32] != tip.0 {
            // A correctly signed old head cannot answer this request.
            return Ok(None);
        }
        let mut body = Vec::new();
        body.try_reserve_exact(size).map_err(|_| invalid())?;
        file.take(size as u64 + 1).read_to_end(&mut body)?;
        if body.len() != size
            || blake3::hash(&body).as_bytes() != &header[64..96]
            || graph.studio_journal_digest(key, tip)? != header[96..]
        {
            return Err(invalid());
        }
        Ok(Some(Self {
            tip,
            signer: key.clone(),
            rev: number(&header[32..40])?,
            count,
            summary: Summary {
                bytes: number(&header[48..56])?,
                shapes: number(&header[56..64])?,
                ..Default::default()
            },
            body,
        }))
    }

    fn page(
        &self,
        graph: &GraphDB,
        key: &DagVerifyingKey,
        subject: Option<&str>,
        offset: usize,
        limit: usize,
    ) -> Result<Value> {
        if key != &self.signer
            || graph.count() != self.count
            || self.rev.checked_add(1)
                != Some(graph.dag_store().ok_or_else(invalid)?.action_count())
        {
            return Err(invalid());
        }
        let (rows, postings) = self.body.split_at(ROW * self.count);
        let rows = rows.as_chunks::<ROW>().0;
        let postings = postings.as_chunks::<POSTING>().0;
        let selected = subject.map(|s| {
            let hash = blake3::hash(s.as_bytes());
            let needle = hash.as_bytes().as_slice();
            let start = postings.partition_point(|entry| &entry[..32] < needle);
            let end = postings.partition_point(|entry| &entry[..32] <= needle);
            &postings[start..end]
        });
        let total = selected.map_or(self.count, |range| range.len());
        let mut result = Vec::with_capacity(limit);
        for i in offset..offset.saturating_add(limit).min(total) {
            let rank = match selected {
                Some(range) => u32::from_be_bytes(range[i][32..].try_into().unwrap()) as usize,
                None => i,
            };
            let row = rows.get(rank).ok_or_else(invalid)?;
            let id = TripleId::new(row[..32].try_into().unwrap());
            let origin = DagActionHash(row[32..64].try_into().unwrap());
            let triple = graph.get(&id)?.ok_or_else(invalid)?;
            let name = triple.subject.as_name().ok_or_else(invalid)?;
            let predicate = triple.predicate.as_str();
            if triple.id() != id
                || predicate.len() != u32::from_be_bytes(row[64..].try_into().unwrap()) as usize
                || subject.is_some_and(|s| name != s)
            {
                return Err(invalid());
            }
            let object = match &triple.object {
                aingle_graph::Value::String(s) => json!(s),
                aingle_graph::Value::Node(node) => {
                    json!({"node":node.as_name().ok_or_else(invalid)?})
                }
                _ => return Err(invalid()),
            };
            result.push(json!({"subject":name,"predicate":predicate,"object":object,"id":id.to_hex(),"origin":origin.to_hex()}));
        }
        Ok(frame(
            &self.tip.to_hex(),
            self.rev,
            total,
            offset,
            result,
            self.summary,
        ))
    }
}

impl Index {
    pub(crate) fn persistent(db: &Path) -> Cache {
        Arc::new(Mutex::new(Self {
            page_file: Some(db.join(FILE)),
            ..Self::default()
        }))
    }

    pub(super) fn reset(&mut self) {
        *self = Self {
            page_file: self.page_file.take(),
            ..Self::default()
        };
    }

    #[cfg(test)]
    pub(in crate::rest::studio) fn serving_pages(&self) -> bool {
        self.hashes.is_empty() && self.snapshot.is_some()
    }

    pub(super) fn head_frame(
        &mut self,
        graph: &GraphDB,
        signer: &DagSigningKey,
        tip: DagActionHash,
        query: Query,
    ) -> Result<Value> {
        let Query::Frame {
            subject,
            offset,
            limit: requested,
            ..
        } = query
        else {
            return Err(invalid());
        };
        let limit = limit(offset, requested)?;
        let key = signer.verifying_key();
        let path = self.page_file.as_ref().ok_or_else(invalid)?.clone();
        if self.snapshot.as_ref().is_some_and(|s| s.tip != tip) {
            self.snapshot = None;
        }
        if self.snapshot.is_none() {
            self.snapshot = Snapshot::open(&path, graph, &key, tip)?;
        }
        if let Some(snapshot) = &self.snapshot {
            return snapshot.page(graph, &key, subject.as_deref(), offset, limit);
        }
        // Missing or stale. Reuse the normal verified replay and keep it in
        // memory for subsequent edits, without rewriting the file per edit.
        if let Err(error) = self.extend(graph, &key, tip) {
            self.reset();
            return Err(error);
        }
        let rev = self.revision(&tip.to_hex())?;
        if let Err(error) = self.publish(&path, signer, tip, rev, graph) {
            self.reset();
            return Err(error);
        }
        self.frame(rev, subject.as_deref(), offset, Some(limit))
    }

    fn publish(
        &self,
        path: &Path,
        signer: &DagSigningKey,
        tip: DagActionHash,
        rev: usize,
        graph: &GraphDB,
    ) -> Result<()> {
        let count = graph.count();
        if count > MAX_EDITABLE_FACTS {
            return Err(invalid());
        }
        let mut body = Vec::new();
        let size = count.checked_mul(ROW + POSTING).ok_or_else(invalid)?;
        body.try_reserve_exact(size).map_err(|_| invalid())?;
        body.resize(size, 0);
        let (rows, postings) = body.split_at_mut(ROW * count);
        let rows = rows.as_chunks_mut::<ROW>().0;
        let postings = postings.as_chunks_mut::<POSTING>().0;
        let mut rank = 0;
        let mut born = None;
        let mut origin = tip;
        for pos in 0..self.rows.len() {
            let fact = &self.rows[pos];
            if self.at(&fact.id, rev) != Some(pos) {
                continue;
            }
            if born != Some(fact.born) {
                born = Some(fact.born);
                origin = DagActionHash::from_hex(&self.hashes[fact.born]).ok_or_else(invalid)?;
            }
            let row = rows.get_mut(rank).ok_or_else(invalid)?;
            row[..32].copy_from_slice(fact.id.as_bytes());
            row[32..64].copy_from_slice(&origin.0);
            let len = u32::try_from(fact.wire.predicate.len()).map_err(|_| invalid())?;
            row[64..].copy_from_slice(&len.to_be_bytes());
            postings[rank][..32]
                .copy_from_slice(blake3::hash(fact.wire.subject.as_bytes()).as_bytes());
            postings[rank][32..].copy_from_slice(&(rank as u32).to_be_bytes());
            rank += 1;
        }
        if rank != count {
            return Err(invalid());
        }
        postings.sort_unstable();
        let mut header = [0; HEADER];
        header[..32].copy_from_slice(&tip.0);
        let summary = self.summaries[rev];
        for (field, n) in
            header[32..64]
                .chunks_exact_mut(8)
                .zip([rev, count, summary.bytes, summary.shapes])
        {
            field.copy_from_slice(&(n as u64).to_be_bytes());
        }
        header[64..96].copy_from_slice(blake3::hash(&body).as_bytes());
        header[96..].copy_from_slice(&graph.studio_journal_digest(&signer.verifying_key(), tip)?);
        let signature = signer.sign_hash(&digest(&signer.verifying_key(), &header));
        let tmp = path.with_extension(uuid::Uuid::new_v4().to_string());
        let mut options = OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp)?;
        let outcome = (|| {
            file.write_all(&header)?;
            file.write_all(&signature)?;
            file.write_all(&body)?;
            file.sync_all()?;
            drop(file);
            fs::rename(&tmp, path)
        })();
        if outcome.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        Ok(outcome?)
    }
}
