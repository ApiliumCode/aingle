// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: MPL-2.0

use super::IndexProof;
use reqwest::{header::HeaderValue, Client, Response, Url};
use std::{net::IpAddr, time::Duration};

pub(super) async fn bounded_json<T: serde::de::DeserializeOwned>(
    mut response: Response,
    limit: usize,
) -> Result<T, String> {
    if response.status() != reqwest::StatusCode::OK
        || response.content_length().is_some_and(|n| n > limit as u64)
    {
        return Err("unavailable or oversized native response".into());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "incomplete native response")?
    {
        if chunk.len() > limit - bytes.len() {
            return Err("oversized native response".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(|_| "malformed native response".into())
}

/// Reusable HTTP connection pool pinned to a verified index registration.
/// Consume each TSV response fully to reuse its connection on the next SELECT.
#[derive(Clone)]
pub struct IndexClient {
    client: Client,
    url: String,
    token: HeaderValue,
    proof: IndexProof,
}

impl IndexClient {
    /// Authenticate and verify the receipt before sending any queries.
    pub async fn connect(
        origin: &str,
        digest: blake3::Hash,
        token: &str,
        trusted_key: &str,
    ) -> Result<Self, String> {
        let origin = Url::parse(origin).map_err(|e| e.to_string())?;
        let local = origin.host_str().is_some_and(|host| {
            host.trim_matches(['[', ']'])
                .parse::<IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
        });
        if !(origin.scheme() == "https" || (origin.scheme() == "http" && local))
            || !origin.username().is_empty()
            || origin.password().is_some()
            || origin.path() != "/"
            || origin.query().is_some()
            || origin.fragment().is_some()
        {
            return Err("expected an HTTPS origin or a loopback HTTP address".into());
        }
        let mut token = HeaderValue::from_str(token).map_err(|_| "invalid index token")?;
        token.set_sensitive(true);
        let client = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .timeout(Duration::from_secs(180))
            .build()
            .map_err(|e| e.to_string())?;
        let url = format!("{origin}api/v1/indexes/{digest}");
        let response = client
            .get(format!("{url}/provenance"))
            .header("x-aingle-index-token", token.clone())
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if response.status() != reqwest::StatusCode::OK {
            return Err(format!("index provenance returned {}", response.status()));
        }
        let proof: IndexProof = bounded_json(response, 64 * 1024).await?;
        proof.verify(digest, trusted_key)?;
        Ok(Self {
            client,
            url,
            token,
            proof,
        })
    }

    /// The receipt verified at connection time.
    pub fn proof(&self) -> &IndexProof {
        &self.proof
    }

    pub(super) fn shard_counts(&self) -> reqwest::RequestBuilder {
        self.client
            .post(format!("{}/shard-counts", self.url))
            .header("x-aingle-index-token", self.token.clone())
    }

    pub(super) fn shard_lookup(&self) -> reqwest::RequestBuilder {
        self.client
            .post(format!("{}/shard-lookup", self.url))
            .header("x-aingle-index-token", self.token.clone())
    }

    /// Stream a TSV response only if its registration matches the pinned receipt.
    pub async fn select(&self, query: &str) -> Result<Response, String> {
        let response = self
            .client
            .post(format!("{}/sparql", self.url))
            .header("x-aingle-index-token", self.token.clone())
            .header("Content-Type", "application/sparql-query")
            .header("Accept", "text/tab-separated-values")
            .body(query.to_owned())
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if response.status() != reqwest::StatusCode::OK {
            return Err(format!("index SELECT returned {}", response.status()));
        }
        let header = |name: &str| response.headers().get(name).and_then(|v| v.to_str().ok());
        if header("x-aingle-dag-action") != Some(self.proof.action_hash.as_str())
            || header("x-aingle-index-digest") != Some(self.proof.digest.as_str())
        {
            return Err("index registration changed".into());
        }
        Ok(response)
    }
}
