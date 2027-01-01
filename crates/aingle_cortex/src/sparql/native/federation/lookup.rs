// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: MPL-2.0

//! Bounded subject lookups on a single immutable partition. The signed job
//! includes a commitment to the whole query but exposes only local subjects.
use super::*;
use crate::sparql::native::explore::postings;

pub(super) const MAX_REPLY: usize = 64 * 1024;
const MAX_OBJECTS: usize = 256;
const MAX_DATA: usize = 32 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Query {
    pub subjects: Vec<String>,
    pub predicates: Vec<String>,
}

impl Query {
    pub fn valid(&self) -> bool {
        (1..=16).contains(&self.subjects.len())
            && self
                .subjects
                .iter()
                .all(|s| s.len() <= 512 && oxrdf::NamedNode::new(s.as_str()).is_ok())
            && self.subjects.iter().collect::<HashSet<_>>().len() == self.subjects.len()
            && valid_predicates(&self.predicates)
    }

    pub fn jobs(
        &self,
        width: usize,
        revision: &str,
        nonce: &str,
    ) -> Result<Vec<Job>, &'static str> {
        if !self.valid()
            || !valid_hash(revision)
            || !valid_hash(nonce)
            || !(1..=MAX_WIDTH).contains(&width)
        {
            return Err("invalid lookup");
        }
        let plan = blake3::hash(&serde_json::to_vec(self).map_err(|_| "invalid query")?)
            .to_hex()
            .to_string();
        let mut subjects = vec![Vec::new(); width];
        for s in &self.subjects {
            let slot = partition(&format!("<{s}>"), width).map_err(|_| "invalid subject")?;
            subjects[slot].push(s.clone());
        }
        Ok(subjects
            .into_iter()
            .enumerate()
            .filter(|(_, group)| !group.is_empty())
            .map(|(slot, subjects)| Job {
                partition: Partition { slot, width },
                revision: revision.to_owned(),
                nonce: nonce.to_owned(),
                plan: plan.clone(),
                query: Query {
                    subjects,
                    predicates: self.predicates.clone(),
                },
            })
            .collect())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::sparql::native) struct Job {
    pub(super) partition: Partition,
    revision: String,
    nonce: String,
    plan: String,
    query: Query,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Row {
    subject: String,
    /// One list per predicate in caller order. Empty lists attest absence.
    values: Vec<Vec<String>>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::sparql::native) struct Signed {
    pub(super) rows: Vec<Row>,
    pub(super) signature: Vec<u8>,
}

impl Job {
    pub(super) fn challenge(
        &self,
        digest: &str,
        action: &str,
        rows: &[Row],
    ) -> Result<DagActionHash, &'static str> {
        let bytes = serde_json::to_vec(&(
            "aingle.rdf.subject-shard.lookup.v1",
            self,
            digest,
            action,
            rows,
        ))
        .map_err(|_| "invalid lookup receipt")?;
        Ok(DagActionHash(*blake3::hash(&bytes).as_bytes()))
    }

    pub(super) fn check_rows(&self, rows: &[Row], triples: usize) -> Result<(), &'static str> {
        if rows.len() != self.query.subjects.len() {
            return Err("incomplete subject list");
        }
        let mut count = 0;
        let mut bytes = 0;
        for (row, subject) in rows.iter().zip(&self.query.subjects) {
            if &row.subject != subject || row.values.len() != self.query.predicates.len() {
                return Err("unexpected lookup row");
            }
            for values in &row.values {
                count += values.len();
                if count > MAX_OBJECTS.min(triples)
                    || !values.windows(2).all(|pair| pair[0] < pair[1])
                {
                    return Err("invalid lookup cardinality or order");
                }
                for term in values {
                    bytes += term.len();
                    if bytes > MAX_DATA || term.parse::<oxrdf::Term>().is_err() {
                        return Err("invalid lookup object");
                    }
                }
            }
        }
        Ok(())
    }

    pub(in crate::sparql::native) fn sign(
        self,
        owner: Partition,
        db: &Snapshot,
        action: &DagActionHash,
        key: &DagSigningKey,
    ) -> Result<Signed, &'static str> {
        if self.partition != owner
            || !valid_hash(&self.revision)
            || !valid_hash(&self.nonce)
            || !valid_hash(&self.plan)
            || !self.query.valid()
            || self
                .query
                .subjects
                .iter()
                .any(|s| partition(&format!("<{s}>"), owner.width).ok() != Some(owner.slot))
        {
            return Err("invalid lookup placement");
        }
        let columns = self
            .query
            .predicates
            .iter()
            .map(|p| db.id(&format!("<{p}>")))
            .collect::<Vec<_>>();
        let mut rows = Vec::new();
        let mut remaining = MAX_DATA;
        let mut objects = MAX_OBJECTS;
        for subject in &self.query.subjects {
            let id = db.id(&format!("<{subject}>"));
            let mut values = Vec::with_capacity(columns.len());
            for &column in &columns {
                let mut cell = Vec::new();
                if let (Some(s), Some(p)) = (id, column) {
                    let links = postings(db.rows(p, false), s);
                    objects = objects
                        .checked_sub(links.len())
                        .ok_or("too many lookup objects")?;
                    for &link in links {
                        let text = db.text(link as u32);
                        remaining = remaining
                            .checked_sub(text.len())
                            .ok_or("lookup exceeds byte limit")?;
                        cell.push(text.to_owned());
                    }
                    cell.sort_unstable();
                }
                values.push(cell);
            }
            rows.push(Row {
                subject: subject.clone(),
                values,
            });
        }
        let hash = self.challenge(&db.digest.to_hex(), &action.to_hex(), &rows)?;
        let signed = Signed {
            rows,
            signature: key.sign_hash(&hash),
        };
        if serde_json::to_vec(&signed)
            .map_err(|_| "invalid lookup response")?
            .len()
            > MAX_REPLY
        {
            return Err("oversized lookup response");
        }
        Ok(signed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn query(subjects: &[&str]) -> Query {
        Query {
            subjects: subjects.iter().map(|s| s.to_string()).collect(),
            predicates: vec!["urn:p".into()],
        }
    }

    #[test]
    fn remote_subjects_affect_the_receipt_but_are_not_sent_to_the_worker() {
        let revision = "a".repeat(64);
        let nonce = "b".repeat(64);
        // These IRIs exercise both slots in the signed two-worker example.
        let batch = query(&[
            "urn:studio:plant",
            "urn:studio:station1",
            "urn:studio:station2",
        ]);
        let jobs = batch.jobs(2, &revision, &nonce).unwrap();
        assert_eq!(jobs.len(), 2);
        assert_eq!(
            jobs[0].query.subjects,
            ["urn:studio:plant", "urn:studio:station2"]
        );
        assert_eq!(jobs[1].query.subjects, ["urn:studio:station1"]);
        let local = jobs[0].query.jobs(2, &revision, &nonce).unwrap();
        assert_eq!(local.len(), 1);
        assert_eq!(jobs[0].partition, local[0].partition);
        assert_ne!(
            jobs[0].challenge("digest", "action", &[]).unwrap(),
            local[0].challenge("digest", "action", &[]).unwrap()
        );
    }

    #[test]
    fn invalid_subjects_and_malformed_cells_fail_closed() {
        for bad in [
            query(&[]),
            query(&["urn:a", "urn:a"]),
            query(&["_:b"]),
            query(&["<urn:a>"]),
        ] {
            assert!(!bad.valid());
        }
        let job = query(&["urn:s"])
            .jobs(1, &"a".repeat(64), &"b".repeat(64))
            .unwrap()
            .remove(0);
        let check = |values| {
            job.check_rows(
                &[Row {
                    subject: "urn:s".into(),
                    values,
                }],
                300,
            )
        };
        assert!(check(vec![vec![]]).is_ok());
        assert!(check(vec![]).is_err());
        assert!(check(vec![vec!["<urn:b>".into(), "<urn:a>".into()]]).is_err());
        assert!(check(vec![vec!["<urn:a>".into(), "<urn:a>".into()]]).is_err());
        assert!(check(vec![vec!["not an RDF term".into()]]).is_err());
        assert!(check(vec![vec![format!("\"{}\"", "x".repeat(MAX_DATA))]]).is_err());
        assert!(check(vec![(0..257).map(|i| format!("<urn:{i:03}>")).collect()]).is_err());
    }
}
