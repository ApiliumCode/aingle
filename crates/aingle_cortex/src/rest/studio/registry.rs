// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! Validate the operator's current registry under the same writer lock as
//! the signed revision. Roles can restrict, never extend, the predicate policy.
use super::{events, Change, Error, Result};
use serde::de::{self, MapAccess, Visitor};
use serde::{Deserialize, Deserializer};
use std::collections::{BTreeMap, HashSet};
use std::marker::PhantomData;

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Registry {
    Project {
        version: u8,
        #[serde(deserialize_with = "unique")]
        accounts: BTreeMap<String, Binding>,
    },
    Legacy(#[serde(deserialize_with = "unique")] BTreeMap<String, String>),
}

#[derive(Deserialize)]
#[serde(try_from = "Fields")]
struct Binding {
    key: String,
    role: String,
}

#[derive(Deserialize)]
#[serde(transparent)]
struct Fields(#[serde(deserialize_with = "unique")] BTreeMap<String, String>);

impl TryFrom<Fields> for Binding {
    type Error = &'static str;
    fn try_from(Fields(mut values): Fields) -> std::result::Result<Self, Self::Error> {
        let key = values.remove("key").ok_or("missing key")?;
        let role = values.remove("role").ok_or("missing role")?;
        if !values.is_empty()
            || !matches!(
                role.as_str(),
                "reader" | "editor" | "approver" | "maintainer" | "connect"
            )
        {
            return Err("invalid account");
        }
        Ok(Self { key, role })
    }
}

// The default map deserializer would silently use the last of two account names.
fn unique<'de, D: Deserializer<'de>, V: Deserialize<'de>>(
    d: D,
) -> std::result::Result<BTreeMap<String, V>, D::Error> {
    struct Entries<V>(PhantomData<V>);
    impl<'de, V: Deserialize<'de>> Visitor<'de> for Entries<V> {
        type Value = BTreeMap<String, V>;
        fn expecting(&self, out: &mut std::fmt::Formatter) -> std::fmt::Result {
            out.write_str("a registry object")
        }
        fn visit_map<A: MapAccess<'de>>(
            self,
            mut map: A,
        ) -> std::result::Result<Self::Value, A::Error> {
            let mut entries = BTreeMap::new();
            while let Some((name, value)) = map.next_entry()? {
                if entries.insert(name, value).is_some() {
                    return Err(de::Error::custom("duplicate account or attribute"));
                }
            }
            Ok(entries)
        }
    }
    d.deserialize_map(Entries(PhantomData))
}

fn denied() -> Error {
    Error::Forbidden("Unregistered, revoked or unauthorized signing key".into())
}

pub(super) fn authorize(bytes: &[u8], change: &Change) -> Result<BTreeMap<String, String>> {
    let actor = &change.actor;
    let registry: Registry = serde_json::from_slice(bytes).map_err(|_| denied())?;
    let keys = match registry {
        // Old projects retain their permissions until the operator migrates
        // the registry. Connect event rules and predicate policies still apply.
        Registry::Legacy(keys) => keys,
        Registry::Project {
            version: 2,
            accounts,
        } => {
            let mut seen = HashSet::new();
            for (name, entry) in &accounts {
                if !(1..=80).contains(&name.len())
                    || !name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._@-".contains(&b))
                    || entry.key.len() != 64
                    || !entry
                        .key
                        .bytes()
                        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
                    || !seen.insert(&entry.key)
                {
                    return Err(denied());
                }
            }
            let role = accounts
                .get(&actor.account)
                .ok_or_else(denied)?
                .role
                .as_str();
            let service =
                std::env::var("AINGLE_CONNECT_ACCOUNT").as_deref() == Ok(actor.account.as_str());
            let approval = change
                .insert
                .iter()
                .any(|row| row.subject.starts_with(events::APPROVAL));
            let allowed = match role {
                "connect" => {
                    service
                        && change.remove.is_empty()
                        && !change.insert.is_empty()
                        && change
                            .insert
                            .iter()
                            .all(|r| r.subject.starts_with(events::EVENT))
                }
                "approver" => {
                    !service && approval && change.insert.len() == 1 && change.remove.is_empty()
                }
                "editor" => !service && !approval,
                "maintainer" => !service,
                _ => false,
            };
            if !allowed {
                return Err(denied());
            }
            accounts
                .into_iter()
                .map(|(name, entry)| (name, entry.key))
                .collect()
        }
        Registry::Project { .. } => return Err(denied()),
    };
    if keys.get(&actor.account) != Some(&actor.key) {
        return Err(denied());
    }
    Ok(keys)
}
