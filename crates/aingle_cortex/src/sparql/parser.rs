// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! SPARQL query parser

use crate::error::{Error, Result};
use spargebra::{Query, SparqlParser};

/// Parsed SPARQL query
#[derive(Debug)]
pub struct ParsedQuery {
    /// The original query string
    pub original: String,
    /// Parsed query
    pub query: Query,
    /// Query type
    pub query_type: QueryType,
}

/// Query type enumeration
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueryType {
    Select,
    Construct,
    Ask,
    Describe,
}

/// Parse a SPARQL query string
pub fn parse_sparql(query: &str) -> Result<ParsedQuery> {
    let parsed = SparqlParser::new()
        .parse_query(query)
        .map_err(|e| Error::SparqlParseError(format!("Failed to parse SPARQL: {}", e)))?;

    let query_type = match &parsed {
        Query::Select { .. } => QueryType::Select,
        Query::Construct { .. } => QueryType::Construct,
        Query::Ask { .. } => QueryType::Ask,
        Query::Describe { .. } => QueryType::Describe,
    };

    Ok(ParsedQuery {
        original: query.to_string(),
        query: parsed,
        query_type,
    })
}

/// Extract variable names from a SELECT query
pub fn extract_variables(query: &ParsedQuery) -> Vec<String> {
    let mut variables = Vec::new();
    if let Query::Select { pattern, .. } = &query.query {
        pattern.on_in_scope_variable(|v| variables.push(v.as_str().to_owned()));
    }
    variables
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_variables_respects_projection_and_aliases() {
        let query = parse_sparql(
            "SELECT ?author (COUNT(*) AS ?n) WHERE { ?work <urn:by> ?author } GROUP BY ?author LIMIT 2",
        ).unwrap();
        assert_eq!(extract_variables(&query), ["author", "n"]);
    }

    #[test]
    fn test_parse_select() {
        let query = "SELECT ?s ?p ?o WHERE { ?s ?p ?o }";
        let parsed = parse_sparql(query).unwrap();
        assert_eq!(parsed.query_type, QueryType::Select);
    }

    #[test]
    fn test_parse_ask() {
        let query = "ASK WHERE { ?s ?p ?o }";
        let parsed = parse_sparql(query).unwrap();
        assert_eq!(parsed.query_type, QueryType::Ask);
    }

    #[test]
    fn test_parse_invalid() {
        let query = "INVALID QUERY";
        let result = parse_sparql(query);
        assert!(result.is_err());
    }
}
