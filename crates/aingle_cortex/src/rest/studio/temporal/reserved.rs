// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! Look up write-once subjects through the same verified postings used by
//! temporal pages. Never populate the index from a proposed change.
use super::*;

impl Index {
    pub(in crate::rest::studio) fn sync_reserved(
        &mut self,
        graph: &GraphDB,
        key: &DagVerifyingKey,
        head: DagActionHash,
    ) -> Result<()> {
        // Only a published, durable tip is supplied by the exclusive writer.
        // On first use after reopen, verify the entire chain from genesis.
        if let Err(error) = self.extend(graph, key, head) {
            *self = Self::default();
            return Err(error);
        }
        Ok(())
    }

    pub(in crate::rest::studio) fn has_subject(&self, name: &str) -> Result<bool> {
        let rev = self.hashes.len().checked_sub(1).ok_or_else(invalid)?;
        Ok(self
            .subjects
            .get(name)
            .is_some_and(|ranks| ranks.prefix(ranks.slots.len(), rev) != 0))
    }

    pub(in crate::rest::studio) fn sole_literal(
        &self,
        name: &str,
        predicate: &str,
    ) -> Option<&str> {
        let rev = self.hashes.len().checked_sub(1)?;
        let ranks = self.subjects.get(name)?;
        if ranks.prefix(ranks.slots.len(), rev) != 1 {
            return None;
        }
        let row = &self.rows[ranks.select(0, rev)].wire;
        match &row.object {
            Object::Literal(value) if row.predicate.as_ref() == predicate => Some(value),
            _ => None,
        }
    }
}
