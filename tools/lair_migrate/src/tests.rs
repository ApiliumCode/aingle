// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0

use super::*;
use sodoken::{random::randombytes_buf, secretstream, sign};
use tempfile::tempdir;

#[test]
fn cli_requires_two_paths_and_explicit_plaintext_opt_in() {
    let args = Args::try_parse_from(["migrate", "old dir", "new dir"]).unwrap();
    assert!(!args.windows_plaintext);
    assert_eq!(args.old_dir, Path::new("old dir"));
    assert_eq!(args.new_dir, Path::new("new dir"));
    let plain = Args::try_parse_from(["migrate", "--windows-plaintext", "old", "new"]).unwrap();
    assert!(plain.windows_plaintext);
    assert!(Args::try_parse_from(["migrate", "--windows-plaintext", "old"]).is_err());
    assert!(Args::try_parse_from(["migrate", "--plaintext", "old", "new"]).is_err());
}

fn random_pass() -> SharedLockedArray {
    let mut pass = LockedArray::new(32).unwrap();
    randombytes_buf(&mut pass.lock()).unwrap();
    Arc::new(Mutex::new(pass))
}

// Write the 0.0.11 wire format independently of the reader, including the
// SQLCipher unlock row, encrypted key file, padding and little-endian lengths.
fn fixture(
    root: &Path,
    pass: &SharedLockedArray,
    entries: &[&[u8]],
    encrypted_db: bool,
) -> Result<()> {
    let mut salt = [0; 16];
    randombytes_buf(&mut salt)?;
    let mut wrapping = SizedLockedArray::<32>::new()?;
    sodoken::argon2::blocking_argon2id(
        &mut *wrapping.lock(),
        &pass.lock().unwrap().lock(),
        &salt,
        3,
        268435456,
    )?;
    let mut key = SizedLockedArray::<32>::new()?;
    randombytes_buf(&mut *key.lock())?;
    let mut state = secretstream::State::default();
    let mut header = [0; 24];
    secretstream::init_push(&mut state, &mut header, &wrapping.lock())?;
    let mut encrypted = [0; 49];
    secretstream::push(
        &mut state,
        &mut encrypted,
        &*key.lock(),
        None,
        secretstream::Tag::Final,
    )?;
    std::fs::write(
        root.join("db_key"),
        [&salt[..], &header, &encrypted].concat(),
    )?;
    let db = Connection::open(root.join("store.sqlite"))?;
    if encrypted_db {
        set_key(&db, &key.lock())?;
    }
    db.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE lair_entries (id INTEGER PRIMARY KEY, data BLOB NOT NULL); INSERT INTO lair_entries VALUES(0, zeroblob(1024));")?;
    for entry in entries {
        db.execute("INSERT INTO lair_entries (data) VALUES (?)", [entry])?;
    }
    Ok(())
}

fn record(tag: u8, pad: usize) -> Zeroizing<Vec<u8>> {
    let mut bytes = Zeroizing::new(vec![0u8; 1024]);
    randombytes_buf(&mut bytes).unwrap();
    bytes[4..8].copy_from_slice(&(pad as u32).to_le_bytes());
    bytes[pad..pad + 8].copy_from_slice(&u64::from(tag).to_be_bytes());
    bytes
}

