// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! Offline conversion from a stopped, encrypted Lair 0.0.11 store.
//! Publish the destination config only after reopening and checking all keys.

use aingle_keystore::{keystore_actor::NETWORK_TLS_TAG, legacy_box::LegacyBoxKeys};
use anyhow::{bail, ensure, Context, Result};
use lair_keystore::in_proc_keystore::InProcKeystore;
use lair_keystore_api::{
    dependencies::sodoken::{self, LockedArray, SizedLockedArray},
    prelude::*,
};
use rusqlite::{Connection, OpenFlags};
use std::collections::HashSet;
use std::fmt::Write as _;
use std::io::{Read, Write as _};
use std::path::Path;
use std::sync::{Arc, Mutex};
use zeroize::Zeroizing;

const CONFIG: &str = "lair-keystore-config.yaml";
type BoxKey = ([u8; 32], SizedLockedArray<32>);

fn unlock(root: &Path, pass: SharedLockedArray) -> Result<SizedLockedArray<32>> {
    use sodoken::{argon2, secretstream};
    let mut file = std::fs::File::open(root.join("db_key"))?;
    let mut envelope = [0; 89];
    file.read_exact(&mut envelope)?;
    ensure!(file.read(&mut [0])? == 0, "unexpected db_key size");
    let mut wrapping = SizedLockedArray::<32>::new()?;
    argon2::blocking_argon2id(
        &mut *wrapping.lock(),
        &pass.lock().unwrap().lock(),
        envelope[..16].try_into()?,
        argon2::ARGON2_ID_OPSLIMIT_MODERATE,
        argon2::ARGON2_ID_MEMLIMIT_MODERATE,
    )?;
    let mut state = secretstream::State::default();
    secretstream::init_pull(&mut state, envelope[16..40].try_into()?, &wrapping.lock())?;
    let mut key = SizedLockedArray::new()?;
    let tag = secretstream::pull(&mut state, &mut *key.lock(), &envelope[40..], None)
        .context("could not authenticate the source key file")?;
    ensure!(tag == secretstream::Tag::Final, "incomplete key file");
    Ok(key)
}

fn set_key(db: &Connection, key: &[u8; 32]) -> Result<()> {
    // Refuse builds where SQLite would silently ignore the key pragma.
    let version: String = db.query_row("PRAGMA cipher_version", [], |row| row.get(0))?;
    ensure!(!version.is_empty(), "SQLCipher is required");
    let mut sql = Zeroizing::new(String::with_capacity(84));
    sql.push_str("PRAGMA key = \"x'");
    for byte in key {
        write!(&mut *sql, "{byte:02X}")?;
    }
    sql.push_str("'\";");
    db.execute_batch(&sql)
        .map_err(|_| anyhow::anyhow!("could not set SQLCipher key"))?;
    db.execute_batch("PRAGMA trusted_schema = OFF;")?;
    Ok(())
}

enum Entry {
    Signing([u8; 32], SizedLockedArray<32>),
    Box(BoxKey),
    Tls(CertInfo, LockedArray),
}

fn take<'a>(input: &mut &'a [u8], len: usize) -> Result<&'a [u8]> {
    let (value, rest) = input.split_at_checked(len).context("truncated field")?;
    *input = rest;
    Ok(value)
}

fn field<'a>(input: &mut &'a [u8]) -> Result<&'a [u8]> {
    let n = u64::from_le_bytes(take(input, 8)?.try_into()?);
    take(input, usize::try_from(n)?)
}

fn check_tls(info: &CertInfo, private: &[u8]) -> Result<()> {
    use rustls::pki_types::PrivatePkcs8KeyDer;
    let mut digest = [0; 32];
    sodoken::blake2b::blake2b_hash(&mut digest, &info.cert, None)?;
    ensure!(digest == *info.digest, "certificate digest mismatch");
    let key =
        rustls::crypto::ring::sign::any_supported_type(&PrivatePkcs8KeyDer::from(private).into())?;
    rustls::sign::CertifiedKey::new(vec![info.cert.to_vec().into()], key).keys_match()?;
    Ok(())
}

fn check_box(public: &[u8; 32], secret: &[u8; 32]) -> Result<()> {
    let mut data = [0; 32];
    sodoken::random::randombytes_buf(&mut data)?;
    let mut sealed = [0; 80];
    sodoken::crypto_box::xsalsa_seal(&mut sealed, &data, public)?;
    let mut opened = [0; 32];
    sodoken::crypto_box::xsalsa_seal_open(&mut opened, &sealed, public, secret)?;
    ensure!(opened == data, "X25519 key mismatch");
    Ok(())
}

