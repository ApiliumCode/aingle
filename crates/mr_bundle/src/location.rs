// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

use crate::{
    error::{BundleError, MrBundleResult},
    ResourceBytes,
};
use aingle_util::ffs;
use std::path::{Path, PathBuf};

/// Where to find a Resource.
///
/// This representation, with named fields, is chosen so that in the yaml config
/// either "path", "url", or "bundled" can be specified due to this field
/// being flattened.
#[derive(Clone, Debug, Hash, PartialEq, Eq)]
#[cfg_attr(feature = "arbitrary", derive(arbitrary::Arbitrary))]
#[allow(missing_docs)]
pub enum Location {
    /// Expect file to be part of this bundle
    Bundled(PathBuf),

    /// Get file from local filesystem (not bundled)
    Path(PathBuf),

    /// Get file from URL
    Url(String),
}

// Resource locations are one-entry maps in both manifest YAML and the
// named MessagePack representation. Do not emit YAML-specific enum tags.
impl serde::Serialize for Location {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(Some(1))?;
        match self {
            Self::Bundled(path) => map.serialize_entry("bundled", path)?,
            Self::Path(path) => map.serialize_entry("path", path)?,
            Self::Url(url) => map.serialize_entry("url", url)?,
        }
        map.end()
    }
}

impl<'de> serde::Deserialize<'de> for Location {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(serde::Deserialize)]
        #[serde(untagged, deny_unknown_fields)]
        enum Fields {
            Bundled { bundled: PathBuf },
            Path { path: PathBuf },
            Url { url: String },
        }

        Ok(match Fields::deserialize(deserializer)? {
            Fields::Bundled { bundled } => Self::Bundled(bundled),
            Fields::Path { path } => Self::Path(path),
            Fields::Url { url } => Self::Url(url),
        })
    }
}

impl Location {
    /// Make a relative Path absolute if possible, given the `root_dir`
    pub fn normalize(&self, root_dir: Option<&PathBuf>) -> MrBundleResult<Location> {
        if let Location::Path(path) = self {
            if path.is_relative() {
                if let Some(dir) = root_dir {
                    Ok(Location::Path(ffs::sync::canonicalize(dir.join(path))?))
                } else {
                    Err(BundleError::RelativeLocalPath(path.to_owned()).into())
                }
            } else {
                Ok(self.clone())
            }
        } else {
            Ok(self.clone())
        }
    }
}

pub(crate) async fn resolve_local(path: &Path) -> MrBundleResult<ResourceBytes> {
    Ok(ffs::read(path).await?)
}

pub(crate) async fn resolve_remote(url: &str) -> MrBundleResult<ResourceBytes> {
    Ok(reqwest::get(url)
        .await?
        .bytes()
        .await?
        .into_iter()
        .collect())
}

#[cfg(test)]
mod tests {

    use super::*;
    use serde::{Deserialize, Serialize};

    #[derive(Serialize, Deserialize)]
    struct TunaSalad {
        celery: Vec<Location>,

        #[serde(flatten)]
        mayo: Location,
    }

    /// Test that Location serializes in a convenient way suitable for
    /// human-readable manifests, e.g. YAML
    ///
    /// The YAML produced by this test looks like:
    /// ---
    /// celery:
    ///   - bundled: b
    ///   - path: p
    /// url: "http://r.co"
    #[test]
    fn location_flattening() {
        use serde_yml::Value;

        let tuna = TunaSalad {
            celery: vec![Location::Bundled("b".into()), Location::Path("p".into())],
            mayo: Location::Url("http://r.co".into()),
        };
        let val = serde_yml::to_value(&tuna).unwrap();
        let yaml = serde_yml::to_string(&tuna).unwrap();
        let parsed: TunaSalad = serde_yml::from_str(&yaml).unwrap();
        assert_eq!(parsed.celery, tuna.celery);
        assert_eq!(parsed.mayo, tuna.mayo);
        let packed = rmp_serde::to_vec_named(&tuna).unwrap();
        let decoded: TunaSalad = rmp_serde::from_slice(&packed).unwrap();
        assert_eq!(decoded.celery, tuna.celery);
        assert_eq!(decoded.mayo, tuna.mayo);
        assert!(serde_yml::from_str::<Location>("path: p\nurl: http://r.co").is_err());

        assert_eq!(val["celery"][0]["bundled"], Value::from("b"));
        assert_eq!(val["celery"][1]["path"], Value::from("p"));
        assert_eq!(val["url"], Value::from("http://r.co"));
    }
}
