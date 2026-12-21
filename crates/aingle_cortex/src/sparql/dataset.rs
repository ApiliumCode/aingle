// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! A read-only view of the native triple indexes for SPARQL evaluation.

use aingle_graph::{
    rdf::{RdfTerm, RdfTriple},
    GraphDB, NodeId, Predicate, Triple, TriplePattern, Value,
};
use oxrdf::{vocab::rdf, BlankNode, Literal, NamedNode, Term};
use spareval::{InternalQuad, QueryableDataset};

pub(super) struct GraphDataset<'a> {
    pub predicate_limit: Option<usize>,
    pub graph: &'a GraphDB,
    pub visible: &'a (dyn Fn(&Triple) -> bool + Sync),
}

impl GraphDataset<'_> {
    fn candidates(
        &self,
        subject: Option<&Term>,
        predicate: Option<&Term>,
        object: Option<&Term>,
        graph_name: Option<Option<&Term>>,
    ) -> aingle_graph::Result<Vec<Triple>> {
        // Only Some(None) denotes the default graph. None requests named graphs.
        if graph_name != Some(None) || matches!(subject, Some(Term::Literal(_))) {
            return Ok(Vec::new());
        }
        let predicate = match predicate {
            Some(Term::NamedNode(iri)) => Some(iri.as_str()),
            Some(_) => return Ok(Vec::new()),
            None => None,
        };
        if let (Some(limit), Some(iri), None, None) =
            (self.predicate_limit, predicate, subject, object)
        {
            let mut rows = self.graph.predicate_prefix(&Predicate::named(iri), limit)?;
            if let Some((_, local)) = iri.rsplit_once('/') {
                if rows.len() < limit && !local.is_empty() && !local.contains(':') {
                    rows.extend(
                        self.graph
                            .predicate_prefix(&Predicate::named(local), limit - rows.len())?,
                    );
                }
            }
            return Ok(rows);
        }
        let mut pattern = TriplePattern {
            subject: subject.and_then(indexed_node),
            predicate: predicate.map(Predicate::named),
            object: object.and_then(indexed_node).map(Value::Node),
        };

        // Older graphs store bare predicates such as "name". Preserve the
        // existing /name lookup without conflating two fully qualified IRIs.
        if let Some((_, local)) = predicate.and_then(|iri| iri.rsplit_once('/')) {
            if !local.is_empty() && !local.contains(':') {
                let mut triples = self.graph.find(pattern.clone())?;
                pattern.predicate = Some(Predicate::named(local));
                triples.extend(self.graph.find(pattern)?);
                return Ok(triples);
            }
        }
        self.graph.find(pattern)
    }
}

// Hash nodes and nulls also have IRI representations. A native named-node
// lookup would lose them. Likewise several native values can encode the same
// RDF literal, so those constraints are checked after RDF conversion.
fn indexed_node(term: &Term) -> Option<NodeId> {
    match term {
        Term::NamedNode(iri)
            if !iri.as_str().starts_with("urn:hash:") && iri.as_ref() != rdf::NIL =>
        {
            Some(NodeId::named(iri.as_str()))
        }
        Term::BlankNode(id) => id
            .as_str()
            .strip_prefix('b')?
            .parse()
            .ok()
            .map(NodeId::Blank),
        _ => None,
    }
}

fn rdf_term(term: RdfTerm) -> Term {
    match term {
        // Native identifiers include vault-relative paths and short names.
        RdfTerm::Iri(iri) => NamedNode::new_unchecked(iri).into(),
        RdfTerm::BlankNode(id) => BlankNode::new_unchecked(format!("b{id}")).into(),
        RdfTerm::Literal {
            value,
            datatype,
            language,
        } => match (language, datatype) {
            (Some(lang), _) => {
                Literal::new_language_tagged_literal_unchecked(value, lang.to_ascii_lowercase())
                    .into()
            }
            (_, Some(iri)) => {
                Literal::new_typed_literal(value, NamedNode::new_unchecked(iri)).into()
            }
            _ => Literal::new_simple_literal(value).into(),
        },
    }
}

impl<'a> QueryableDataset<'a> for GraphDataset<'a> {
    type InternalTerm = Term;
    type Error = aingle_graph::Error;

    fn internal_quads_for_pattern(
        &self,
        subject: Option<&Term>,
        predicate: Option<&Term>,
        object: Option<&Term>,
        graph_name: Option<Option<&Term>>,
    ) -> impl Iterator<Item = Result<InternalQuad<Term>, Self::Error>> + use<'a> {
        let (rows, error) = match self.candidates(subject, predicate, object, graph_name) {
            Ok(rows) => (rows, None),
            Err(error) => (Vec::new(), Some(error)),
        };
        let subject = subject.cloned();
        let predicate = predicate.cloned();
        let object = object.cloned();
        let visible = self.visible;
        error
            .into_iter()
            .map(Err)
            .chain(rows.into_iter().filter(visible).filter_map(move |row| {
                let triple = RdfTriple::from_triple(&row);
                let s = rdf_term(triple.subject);
                let o = rdf_term(triple.object);
                if subject.as_ref().is_some_and(|t| t != &s)
                    || object.as_ref().is_some_and(|t| t != &o)
                {
                    return None;
                }
                Some(Ok(InternalQuad {
                    subject: s,
                    // A bare predicate matched via /name must satisfy the same
                    // constant that the evaluator used for the index lookup.
                    predicate: predicate
                        .clone()
                        .unwrap_or_else(|| rdf_term(triple.predicate)),
                    object: o,
                    graph_name: None,
                }))
            }))
    }

    fn internalize_term(&self, term: Term) -> Result<Term, Self::Error> {
        Ok(term)
    }

    fn externalize_term(&self, term: Term) -> Result<Term, Self::Error> {
        Ok(term)
    }
}
