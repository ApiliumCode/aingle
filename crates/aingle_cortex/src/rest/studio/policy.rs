// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: MPL-2.0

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
    #[serde(default)]
    effect: Effect,
    #[serde(default)]
    object: ObjectFilter,
    actions: Vec<Action>,
    subject_prefix: String,
    predicate: String,
    #[serde(default)]
    schema: bool,
}

// Missing fields have a distinct internal value. A version 2 policy must
// never acquire an implicit allow or an unbounded destination by omission.
#[derive(Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Effect {
    #[default]
    #[serde(skip)]
    Legacy,
    Allow,
    Deny,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ObjectFilter {
    #[default]
    #[serde(skip)]
    Legacy,
    Any,
    Literal,
    NodePrefix(String),
}

impl Grant {
    fn valid_for(&self, version: u8) -> bool {
        if version == 1 {
            return self.effect == Effect::Legacy && matches!(self.object, ObjectFilter::Legacy);
        }
        self.effect != Effect::Legacy
            && !(self.effect == Effect::Deny && self.schema)
            && match &self.object {
                ObjectFilter::Legacy => false,
                ObjectFilter::Any | ObjectFilter::Literal => true,
                ObjectFilter::NodePrefix(prefix) => valid_filter(prefix) && prefix != "*",
            }
    }

    fn matches(
        &self,
        action: &Action,
        subject: &str,
        predicate: &str,
        named: Option<&str>,
    ) -> bool {
        self.actions.contains(action)
            && (self.subject_prefix == "*" || subject.starts_with(&self.subject_prefix))
            && (self.predicate == "*" || predicate == self.predicate)
            && match &self.object {
                ObjectFilter::Legacy | ObjectFilter::Any => true,
                ObjectFilter::Literal => named.is_none(),
                ObjectFilter::NodePrefix(prefix) => named.is_some_and(|id| id.starts_with(prefix)),
            }
    }
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(super) enum Action {
    Insert,
    Remove,
}

pub(super) struct Permissions {
    pub(super) fingerprint: blake3::Hash,
    denies: Vec<Grant>,
    allows: Vec<Grant>,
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
        if !matches!(self.version, 1 | 2)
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
                    !grant.valid_for(self.version)
                        || !valid_filter(&grant.subject_prefix)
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
        let (denies, allows) = policy
            .roles
            .into_iter()
            .filter(|role| names.contains(&role.name))
            .flat_map(|role| role.grants)
            .partition(|grant| grant.effect == Effect::Deny);
        Ok(Self {
            fingerprint: blake3::hash(&bytes),
            denies,
            allows,
            schema_prefixes: policy.schema_prefixes,
        })
    }

    pub(super) fn check(
        &self,
        action: Action,
        subject: &str,
        predicate: &str,
        named_object: Option<&str>,
    ) -> Result<()> {
        let schema = predicate == "urn:aingle:studio:shacl"
            || subject == "urn:aingle:studio:shacl"
            || aingle_logic::engine::entailment::is_schema(predicate, named_object)
            || self
                .schema_prefixes
                .iter()
                .any(|prefix| subject.starts_with(prefix) || predicate.starts_with(prefix));
        // Denials also cover schema operations. No role ordering can bypass them.
        let matches = |grant: &Grant| grant.matches(&action, subject, predicate, named_object);
        if !self.denies.iter().any(matches)
            && self
                .allows
                .iter()
                .any(|grant| (!schema || grant.schema) && matches(grant))
        {
            Ok(())
        } else {
            Err(denied())
        }
    }
}
