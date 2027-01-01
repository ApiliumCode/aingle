// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: MPL-2.0

//! A finite RDF fragment for revision-local inference. Inputs are borrowed,
//! never copied into the graph or the engine's cross-query inference cache.
//! Rules introduce no new individuals. A premise always precedes its result.
use super::RuleEngine;
use crate::{Error, Result};
use std::collections::{HashMap, HashSet};

pub const RDF_TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
pub const SUBCLASS: &str = "http://www.w3.org/2000/01/rdf-schema#subClassOf";
pub const SUBPROPERTY: &str = "http://www.w3.org/2000/01/rdf-schema#subPropertyOf";
pub const DOMAIN: &str = "http://www.w3.org/2000/01/rdf-schema#domain";
pub const RANGE: &str = "http://www.w3.org/2000/01/rdf-schema#range";
pub const EQUIVALENT_CLASS: &str = "http://www.w3.org/2002/07/owl#equivalentClass";
pub const EQUIVALENT_PROPERTY: &str = "http://www.w3.org/2002/07/owl#equivalentProperty";
pub const INVERSE: &str = "http://www.w3.org/2002/07/owl#inverseOf";
pub const TRANSITIVE: &str = "http://www.w3.org/2002/07/owl#TransitiveProperty";
pub const SYMMETRIC: &str = "http://www.w3.org/2002/07/owl#SymmetricProperty";

pub const MAX_INPUT: usize = 4096;
pub const MAX_DEPTH: usize = 8;
const MAX_STEPS: usize = 8192;
const MAX_WORK: usize = 131_072;

/// Explicit declarations that change the meaning of other triples.
pub fn is_schema(predicate: &str, named_object: Option<&str>) -> bool {
    matches!(
        predicate,
        SUBCLASS | SUBPROPERTY | DOMAIN | RANGE | EQUIVALENT_CLASS | EQUIVALENT_PROPERTY | INVERSE
    ) || (predicate == RDF_TYPE && matches!(named_object, Some(TRANSITIVE | SYMMETRIC)))
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Term<'a> {
    Iri(&'a str),
    Literal(&'a str),
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct Statement<'a> {
    pub subject: &'a str,
    pub predicate: &'a str,
    pub object: Term<'a>,
}

impl<'a> Statement<'a> {
    fn edge(subject: &'a str, predicate: &'a str, object: &'a str) -> Self {
        Self {
            subject,
            predicate,
            object: Term::Iri(object),
        }
    }
}

#[derive(Debug)]
pub struct Step<'a> {
    pub statement: Statement<'a>,
    pub depth: usize,
    /// Input position for a signed assertion, or None for an inference.
    pub source: Option<usize>,
    pub rule: &'static str,
    /// Indices in Closure::steps, in deterministic rule-argument order.
    pub premises: Vec<usize>,
}

#[derive(Debug)]
pub struct Closure<'a> {
    pub steps: Vec<Step<'a>>,
    pub truncated: bool,
}

struct Run<'a> {
    steps: Vec<Step<'a>>,
    seen: HashSet<Statement<'a>>,
    depth: usize,
    remaining: usize,
}

impl<'a> Run<'a> {
    fn tick(&mut self) -> Option<()> {
        self.remaining = self.remaining.checked_sub(1)?;
        Some(())
    }

    fn emit(
        &mut self,
        statement: Statement<'a>,
        rule: &'static str,
        premises: &[usize],
    ) -> Option<()> {
        if self.seen.insert(statement) {
            let depth = 1 + premises.iter().map(|&i| self.steps[i].depth).max()?;
            if depth > self.depth || self.steps.len() >= MAX_STEPS {
                return None;
            }
            self.steps.push(Step {
                statement,
                rule,
                depth,
                source: None,
                premises: premises.to_vec(),
            });
        }
        Some(())
    }