#[test]
fn rejects_malformed_legacy_records() {
    let mut row = record(0x10, 16);
    row[24..32].copy_from_slice(&u64::MAX.to_le_bytes());
    assert!(parse(&row).is_err());
    assert!(parse(&row[..1023]).is_err());
    row[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(parse(&row).is_err());
    assert!(parse(&record(0x40, 64)).is_err());
    assert!(parse(&record(0x30, 64)).is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn preserves_all_key_types_and_refuses_incomplete_or_unauthorized_imports() -> Result<()> {
    let old = tempdir()?;
    let dst = tempdir()?;
    let new = dst.path().join("fresh");
    let pass = random_pass();
    let new_pass = random_pass();
    let mut ed = record(0x20, 64);
    let mut pk = [0; 32];
    let mut sk = SizedLockedArray::<64>::new()?;
    sign::seed_keypair(&mut pk, &mut sk.lock(), ed[72..104].try_into()?)?;
    ed[104..136].copy_from_slice(&pk);
    let mut x = record(0x30, 64);
    let mut xpub = [0; 32];
    let mut xsec = SizedLockedArray::<32>::new()?;
    sodoken::crypto_box::xsalsa_keypair(&mut xpub, &mut xsec.lock())?;
    x[72..104].copy_from_slice(&*xsec.lock());
    x[104..136].copy_from_slice(&xpub);
    let mut tls = record(0x10, 16);
    let cert = lair_keystore_api::internal::tls::tls_cert_self_signed_new().await?;
    let mut pos = 24;
    for field in [
        cert.sni.as_bytes(),
        &*cert.priv_key.lock().unwrap().lock(),
        &cert.cert[..],
    ] {
        tls[pos..pos + 8].copy_from_slice(&(field.len() as u64).to_le_bytes());
        pos += 8;
        tls[pos..pos + field.len()].copy_from_slice(field);
        pos += field.len();
    }
    tls[pos..pos + 32].copy_from_slice(&cert.digest[..]);
    fixture(old.path(), &pass, &[&ed, &x, &tls], true)?;
    let file = old.path().join("store.sqlite");
    let original = std::fs::read(&file)?;
    assert!(!original.starts_with(b"SQLite format 3"));
    assert!(migrate(
        old.path(),
        &new,
        SourceFormat::Encrypted,
        random_pass(),
        new_pass.clone()
    )
    .await
    .is_err());
    assert!(!new.exists());
    let keys = old.path().join("db_key");
    let mut encrypted = std::fs::read(&keys)?;
    encrypted[88] ^= 1;
    std::fs::write(&keys, &encrypted)?;
    assert!(migrate(
        old.path(),
        &new,
        SourceFormat::Encrypted,
        pass.clone(),
        new_pass.clone()
    )
    .await
    .is_err());
    assert!(!new.exists());
    encrypted[88] ^= 1;
    std::fs::write(&keys, &encrypted)?;
    let report = migrate(
        old.path(),
        &new,
        SourceFormat::Encrypted,
        pass.clone(),
        new_pass.clone(),
    )
    .await?;
    assert_eq!((report.ed, report.x, report.tls), (1, 1, 1));
    assert_eq!(std::fs::read(&file)?, original);
    assert_eq!(std::fs::read(&keys)?, encrypted);
    assert!(migrate(
        old.path(),
        &new,
        SourceFormat::Encrypted,
        pass,
        new_pass.clone()
    )
    .await
    .is_err());
    let config = LairServerConfigInner::from_bytes(&std::fs::read(new.join(CONFIG))?)?;
    let server = InProcKeystore::new(Arc::new(config), new_pass).await?;
    let client = server.new_client().await?;
    verify_signing(&client, pk).await?;
    let migrated = LegacyBoxKeys::load(&new)?.unwrap();
    let mut recovered = migrated.unlock(&client, &xpub).await?.unwrap();
    assert_eq!(&*recovered.lock(), &*xsec.lock());
    let mut recovered_tls = client
        .get_wka_tls_cert_priv_key(NETWORK_TLS_TAG.into())
        .await?;
    assert_eq!(
        &*recovered_tls.lock(),
        &*cert.priv_key.lock().unwrap().lock()
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn windows_plaintext_requires_opt_in_and_authentication() -> Result<()> {
    let source = tempdir()?;
    let destination = tempdir()?;
    let target = destination.path().join("new");
    let pass = random_pass();
    let mut row = record(0x20, 64);
    let mut pk = [0; 32];
    let mut sk = SizedLockedArray::<64>::new()?;
    sign::seed_keypair(&mut pk, &mut sk.lock(), row[72..104].try_into()?)?;
    row[104..136].copy_from_slice(&pk);
    fixture(source.path(), &pass, &[&row], false)?;
    let mode = SourceFormat::WindowsPlaintext;
    assert!(read_source(source.path(), pass.clone(), SourceFormat::Encrypted).is_err());
    assert!(read_source(source.path(), random_pass(), mode).is_err());
    let wal = source.path().join("store.sqlite-wal");
    std::fs::write(&wal, b"not checkpointed")?;
    assert!(read_source(source.path(), pass.clone(), mode).is_err());
    std::fs::remove_file(wal)?;
    let report = migrate(source.path(), &target, mode, pass, random_pass()).await?;
    assert_eq!(report.ed, 1);
    let cfg = LairServerConfigInner::from_bytes(&std::fs::read(target.join(CONFIG))?)?;
    // Lair 0.9 keeps 32 header bytes readable for file recognition. An
    // unkeyed connection must not be able to read the schema or the rows.
    assert_eq!(std::fs::read_dir(source.path())?.count(), 2);
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY;
    let original = Connection::open_with_flags(source.path().join("store.sqlite"), flags)?;
    assert_eq!(
        original.query_row("SELECT COUNT(*) FROM lair_entries", [], |r| r
            .get::<_, i64>(0))?,
        2
    );
    drop(original);
    let mut uri = url::Url::from_file_path(&cfg.store_file).unwrap();
    uri.set_query(Some("mode=ro&immutable=1"));
    let encrypted = Connection::open_with_flags(uri.as_str(), flags | OpenFlags::SQLITE_OPEN_URI)?;
    let result = encrypted.query_row("SELECT COUNT(*) FROM sqlite_schema", [], |r| {
        r.get::<_, i64>(0)
    });
    // Depending on the encrypted page bytes SQLite reports either a
    // malformed database or an unsupported schema format.
    let err = result.expect_err("the destination schema must require a key");
    assert!(
        matches!(
            err.sqlite_error_code(),
            Some(rusqlite::ErrorCode::NotADatabase | rusqlite::ErrorCode::DatabaseCorrupt)
        ) || matches!(&err, rusqlite::Error::SqliteFailure(_, Some(msg)) if msg == "unsupported file format"),
        "unexpected unkeyed read failure: {err}"
    );
    Ok(())
}
