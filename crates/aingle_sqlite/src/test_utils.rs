// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0

//! Helpers for unit tests

use crate::db::DbKind;
use crate::db::DbWrite;
use aingle_zome_types::test_utils::fake_cell_id;
use shrinkwraprs::Shrinkwrap;
use std::sync::Arc;
use tempfile::TempDir;

/// Create a [TestDb] of [DbKind::Cell], backed by a temp directory.
pub fn test_cell_db() -> TestDb {
    let cell_id = fake_cell_id(1);
    test_db(DbKind::Cell(cell_id))
}

fn test_db(kind: DbKind) -> TestDb {
    let tmpdir = Arc::new(TempDir::with_prefix("aingle-test-environments").unwrap());
    TestDb {
        db: DbWrite::new(tmpdir.path(), kind).expect("Couldn't create test database"),
        tmpdir,
    }
}

/// Create a fresh set of test environments with a new TempDir
pub fn test_dbs() -> TestDbs {
    let tempdir = TempDir::with_prefix("aingle-test-environments").unwrap();
    TestDbs::new(tempdir)
}

#[test]
fn fresh_databases_only_create_the_requested_stores() {
    let dbs = test_dbs();
    let root = dbs.tempdir();
    let cell = fake_cell_id(1);
    let cache = DbWrite::test(&root, DbKind::Cache(cell.saf_hash().clone())).unwrap();
    let cell = DbWrite::test(&root, DbKind::Cell(cell)).unwrap();
    let mut stores: Vec<_> = std::fs::read_dir(root.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    stores.sort();
    assert_eq!(stores, ["cache", "cell", "conductor", "wasm"]);
    for (db, tables) in [
        (cell, "Entry,Header,SgdOp,ValidationReceipt"),
        (cache, "Entry,Header,SgdOp,ValidationReceipt"),
        (dbs.conductor(), "ConductorState"),
        (dbs.wasm(), "EntryDef,SafDef,Wasm"),
    ] {
        let actual: String = db
            .conn()
            .unwrap()
            .query_row(
                "SELECT group_concat(name, ',') FROM (SELECT name FROM sqlite_master
                 WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name)",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(actual, tables, "unexpected tables in {}", db.kind());
    }
}

/// A test database in a temp directory
#[derive(Clone, Shrinkwrap)]
pub struct TestDb {
    #[shrinkwrap(main_field)]
    /// sqlite database
    db: DbWrite,
    /// temp directory for this environment
    tmpdir: Arc<TempDir>,
}

impl TestDb {
    /// Accessor
    pub fn db(&self) -> DbWrite {
        self.db.clone()
    }

    /// Accessor
    pub fn tmpdir(&self) -> Arc<TempDir> {
        self.tmpdir.clone()
    }
}

#[derive(Clone)]
/// A container for the conductor and Wasm environments.
pub struct TestDbs {
    /// A test conductor environment
    conductor: DbWrite,
    /// A test wasm environment
    wasm: DbWrite,
    /// The shared root temp dir for these environments
    tempdir: Arc<TempDir>,
}

#[allow(missing_docs)]
impl TestDbs {
    /// Create both environments in a fresh directory.
    pub fn new(tempdir: TempDir) -> Self {
        use DbKind::*;
        let conductor = DbWrite::new(tempdir.path(), Conductor).unwrap();
        let wasm = DbWrite::new(tempdir.path(), Wasm).unwrap();
        Self {
            conductor,
            wasm,
            tempdir: Arc::new(tempdir),
        }
    }

    pub fn conductor(&self) -> DbWrite {
        self.conductor.clone()
    }

    pub fn wasm(&self) -> DbWrite {
        self.wasm.clone()
    }

    /// Get the root temp dir for these environments
    pub fn tempdir(&self) -> Arc<TempDir> {
        self.tempdir.clone()
    }
}

#[macro_export]
/// Macro to generate a fresh reader from an DbRead with less boilerplate
/// Use this in tests, where everything gets unwrapped anyway
macro_rules! fresh_reader_test {
    ($env: expr, $f: expr) => {{
        let mut conn = $env.conn().unwrap();
        $crate::db::ReadManager::with_reader(&mut conn, |r| {
            $crate::error::DatabaseResult::Ok($f(r))
        })
        .unwrap()
    }};
}

#[macro_export]
/// Macro to generate a fresh reader from an DbRead with less boilerplate
/// Use this in tests, where everything gets unwrapped anyway
macro_rules! print_stmts_test {
    ($env: expr, $f: expr) => {{
        let mut conn = $env.conn().unwrap();
        use $crate::rusqlite::trace::{TraceEvent, TraceEventCodes};
        conn.trace_v2(
            TraceEventCodes::SQLITE_TRACE_STMT,
            Some(|event: TraceEvent<'_>| {
                if let TraceEvent::Stmt(_, sql) = event {
                    println!("{}", sql);
                }
            }),
        )
        .unwrap();
        let r = $crate::db::ReadManager::with_reader(&mut conn, |r| {
            $crate::error::DatabaseResult::Ok($f(r))
        })
        .unwrap();
        conn.trace_v2(TraceEventCodes::empty(), None::<fn(TraceEvent<'_>)>)
            .unwrap();
        r
    }};
}
