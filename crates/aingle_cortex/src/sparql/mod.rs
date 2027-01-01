// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: MPL-2.0

//! SPARQL query engine for Córtex
//!
//! Queries read the current default graph. The signed action history stays
//! in the DAG and is never rewritten or copied into a second store.

mod dataset;
mod executor;
pub mod native;
mod parser;

pub use executor::*;
pub use parser::*;

use axum::{extract::State, routing::post, Json, Router};
use serde::{Deserialize, Serialize};

use crate::error::Result;
use crate::state::AppState;

/// Create SPARQL router
pub fn router() -> Router<AppState> {
    let router = Router::new()
        .route("/sparql", post(execute_sparql))
        .route("/api/v1/sparql", post(execute_sparql));
    #[cfg(feature = "dag")]
    let router = router
        .route(
            "/api/v1/indexes/{digest}/explore",
            post(native::explore)
                .layer(axum::extract::DefaultBodyLimit::max(native::EXPLORE_LIMIT)),
        )
        .route(
            "/api/v1/indexes/{digest}/projection",
            post(native::project).layer(axum::extract::DefaultBodyLimit::max(
                native::PROJECTION_LIMIT,
            )),
        )
        .route("/api/v1/indexes/{digest}/sparql", post(native::select))
        .route(
            "/api/v1/indexes/{digest}/shard-lookup",
            post(native::shard_lookup).layer(axum::extract::DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/v1/indexes/{digest}/shard-counts",
            post(native::shard_counts).layer(axum::extract::DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/v1/indexes/{digest}/provenance",
            axum::routing::get(native::provenance),
        );
    router
}

/// SPARQL query request
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "mcp", derive(schemars::JsonSchema))]
pub struct SparqlRequest {
    /// SPARQL query string
    pub query: String,
    /// Reserved. Omit to use the native default graph.
    pub default_graph: Option<String>,
    /// Reserved. Named graphs are unavailable, so omit or leave empty.
    pub named_graphs: Option<Vec<String>>,
}

/// SPARQL query response
#[derive(Debug, Serialize)]
pub struct SparqlResponse {
    /// Result type: "bindings", "boolean", "graph"
    pub result_type: String,
    /// Variable names (for SELECT queries)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub variables: Option<Vec<String>>,
    /// SELECT bindings or CONSTRUCT/DESCRIBE triples.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bindings: Option<Vec<serde_json::Value>>,
    /// Boolean result (for ASK queries)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub boolean: Option<bool>,
    /// Number of distinct triples returned by CONSTRUCT or DESCRIBE.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub triple_count: Option<usize>,
    /// Execution time in milliseconds
    pub execution_time_ms: u64,
}

/// Execute SPARQL query
///
/// POST /sparql
pub async fn execute_sparql(
    State(state): State<AppState>,
    Json(req): Json<SparqlRequest>,
) -> Result<Json<SparqlResponse>> {
    let resp = crate::service::sparql::execute(&state, req).await?;
    Ok(Json(resp))
}

/// SPARQL result
#[derive(Debug)]
pub struct SparqlResult {
    pub result_type: String,
    pub variables: Option<Vec<String>>,
    pub bindings: Option<Vec<serde_json::Value>>,
    pub boolean: Option<bool>,
    pub triple_count: Option<usize>,
}