fn parse(data: &[u8]) -> Result<Entry> {
    ensure!(data.len() == 1024, "invalid Lair 0.0.11 entry size");
    let pad = u32::from_le_bytes(data[4..8].try_into()?) as usize;
    ensure!(pad >= 8 && pad.is_multiple_of(4), "invalid entry padding");
    let mut input = data.get(pad..).context("missing entry")?;
    let tag = u64::from_be_bytes(take(&mut input, 8)?.try_into()?);
    match tag {
        0x10 => {
            let sni = std::str::from_utf8(field(&mut input)?)?;
            let private = field(&mut input)?;
            let cert = Arc::<[u8]>::from(field(&mut input)?);
            let digest: [u8; 32] = take(&mut input, 32)?.try_into()?;
            let info = CertInfo {
                sni: sni.into(),
                cert: cert.into(),
                digest: digest.into(),
            };
            check_tls(&info, private)?;
            let mut key = LockedArray::new(private.len())?;
            key.lock().copy_from_slice(private);
            Ok(Entry::Tls(info, key))
        }
        0x20 | 0x30 => {
            let mut secret = SizedLockedArray::new()?;
            secret.lock().copy_from_slice(take(&mut input, 32)?);
            let public = take(&mut input, 32)?.try_into()?;
            if tag == 0x20 {
                let mut derived = [0; 32];
                let mut sk = SizedLockedArray::<64>::new()?;
                sodoken::sign::seed_keypair(&mut derived, &mut sk.lock(), &secret.lock())?;
                ensure!(public == derived, "signing key mismatch");
                Ok(Entry::Signing(public, secret))
            } else {
                check_box(&public, &secret.lock())?;
                Ok(Entry::Box((public, secret)))
            }
        }
        _ => bail!("unsupported entry type"),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SourceFormat {
    Encrypted,
    WindowsPlaintext,
}

fn read_source(
    root: &Path,
    pass: SharedLockedArray,
    format: SourceFormat,
) -> Result<Vec<(i64, Entry)>> {
    let mut key = unlock(root, pass)?;
    let stopped = || -> Result<()> {
        for name in ["store.sqlite-wal", "store.sqlite-journal"] {
            let p = root.join(name);
            ensure!(
                !p.try_exists()? || p.metadata()?.len() == 0,
                "stop Lair and checkpoint the source before migration"
            );
        }
        Ok(())
    };
    stopped()?;
    // Use an immutable file URI for a stopped store. SQLite must never
    // create WAL sidecars in the source, or copy a plaintext store to disk.
    let path = dunce::canonicalize(root.join("store.sqlite"))?;
    let mut prefix = [0; 16];
    std::fs::File::open(&path)?.read_exact(&mut prefix)?;
    let plaintext = prefix == *b"SQLite format 3\0";
    ensure!(plaintext == (format == SourceFormat::WindowsPlaintext),
        "unexpected storage format; only original plaintext Windows stores require --windows-plaintext");
    let mut uri = url::Url::from_file_path(&path)
        .map_err(|_| anyhow::anyhow!("expected a local database path"))?;
    ensure!(uri.host().is_none(), "expected a local database path");
    uri.set_query(Some("mode=ro&immutable=1"));
    let db = Connection::open_with_flags(
        uri.as_str(),
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    if format == SourceFormat::Encrypted {
        set_key(&db, &key.lock())?;
    } else {
        db.execute_batch("PRAGMA trusted_schema = OFF;")?;
    }
    drop(key);
    let mut query = db.prepare("SELECT id, data FROM lair_entries ORDER BY id")?;
    let mut rows = query.query([])?;
    let first = rows.next()?.context("missing unlock record")?;
    ensure!(
        first.get::<_, i64>(0)? == 0 && first.get_ref(1)?.as_blob()? == [0; 1024],
        "invalid unlock record"
    );
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    while let Some(row) = rows.next()? {
        let id = row.get::<_, i64>(0)?;
        let entry =
            parse(row.get_ref(1)?.as_blob()?).with_context(|| format!("invalid entry {id}"))?;
        let identity = match &entry {
            Entry::Signing(pk, _) => (0, *pk),
            Entry::Box((pk, _)) => (1, *pk),
            Entry::Tls(info, _) => (2, *info.digest),
        };
        ensure!(seen.insert(identity), "duplicate identity at entry {id}");
        out.push((id, entry));
    }
    stopped()?;
    Ok(out)
}

async fn verify_signing(client: &LairClient, pk: [u8; 32]) -> Result<()> {
    let mut challenge = [0; 32];
    sodoken::random::randombytes_buf(&mut challenge)?;
    let sig = client
        .sign_by_pub_key(pk.into(), None, challenge.into())
        .await?;
    ensure!(
        sodoken::sign::verify_detached(&sig, &challenge, &pk),
        "signature verification failed"
    );
    Ok(())
}

struct Report {
    ed: usize,
    x: usize,
    tls: usize,
}

async fn migrate(
    source: &Path,
    dest: &Path,
    format: SourceFormat,
    old_pass: SharedLockedArray,
    pass: SharedLockedArray,
) -> Result<Report> {
    ensure!(!dest.try_exists()?, "destination must not exist");
    let entries = read_source(source, old_pass, format)?;
    #[cfg(unix)]
    {
        let mut builder = std::fs::DirBuilder::new();
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700).create(dest)?;
    }
    #[cfg(not(unix))]
    std::fs::create_dir(dest)?;
    let dest = dunce::canonicalize(dest)?;
    let config = LairServerConfigInner::new(&dest, pass.clone()).await?;
    let yaml = config.to_string();
    let mut signing = Vec::new();
    let mut boxes = Vec::new();
    let mut certificates = Vec::new();
    {
        let server = InProcKeystore::new(Arc::new(config), pass.clone()).await?;
        let store = server.store().await?;
        for (id, entry) in entries {
            match entry {
                Entry::Signing(pk, seed) => {
                    let info = store
                        .insert_seed(
                            Arc::new(Mutex::new(seed)),
                            format!("aingle-ed25519-{id}").into(),
                            false,
                        )
                        .await?;
                    ensure!(*info.ed25519_pub_key == pk, "signing identity changed");
                    signing.push(pk);
                }
                Entry::Box(pair) => boxes.push(pair),
                Entry::Tls(cert_info, key) => {
                    let tag: Arc<str> = if certificates.is_empty() {
                        NETWORK_TLS_TAG.into()
                    } else {
                        format!("{NETWORK_TLS_TAG}-{id}").into()
                    };
                    let priv_key =
                        SecretData::encrypt(store.get_bidi_ctx_key(), Arc::new(Mutex::new(key)))
                            .await?;
                    certificates.push((tag.clone(), cert_info.clone()));
                    store
                        .0
                        .write_entry(Arc::new(LairEntryInner::WkaTlsCert {
                            tag,
                            cert_info,
                            priv_key,
                        }))
                        .await?;
                }
            }
        }
        let client = server.new_client().await?;
        LegacyBoxKeys::seal(&dest, &client, &mut boxes).await?;
        client.shutdown().await?;
    }
    let report = Report {
        ed: signing.len(),
        x: boxes.len(),
        tls: certificates.len(),
    };
    let config = LairServerConfigInner::from_bytes(yaml.as_bytes())?;
    let server = InProcKeystore::new(Arc::new(config), pass).await?;
    let client = server.new_client().await?;
    for pk in signing {
        verify_signing(&client, pk).await?;
    }
    if !boxes.is_empty() {
        let keys = LegacyBoxKeys::load(&dest)?.context("missing X25519 collection")?;
        for (pk, _) in boxes {
            let mut key = keys
                .unlock(&client, &pk)
                .await?
                .context("missing X25519 identity")?;
            check_box(&pk, &key.lock())?;
        }
    }
    for (tag, expected) in certificates {
        let entry = client.get_entry(tag.clone()).await?;
        ensure!(
            matches!(entry,LairEntryInfo::WkaTlsCert{cert_info,..} if cert_info==expected),
            "certificate changed"
        );
        let mut key = client.get_wka_tls_cert_priv_key(tag).await?;
        check_tls(&expected, &key.lock())?;
    }
    client.shutdown().await?;
    let mut file = tempfile::NamedTempFile::new_in(&dest)?;
    file.write_all(yaml.as_bytes())?;
    file.as_file().sync_all()?;
    file.persist_noclobber(dest.join(CONFIG))?;
    Ok(report)
}

fn prompt(label: &str) -> Result<SharedLockedArray> {
    let pass = Zeroizing::new(rpassword::prompt_password(label)?);
    ensure!(!pass.is_empty(), "passphrase cannot be empty");
    let mut locked = LockedArray::new(pass.len())?;
    locked.lock().copy_from_slice(pass.as_bytes());
    Ok(Arc::new(Mutex::new(locked)))
}

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let (format, source, target) = match args.as_slice() {
        [source, target] => (
            SourceFormat::Encrypted,
            Path::new(source),
            Path::new(target),
        ),
        [flag, source, target] if flag == "--windows-plaintext" => (
            SourceFormat::WindowsPlaintext,
            Path::new(source),
            Path::new(target),
        ),
        _ => bail!("usage: aingle-lair-migrate [--windows-plaintext] OLD_DIR NEW_DIR"),
    };
    ensure!(
        source.join("db_key").is_file() && source.join("store.sqlite").is_file(),
        "missing legacy Lair files"
    );
    ensure!(!target.try_exists()?, "destination must not exist");
    let old = prompt("Source passphrase: ")?;
    let new = prompt("New passphrase: ")?;
    let confirm = prompt("Confirm new passphrase: ")?;
    ensure!(
        *new.lock().unwrap().lock() == *confirm.lock().unwrap().lock(),
        "passphrases do not match"
    );
    drop(confirm);
    let report = migrate(source, target, format, old, new).await?;
    println!(
        "Verified {} signing, {} X25519 and {} TLS identities.",
        report.ed, report.x, report.tls
    );
    Ok(())
}

#[cfg(test)]
mod tests;
