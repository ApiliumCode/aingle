// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! Operator-owned write grants. Resolve the registered account/key once per
//! revision, then check every fact against the same immutable policy.
use super::{DagVerifyingKey, Error, Result, UserProof};
use serde::Deserialize;
use std::{collections::HashSet, fs::File, io::Read, path::Path};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    version: u8,
    roles: Vec<Role>,
    bindings: Vec<Binding>,
    #[serde(default)]
    schema_prefixes: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Role {
    name: String,
    grants: Vec<Grant>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    account: String,
    key: String,
    roles: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Grant {
    actions: Vec<Action>,
    subject_prefix: String,
    predicate: String,
    #[serde(default)]
    schema: bool,
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(super) enum Action {
    Insert,
    Remove,
}

pub(super) struct Permissions {
    grants: Vec<Grant>,
    schema_prefixes: Vec<String>,
}

fn invalid_policy() -> Error {
    Error::Forbidden("Invalid or unavailable Studio policy".into())
}

fn denied() -> Error {
    Error::Forbidden("Studio policy denies this revision".into())
}

fn valid_filter(s: &str) -> bool {
    !s.is_empty() && !s.contains(char::is_whitespace) && (s == "*" || !s.contains('*'))
}

impl Policy {
    fn validate(&self) -> Result<()> {
        if self.version != 1
            || self
                .schema_prefixes
                .iter()
                .any(|s| !valid_filter(s) || s == "*")
        {
            return Err(invalid_policy());
        }
        let mut names = HashSet::new();
        for role in &self.roles {
            if role.name.trim().is_empty()
                || !names.insert(&role.name)
                || role.grants.iter().any(|grant| {
                    !valid_filter(&grant.subject_prefix)
                        || !valid_filter(&grant.predicate)
                        || !matches!(
                            grant.actions.as_slice(),
                            [_] | [Action::Insert, Action::Remove]
                                | [Action::Remove, Action::Insert]
                        )
                })
            {
                return Err(invalid_policy());
            }
        }
        let mut accounts = HashSet::new();
        for binding in &self.bindings {
            if binding.account.is_empty()
                || binding.account.len() > 80
                || !binding
                    .account
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-@".contains(&b))
                || !accounts.insert(&binding.account)
                || !DagVerifyingKey::from_hex(&binding.key)
                    .is_ok_and(|key| key.to_hex() == binding.key)
                || binding.roles.iter().any(|name| !names.contains(name))
            {
                return Err(invalid_policy());
            }
        }
        Ok(())
    }
}

impl Permissions {
    pub(super) fn load(path: &Path, actor: &UserProof) -> Result<Self> {
        const MAX_BYTES: u64 = 1024 * 1024;
        if !path.is_absolute() {
            return Err(invalid_policy());
        }
        let mut bytes = Vec::new();
        File::open(path)
            .and_then(|f| f.take(MAX_BYTES + 1).read_to_end(&mut bytes))
            .map_err(|_| invalid_policy())?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err(invalid_policy());
        }
        let policy: Policy = serde_json::from_slice(&bytes).map_err(|_| invalid_policy())?;
        policy.validate()?;
        let binding = policy
            .bindings
            .into_iter()
            .find(|b| b.account == actor.account && b.key == actor.key)
            .ok_or_else(denied)?;
        let names: HashSet<_> = binding.roles.into_iter().collect();
        let grants = policy
            .roles
            .into_iter()
            .filter(|role| names.contains(&role.name))
            .flat_map(|role| role.grants)
            .collect();
        Ok(Self {
            grants,
            schema_prefixes: policy.schema_prefixes,
        })
    }

    pub(super) fn check(&self, action: Action, subject: &str, predicate: &str) -> Result<()> {
        let schema = predicate == "urn:aingle:studio:shacl"
            || subject == "urn:aingle:studio:shacl"
            || matches!(
                predicate.strip_prefix("http://www.w3.org/2000/01/rdf-schema#"),
                Some("domain" | "range" | "subClassOf" | "subPropertyOf")
            )
            || self
                .schema_prefixes
                .iter()
                .any(|prefix| subject.starts_with(prefix) || predicate.starts_with(prefix));
        if self.grants.iter().any(|grant| {
            (!schema || grant.schema)
                && grant.actions.contains(&action)
                && (grant.subject_prefix == "*" || subject.starts_with(&grant.subject_prefix))
                && (grant.predicate == "*" || predicate == grant.predicate)
        }) {
            Ok(())
        } else {
            Err(denied())
        }
    }
}