    /// Each pass reads the previous frontier only. The first explanation is
    /// therefore a minimum-depth proof and cycles cannot re-enqueue a fact.
    fn close(&mut self) -> Option<()> {
        use Statement as S;
        use Term::Iri;
        let mut postings = HashMap::<(&str, &str), Vec<usize>>::new();
        let mut previous = 0;
        while previous < self.steps.len() {
            let end = self.steps.len();
            for i in previous..end {
                let t = self.steps[i].statement;
                postings
                    .entry((t.subject, t.predicate))
                    .or_default()
                    .push(i);
            }
            let lookup = |s, p| postings.get(&(s, p)).map(Vec::as_slice).unwrap_or_default();
            for i in 0..end {
                self.tick()?;
                let row = self.steps[i].statement;
                let (s, p) = (row.subject, row.predicate);
                if let Iri(o) = row.object {
                    if i >= previous {
                        match p {
                            EQUIVALENT_CLASS | EQUIVALENT_PROPERTY => {
                                let (edge, rule) = if p == EQUIVALENT_CLASS {
                                    (SUBCLASS, "owl:equivalentClass")
                                } else {
                                    (SUBPROPERTY, "owl:equivalentProperty")
                                };
                                self.emit(S::edge(s, edge, o), rule, &[i])?;
                                self.emit(S::edge(o, edge, s), rule, &[i])?;
                            }
                            INVERSE => self.emit(S::edge(o, INVERSE, s), "owl:inverseOf", &[i])?,
                            _ => {}
                        }
                    }
                    if matches!(p, RDF_TYPE | SUBCLASS | SUBPROPERTY) {
                        let schema = if p == SUBPROPERTY {
                            SUBPROPERTY
                        } else {
                            SUBCLASS
                        };
                        for &j in lookup(o, schema) {
                            self.tick()?;
                            if i.max(j) < previous {
                                continue;
                            }
                            if let Iri(parent) = self.steps[j].statement.object {
                                // OWL 2 RL scm-eqc2 / scm-eqp2. The existing
                                // transitivity join already found both premises.
                                // Skip reflexive pairs and ordinary type facts.
                                if parent == s && s != o && p != RDF_TYPE {
                                    let (predicate, rule) = if p == SUBPROPERTY {
                                        (EQUIVALENT_PROPERTY, "owl:equivalentProperty")
                                    } else {
                                        (EQUIVALENT_CLASS, "owl:equivalentClass")
                                    };
                                    self.emit(S::edge(s, predicate, o), rule, &[i, j])?;
                                }
                                let rule = if p == SUBPROPERTY {
                                    "rdfs:subPropertyOf"
                                } else {
                                    "rdfs:subClassOf"
                                };
                                self.emit(S::edge(s, p, parent), rule, &[i, j])?;
                            }
                        }
                    }
                }
                for schema in [SUBPROPERTY, DOMAIN, RANGE, INVERSE, RDF_TYPE] {
                    for &j in lookup(p, schema) {
                        self.tick()?;
                        let Iri(target) = self.steps[j].statement.object else {
                            continue;
                        };
                        if schema == RDF_TYPE && target == TRANSITIVE {
                            let Iri(mid) = row.object else { continue };
                            for &k in lookup(mid, p) {
                                self.tick()?;
                                if i.max(j).max(k) < previous {
                                    continue;
                                }
                                if let Iri(to) = self.steps[k].statement.object {
                                    self.emit(
                                        S::edge(s, p, to),
                                        "owl:TransitiveProperty",
                                        &[i, j, k],
                                    )?;
                                }
                            }
                            continue;
                        }
                        if i.max(j) < previous {
                            continue;
                        }
                        match (schema, row.object) {
                            (SUBPROPERTY, _) => self.emit(
                                S {
                                    predicate: target,
                                    ..row
                                },
                                "rdfs:subPropertyOf",
                                &[i, j],
                            )?,
                            (DOMAIN, _) => {
                                self.emit(S::edge(s, RDF_TYPE, target), "rdfs:domain", &[i, j])?
                            }
                            (RANGE, Iri(o)) => {
                                self.emit(S::edge(o, RDF_TYPE, target), "rdfs:range", &[i, j])?
                            }
                            (INVERSE, Iri(o)) => {
                                self.emit(S::edge(o, target, s), "owl:inverseOf", &[i, j])?
                            }
                            (RDF_TYPE, Iri(o)) if target == SYMMETRIC => {
                                self.emit(S::edge(o, p, s), "owl:SymmetricProperty", &[i, j])?
                            }
                            _ => {}
                        }
                    }
                }
            }
            previous = end;
        }
        Some(())
    }
}

