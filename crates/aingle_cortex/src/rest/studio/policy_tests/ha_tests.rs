// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

use super::*;
use std::sync::{Arc, Mutex};

async fn pair(w: &mut Writer) -> Result<()> {
    let path = w._dir.path();
    let mut graph = w.state.graph.write().await;
    let standby = ha::Standby::open(
        &mut graph,
        &w.state.dag_verifying_key().unwrap(),
        &path.join("graph"),
        &path.join("standby"),
    )?;
    w.state.studio_standby = Some(Arc::new(Mutex::new(standby)));
    Ok(())
}

#[tokio::test]
async fn ha_status_seed_append_retract_and_fail_closed() {
    let mut w = Writer::new();
    w.set(&w.rules(json!({"actions":["insert","remove"],"subject_prefix":"*","predicate":"*"})));
    let first = w.write(&[("urn:a", "urn:p")], &[]).await.unwrap();
    let signer = w.state.dag_verifying_key().unwrap().to_hex();
    let api = router(w.state.clone(), "test".into(), false);
    assert_eq!(
        studio_api(&api, "studio/ha", None).await.1,
        json!({"enabled":false,"ready":false,"tip":first,"standbyTip":null,"signer":signer,"actions":2})
    );
    drop(api);
    pair(&mut w).await.unwrap();
    let api = router(w.state.clone(), "test".into(), false);
    assert!(w.write(&[("urn:a", "urn:p")], &[]).await.is_err());
    let old = w
        .state
        .graph
        .read()
        .await
        .find(TriplePattern::any())
        .unwrap()[0]
        .id();
    let last = w.write(&[("urn:b", "urn:p")], &[&old]).await.unwrap();
    assert_eq!(
        studio_api(&api, "studio/ha", None).await.1,
        json!({"enabled":true,"ready":true,"tip":last,"standbyTip":last,"signer":signer,"actions":3})
    );
    let directory = w._dir.path().join("standby");
    assert!(!directory.join("node.key").exists());
    let marker = directory.join("pair");
    let binding = fs::read(&marker).unwrap();
    fs::remove_file(&marker).unwrap();
    assert_eq!(studio_api(&api, "studio/ha", None).await.1["ready"], false);
    assert!(w.write(&[("urn:c", "urn:p")], &[]).await.is_err());
    fs::write(&marker, binding).unwrap();
    assert!(w.write(&[("urn:d", "urn:p")], &[]).await.is_err());
    assert_eq!(
        studio_api(&api, "studio/recovery", None).await.1["tip"],
        last
    );
    drop(api);
    w.state.studio_standby = None;
    pair(&mut w).await.unwrap();
    w.write(&[("urn:e", "urn:p")], &[]).await.unwrap();
}

#[tokio::test]
async fn ha_rejects_replaced_or_older_secondary() {
    let mut w = Writer::new();
    pair(&mut w).await.unwrap();
    w.state.studio_standby = None;
    let path = w._dir.path();
    let key = w.state.dag_verifying_key().unwrap();
    {
        let mut graph = w.state.graph.write().await;
        assert!(ha::Standby::open(
            &mut graph,
            &key,
            &path.join("graph"),
            &path.join("replacement")
        )
        .is_err());
        assert!(!path.join("replacement").exists());
        assert!(graph.pin_studio_pair(false, [0; 32]).is_err());
    }
    // Simulate an older, otherwise valid snapshot of the enrolled standby.
    let change = w.signed(&[("urn:only-on-primary", "urn:p")], &[]).await;
    let tip = commit_with_files(&w.state, change, &w.registry, None)
        .await
        .unwrap()
        .0;
    assert!(pair(&mut w).await.is_err());
    assert_eq!(
        w.state
            .graph
            .read()
            .await
            .dag_store()
            .unwrap()
            .tips()
            .unwrap()[0]
            .to_hex(),
        tip
    );
}
