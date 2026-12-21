// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! Shared helpers for cluster-mode REST handlers.

use crate::error::Error;
use crate::state::AppState;
use axum::http::HeaderMap;

/// Convert a Raft `client_write` error into an appropriate HTTP error.
///
/// If the error is `ForwardToLeader` with a known leader address, returns
/// `Error::Redirect` so the client gets a 307 with the leader's URL.
pub fn handle_raft_write_error(
    e: openraft::errors::RaftError<
        aingle_raft::CortexTypeConfig,
        openraft::errors::ClientWriteError<aingle_raft::CortexTypeConfig>,
    >,
    state: &AppState,
) -> Error {
    use openraft::errors::{ClientWriteError, RaftError};

    match e {
        RaftError::APIError(api_err) => match api_err {
            ClientWriteError::ForwardToLeader(fwd) => {
                if let Some(leader_node) = fwd.leader_node {
                    leader_redirect(state, &leader_node.rest_addr, "")
                } else {
                    Error::Internal("Not leader; leader unknown".to_string())
                }
            }
            ClientWriteError::ChangeMembershipError(e) => {
                Error::Internal(format!("Membership change error: {e}"))
            }
            // A discarded entry may still commit. Redirecting could replay a mutation.
            ClientWriteError::LogEntryDiscarded(_) => {
                Error::Conflict("Leader changed. Verify the write outcome before retrying.".into())
            }
            ClientWriteError::PreconditionFailed(_) => {
                Error::Conflict("Raft write precondition failed".into())
            }
        },
        RaftError::Fatal(f) => Error::Internal(format!("Raft fatal error: {f}")),
    }
}

/// Validate addresses before putting a leader location on the wire.
pub fn leader_redirect(state: &AppState, addr: &str, path: &str) -> Error {
    let tls = state.tls_server_config.is_some();
    let Ok(addr) = crate::cluster_init::peer_addr(addr, tls) else {
        return Error::Internal("Invalid Raft leader address".into());
    };
    let scheme = if tls { "https" } else { "http" };
    Error::Redirect(format!("{scheme}://{addr}{path}"))
}

/// Authenticate before reading a join body or a potentially large snapshot.
pub struct ClusterAuth;

impl axum::extract::FromRequestParts<AppState> for ClusterAuth {
    type Rejection = Error;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        state: &AppState,
    ) -> Result<Self, Error> {
        use crate::server::ClusterPeer;
        use axum::extract::ConnectInfo;
        if state.tls_server_config.is_some()
            && !parts
                .extensions
                .get::<ConnectInfo<ClusterPeer>>()
                .is_some_and(|peer| peer.0.verified)
        {
            return Err(Error::AuthError(
                "A trusted cluster client certificate is required".into(),
            ));
        }
        validate_cluster_auth(&parts.headers, state)?;
        Ok(Self)
    }
}

/// Validate the `X-Cluster-Secret` header against the configured cluster secret.
///
/// Returns `Ok(())` if the secret matches or if no secret is configured.
/// Returns `Err(Error::AuthError)` if the secret is missing or incorrect.
pub fn validate_cluster_auth(headers: &HeaderMap, state: &AppState) -> Result<(), Error> {
    let expected = match &state.cluster_secret {
        Some(s) if !s.is_empty() => s,
        _ => return Ok(()), // No secret configured — allow all
    };

    let provided = headers
        .get("x-cluster-secret")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");

    let expected_bytes = expected.as_bytes();
    let provided_bytes = provided.as_bytes();
    // Constant-time comparison to prevent timing side-channel attacks.
    // Length check is not constant-time but doesn't leak the secret value.
    if expected_bytes.len() != provided_bytes.len()
        || subtle::ConstantTimeEq::ct_eq(expected_bytes, provided_bytes).unwrap_u8() != 1
    {
        return Err(Error::AuthError("Invalid or missing cluster secret".into()));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use openraft::errors::{ClientWriteError, ForwardToLeader, PreconditionFailed, RaftError};

    #[test]
    fn a_discarded_write_is_never_redirected_for_automatic_replay() {
        let state = AppState::new().unwrap();
        let leader = ForwardToLeader::new(
            2,
            aingle_raft::CortexNode {
                rest_addr: "127.0.0.1:19090".into(),
                ..Default::default()
            },
        );
        let discarded = ClientWriteError::LogEntryDiscarded(leader);
        assert!(matches!(
            handle_raft_write_error(RaftError::APIError(discarded), &state),
            Error::Conflict(_)
        ));
        let mismatch =
            ClientWriteError::PreconditionFailed(PreconditionFailed::LastLogIdMismatch {
                expected: None,
                actual: Some(openraft::LogId::new(
                    openraft::impls::leader_id_adv::LeaderId {
                        term: 1,
                        node_id: 2,
                    },
                    1,
                )),
            });
        assert!(matches!(
            handle_raft_write_error(RaftError::APIError(mismatch), &state),
            Error::Conflict(_)
        ));
    }
}