impl RuleEngine {
    /// Apply only the built-in RDFS and OWL fragment. No sameAs merging,
    /// existential witnesses, negation, custom code or durable writes.
    pub fn entail<'a>(&self, input: &[Statement<'a>]) -> Result<Closure<'a>> {
        if input.len() > MAX_INPUT || self.max_depth == 0 {
            return Err(Error::ValidationFailed("Invalid reasoning bounds".into()));
        }
        let mut run = Run {
            steps: Vec::new(),
            seen: HashSet::new(),
            depth: self.max_depth.min(MAX_DEPTH),
            remaining: MAX_WORK,
        };
        for (i, &statement) in input.iter().enumerate() {
            if run.seen.insert(statement) {
                run.steps.push(Step {
                    statement,
                    depth: 0,
                    rule: "asserted",
                    source: Some(i),
                    premises: vec![],
                });
            }
        }
        let truncated = run.close().is_none();
        Ok(Closure {
            steps: run.steps,
            truncated,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Statement as S;

    fn find<'a>(c: &'a Closure<'_>, t: Statement<'_>) -> &'a Step<'a> {
        c.steps.iter().find(|step| step.statement == t).unwrap()
    }

    #[test]
    fn chains_schema_rules_and_retains_literal_identity() {
        let facts = [
            S::edge("a", "worksAt", "b"),
            S::edge("worksAt", EQUIVALENT_PROPERTY, "employedBy"),
            S::edge("employedBy", SUBPROPERTY, "memberOf"),
            S::edge("memberOf", DOMAIN, "Staff"),
            S::edge("memberOf", RANGE, "Company"),
            S::edge("Employee", EQUIVALENT_CLASS, "Staff"),
            S::edge("Employee", SUBCLASS, "Person"),
            S {
                subject: "a",
                predicate: "name",
                object: Term::Literal("b"),
            },
            S::edge("name", SUBPROPERTY, "label"),
            S::edge("name", RANGE, "Text"),
            S::edge("name", INVERSE, "nameOf"),
        ];
        let c = RuleEngine::new().entail(&facts).unwrap();
        assert!(!c.truncated);
        assert!(find(&c, S::edge("a", RDF_TYPE, "Person")).depth > 1);
        assert_eq!(
            find(&c, S::edge("b", RDF_TYPE, "Company")).rule,
            "rdfs:range"
        );
        assert_eq!(
            find(
                &c,
                S {
                    predicate: "label",
                    ..facts[7]
                }
            )
            .rule,
            "rdfs:subPropertyOf"
        );
        assert!(!c
            .steps
            .iter()
            .any(|d| d.statement == S::edge("b", RDF_TYPE, "Text")
                || d.statement == S::edge("b", "nameOf", "a")));
        for (i, step) in c.steps.iter().enumerate() {
            assert!(step
                .premises
                .iter()
                .all(|&p| p < i && c.steps[p].depth < step.depth));
        }
    }

    #[test]
    fn chains_inverse_symmetric_and_transitive_edges_without_repeating_cycles() {
        let facts = [
            S::edge("a", "ancestor", "b"),
            S::edge("b", "ancestor", "c"),
            S::edge("ancestor", RDF_TYPE, TRANSITIVE),
            S::edge("descendant", INVERSE, "ancestor"),
            S::edge("a", "peer", "b"),
            S::edge("peer", RDF_TYPE, SYMMETRIC),
            S::edge("c", "ancestor", "a"),
            S::edge("a", "ancestor", "b"),
        ];
        let c = RuleEngine::new().entail(&facts).unwrap();
        assert!(!c.truncated);
        let ancestor = find(&c, S::edge("a", "ancestor", "c"));
        assert_eq!(ancestor.rule, "owl:TransitiveProperty");
        assert_eq!(ancestor.premises, [0, 2, 1]);
        assert_eq!(
            find(&c, S::edge("c", "descendant", "a")).rule,
            "owl:inverseOf"
        );
        assert_eq!(
            find(&c, S::edge("b", "peer", "a")).rule,
            "owl:SymmetricProperty"
        );
        assert_eq!(
            c.steps.len(),
            c.steps
                .iter()
                .map(|s| s.statement)
                .collect::<HashSet<_>>()
                .len()
        );
    }

    #[test]
    fn mutual_inclusion_proves_equivalence_only_for_distinct_named_terms() {
        for (inclusion, equivalent, rule) in [
            (SUBCLASS, EQUIVALENT_CLASS, "owl:equivalentClass"),
            (SUBPROPERTY, EQUIVALENT_PROPERTY, "owl:equivalentProperty"),
        ] {
            let facts = [
                S::edge("a", inclusion, "b"),
                S::edge("b", inclusion, "a"),
                S::edge("b", inclusion, "c"),
                S {
                    subject: "c",
                    predicate: inclusion,
                    object: Term::Literal("b"),
                },
                S::edge("d", RDF_TYPE, "a"),
                S::edge("a", inclusion, "d"),
            ];
            let closure = RuleEngine::new().entail(&facts).unwrap();
            assert!(!closure.truncated);
            let forward = find(&closure, S::edge("a", equivalent, "b"));
            assert_eq!(forward.rule, rule);
            assert_eq!(forward.depth, 1);
            assert_eq!(forward.premises, [0, 1]);
            assert_eq!(
                find(&closure, S::edge("b", equivalent, "a")).premises,
                [1, 0]
            );
            assert_eq!(
                closure
                    .steps
                    .iter()
                    .filter(|s| s.statement.predicate == equivalent)
                    .count(),
                2
            );
        }
    }

    #[test]
    fn limits_are_explicit_and_runs_do_not_share_inferences() {
        let mut engine = RuleEngine::new();
        engine.set_max_depth(1);
        let facts = [
            S::edge("x", RDF_TYPE, "a"),
            S::edge("a", SUBCLASS, "b"),
            S::edge("b", SUBCLASS, "c"),
        ];
        let c = engine.entail(&facts).unwrap();
        assert!(c.truncated);
        assert_eq!(find(&c, S::edge("x", RDF_TYPE, "b")).depth, 1);
        assert!(c.steps.iter().all(|d| d.depth <= 1));
        assert_eq!(engine.entail(&facts[..1]).unwrap().steps.len(), 1);
        assert!(engine.entail(&vec![facts[0]; MAX_INPUT + 1]).is_err());
        let names: Vec<_> = (0..100).map(|i| i.to_string()).collect();
        let mut dense = vec![S::edge("p", RDF_TYPE, TRANSITIVE)];
        for name in &names {
            dense.push(S::edge(name, "p", "hub"));
            dense.push(S::edge("hub", "p", name));
        }
        let bounded = engine.entail(&dense).unwrap();
        assert!(bounded.truncated && bounded.steps.len() <= MAX_STEPS);
    }
}
