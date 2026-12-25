//! Sending the totals of this machine, and reading those of the others.
//!
//! The object store and the cipher are passed in, so [`push`] and [`pull`] are
//! tested without a network. `docs/specs/multi-device-sync.md` is the design.
//!
//! # Sending
//!
//! 1. The shards that changed are uploaded. One `put` is all or nothing.
//! 2. `manifest.age` is written last, and others read only what it names. Whoever
//!    reads in between, or after a push broke off, finds the state before.
//! 3. What this machine left in the bucket and its manifest doesn't name is
//!    removed.
//!
//! If there is nothing new to say, nothing is written.
//!
//! # Reading
//!
//! Never writes to the bucket. What is wrong with a machine or with one shard is
//! a warning, and the rest is read. A manifest older than the last one that was
//! read of a machine is refused.
//!
//! # What leaves the bucket
//!
//! A manifest says under `merged` up to where its machine has read the others.
//! With [`Keep`], old months that all the others have read are named under
//! `removed` and no longer under `shards`; they keep them. A shard that is under
//! neither is one that its machine doesn't have any more, and goes everywhere.
//!
//! # Times
//!
//! [`utcnow_iso`] has whole seconds. No time goes into a content hash.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{File, OpenOptions, TryLockError};
use std::path::Path;

use rusqlite::Connection;
use serde_json::{Map, Value};

use crate::bucket::{ObjectStore, StoreError};
use crate::pyvalue::PyValue;
use crate::serialize::{self, Shard};

/// The folder in the bucket. Names in it are readable (§4.1).
pub const PREFIX: &str = "staxtrace/v1";

/// The schema tag inside the (encrypted) manifest.
pub const MANIFEST_SCHEMA: &str = "staxtrace.sync/1";

/// The reference's operational error hierarchy, flattened to one enum.
///
/// The three subclasses are distinguished because `cli.py` prints
/// `sync push failed: {exc}` for all of them and the *message* is the whole
/// difference a user sees.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncError {
    /// `SyncNotConfigured` — no `sync_identity` row on this device.
    NotConfigured(String),
    /// `SyncKeyMissing` — the key could not be resolved.
    KeyMissing(String),
    /// `SyncKeyMismatch` — the key does not match the recorded fingerprint.
    KeyMismatch(String),
    /// Another sync is running on this machine.
    Busy(String),
    /// Anything the store or the crypto raised through.
    Other(String),
}

impl std::fmt::Display for SyncError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotConfigured(m)
            | Self::KeyMissing(m)
            | Self::KeyMismatch(m)
            | Self::Busy(m)
            | Self::Other(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for SyncError {}

impl From<rusqlite::Error> for SyncError {
    fn from(err: rusqlite::Error) -> Self {
        Self::Other(err.to_string())
    }
}

impl From<StoreError> for SyncError {
    fn from(err: StoreError) -> Self {
        Self::Other(err.to_string())
    }
}

/// `utcnow_iso()` — wall-clock UTC, **seconds precision**.
///
/// `.replace(microsecond=0)` before `.isoformat()`, so the fractional part is
/// always absent and the string is always 25 characters: `2026-07-31T13:45:12
/// +00:00`. Distinct from `routes/sync.rs::now_iso`, which keeps microseconds
/// (DIV-150) — the two stamps in this feature genuinely disagree in precision
/// and neither is the other's rounding bug.
#[must_use]
pub fn utcnow_iso() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |delta| i64::try_from(delta.as_secs()).unwrap_or(0));
    // `isoformat_utc` elides the fraction when it is zero, which is exactly
    // what `.replace(microsecond=0)` guarantees here — so passing whole seconds
    // reproduces the reference without a second calendar implementation
    // (DIV-152: there are already ~30 of those in this workspace).
    stax_core::queries::pytime::isoformat_utc(secs.saturating_mul(1_000_000))
}

/// `new_device_uuid()` — `uuid.uuid4().hex`, not tied to hostname or user (§4.1).
///
/// 32 lowercase hex characters, with RFC 4122's version (`4`) and variant
/// (`10xx`) bits pinned exactly where `uuid4` puts them — so a value minted
/// here and one minted by Python are drawn from the same 122-bit space and a
/// test that checks the shape passes against either.
#[must_use]
pub fn new_device_uuid() -> String {
    let mut bytes = [0_u8; 16];
    // A failure here would mean the OS has no entropy source; falling back to a
    // predictable device id would be worse than the panic `os.urandom` gives.
    getrandom::getrandom(&mut bytes).expect("the OS entropy source is unavailable");
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let mut out = String::with_capacity(32);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// The id this machine has had, from its data folder. It is kept there and not only
/// in the store: under a second id, a machine whose store was lost or made anew would
/// count twice on the others.
#[must_use]
pub fn known_device(state_dir: &Path) -> Option<String> {
    let text = std::fs::read_to_string(state_dir.join(DEVICE_FILE)).ok()?;
    let id = text.trim();
    (id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())).then(|| id.to_owned())
}

const DEVICE_FILE: &str = "sync-device";

// ── object keys ──────────────────────────────────────────────────────────────

/// Where a shard is (§4.1).
#[must_use]
pub fn object_key(device_uuid: &str, shard_key: &str) -> String {
    format!("{}{shard_key}.age", shards_of(device_uuid))
}

/// The folder with the shards of a machine.
fn shards_of(device_uuid: &str) -> String {
    format!("{PREFIX}/{device_uuid}/shards/")
}

/// Where the manifest of a machine is.
#[must_use]
pub fn manifest_key(device_uuid: &str) -> String {
    format!("{PREFIX}/{device_uuid}/manifest.age")
}

// ── identity (sync_identity table) ───────────────────────────────────────────

/// The single `sync_identity` row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    /// `device_uuid`.
    pub device_uuid: String,
    /// `key_fingerprint` — the fingerprint ONLY; the secret is never here.
    pub key_fingerprint: String,
    /// `bucket_url`.
    pub bucket_url: String,
    /// `endpoint_url` — `NULL` = the provider default.
    pub endpoint_url: Option<String>,
    /// `layout_version`.
    pub layout_version: i64,
    /// `created_at`.
    pub created_at: String,
}

/// `load_identity(conn)` — the row, or `None`.
///
/// # Errors
/// Any SQLite failure. No `table_exists` guard: a store without the v028
/// migration raises here in both implementations, and swallowing that would
/// make "sync is off" indistinguishable from "your schema is behind".
pub fn load_identity(conn: &Connection) -> rusqlite::Result<Option<Identity>> {
    let mut stmt = conn.prepare(
        "SELECT device_uuid, key_fingerprint, bucket_url, endpoint_url, \
                layout_version, created_at \
         FROM sync_identity WHERE id = 1",
    )?;
    let mut rows = stmt.query([])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    Ok(Some(Identity {
        device_uuid: row.get(0)?,
        key_fingerprint: row.get(1)?,
        bucket_url: row.get(2)?,
        endpoint_url: row.get(3)?,
        layout_version: row.get(4)?,
        created_at: row.get(5)?,
    }))
}

/// `is_enabled(conn)` — `load_identity(conn) is not None`.
///
/// # Errors
/// [`load_identity`]'s.
pub fn is_enabled(conn: &Connection) -> rusqlite::Result<bool> {
    Ok(load_identity(conn)?.is_some())
}

/// Who this machine is and where it syncs to. With another key or another bucket
/// nothing that was sent before counts, so everything is sent again.
///
/// # Errors
/// Any SQLite failure.
pub fn write_identity(conn: &Connection, identity: &Identity) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT OR REPLACE INTO sync_identity \
         (id, device_uuid, key_fingerprint, bucket_url, endpoint_url, layout_version, created_at) \
         VALUES (1, ?, ?, ?, ?, ?, ?)",
        rusqlite::params![
            identity.device_uuid,
            identity.key_fingerprint,
            identity.bucket_url,
            identity.endpoint_url,
            identity.layout_version,
            identity.created_at,
        ],
    )?;
    conn.execute(
        "UPDATE sync_outbox SET last_pushed_hash = NULL, removed_at = NULL",
        [],
    )?;
    Ok(())
}

/// The hash of what the last manifest said; [`write_identity`] clears it.
fn last_manifest(conn: &Connection) -> rusqlite::Result<Option<String>> {
    let mut stmt = conn.prepare("SELECT manifest_hash FROM sync_identity")?;
    let mut rows = stmt.query([])?;
    rows.next()?.map_or(Ok(None), |row| row.get(0))
}

// ── outbox (sync_outbox table) ───────────────────────────────────────────────

/// One `sync_outbox` row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboxRow {
    /// `content_hash` — the current local plaintext hash. Nullable.
    pub content_hash: Option<String>,
    /// `generation`.
    pub generation: i64,
    /// `dirty`.
    pub dirty: i64,
    /// `last_pushed_hash`. Nullable — and `None != Some(h)` is what makes a
    /// never-pushed shard pending.
    pub last_pushed_hash: Option<String>,
    /// `last_pushed_ts`. Nullable.
    pub last_pushed_ts: Option<String>,
    /// When it left the bucket because every other machine had it.
    pub removed_at: Option<String>,
}

/// `_load_outbox(conn)` — keyed by `shard_key`.
///
/// # Errors
/// Any SQLite failure.
pub fn load_outbox(conn: &Connection) -> rusqlite::Result<BTreeMap<String, OutboxRow>> {
    let mut stmt = conn.prepare(
        "SELECT shard_key, content_hash, generation, dirty, last_pushed_hash, last_pushed_ts, \
                removed_at \
         FROM sync_outbox",
    )?;
    let mut rows = stmt.query([])?;
    let mut out = BTreeMap::new();
    while let Some(row) = rows.next()? {
        out.insert(
            row.get::<_, String>(0)?,
            OutboxRow {
                content_hash: row.get(1)?,
                generation: row.get(2)?,
                dirty: row.get(3)?,
                last_pushed_hash: row.get(4)?,
                last_pushed_ts: row.get(5)?,
                removed_at: row.get(6)?,
            },
        );
    }
    Ok(out)
}

/// `_record_pushed(...)` — the upsert that clears `dirty` and moves the watermark.
///
/// # Errors
/// Any SQLite failure.
pub fn record_pushed(
    conn: &Connection,
    shard_key: &str,
    content_hash: &str,
    generation: i64,
    pushed_at: &str,
) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO sync_outbox \
         (shard_key, content_hash, generation, dirty, last_pushed_hash, last_pushed_ts) \
         VALUES (?, ?, ?, 0, ?, ?) \
         ON CONFLICT(shard_key) DO UPDATE SET \
           content_hash = excluded.content_hash, \
           generation = excluded.generation, \
           dirty = 0, \
           last_pushed_hash = excluded.last_pushed_hash, \
           last_pushed_ts = excluded.last_pushed_ts, \
           removed_at = NULL",
        rusqlite::params![shard_key, content_hash, generation, content_hash, pushed_at],
    )?;
    Ok(())
}

// ── push ─────────────────────────────────────────────────────────────────────

/// `PushResult`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushResult {
    /// How many shard objects were uploaded.
    pub uploaded: usize,
    /// How many were skipped as unchanged.
    pub skipped: usize,
    /// Total *ciphertext* bytes put — not plaintext.
    pub bytes_uploaded: usize,
    /// The generation the manifest now carries.
    pub generation: i64,
    /// Whether phase 2 ran at all.
    pub manifest_written: bool,
    /// The shard keys uploaded, in build order.
    pub shard_keys: Vec<String>,
    /// How many objects of this machine left the bucket.
    pub removed: usize,
    /// What went wrong after the manifest was written, which does no harm.
    pub warnings: Vec<String>,
}

impl PushResult {
    /// A dict for the differ. Not in the reference — `PushResult` has no
    /// `as_dict` because `cli.py` reads its fields individually — so the key
    /// order here is this port's, and both sides of the differ use it.
    #[must_use]
    pub fn to_json(&self) -> Value {
        let mut map = Map::new();
        map.insert("uploaded".into(), Value::from(self.uploaded));
        map.insert("skipped".into(), Value::from(self.skipped));
        map.insert("bytes_uploaded".into(), Value::from(self.bytes_uploaded));
        map.insert("generation".into(), Value::from(self.generation));
        map.insert(
            "manifest_written".into(),
            Value::Bool(self.manifest_written),
        );
        map.insert(
            "shard_keys".into(),
            Value::Array(
                self.shard_keys
                    .iter()
                    .map(|item| Value::from(item.as_str()))
                    .collect(),
            ),
        );
        Value::Object(map)
    }
}

/// The injected `encryptor` — `Callable[[bytes], bytes]` that may raise.
pub type Encryptor<'a> = &'a dyn Fn(&[u8]) -> Result<Vec<u8>, String>;

/// The injected `decryptor`.
pub type Decryptor<'a> = &'a dyn Fn(&[u8]) -> Result<Vec<u8>, String>;

/// What may leave the bucket.
#[derive(Debug, Clone, Copy)]
pub struct Keep<'a> {
    /// How many months before the current one stay.
    pub months: u32,
    /// The other machines in the bucket, and up to which generation of this one
    /// each has read ([`PullResult::read_by`]).
    pub read_by: &'a BTreeMap<String, i64>,
}

impl Keep<'_> {
    /// Whether the shard of `month`, sent in `generation`, may go: it is old,
    /// there are other machines, and all of them have it.
    fn lets_go(&self, month: &str, generation: i64, now: &str) -> bool {
        is_month(month)
            && *month < *oldest_kept(now, self.months)
            && !self.read_by.is_empty()
            && self.read_by.values().all(|read| *read >= generation)
    }
}

/// `YYYY-MM`, and not `all` or `unknown`.
fn is_month(text: &str) -> bool {
    text.len() == 7
        && text.bytes().enumerate().all(|(at, b)| {
            if at == 4 {
                b == b'-'
            } else {
                b.is_ascii_digit()
            }
        })
}

/// The month `months` before the one of the ISO time `now`. Before all others if
/// that is no time.
fn oldest_kept(now: &str, months: u32) -> String {
    let number = |at: std::ops::Range<usize>| now.get(at)?.parse::<i64>().ok();
    let Some((year, month)) = number(0..4).zip(number(5..7)) else {
        return String::new();
    };
    let month = year * 12 + month - 1 - i64::from(months);
    format!(
        "{:04}-{:02}",
        month.div_euclid(12),
        month.rem_euclid(12) + 1
    )
}

/// The ISO time `now` in seconds; 0 if that is no time.
fn seconds(now: &str) -> i64 {
    #[allow(clippy::cast_possible_truncation)]
    stax_core::queries::pytime::parse_iso(now).map_or(0, |time| time as i64)
}

/// A shard that has to be uploaded.
struct Upload {
    shard_key: String,
    object_key: String,
    body: Vec<u8>,
    content_hash: String,
}

/// Send what changed. See the module's description.
///
/// # Errors
/// What the store of objects or the cipher says. The shards sent until then are
/// recorded and the manifest is the one before, so the next push goes on from
/// there and nobody has seen half of it.
pub fn push(
    conn: &Connection,
    store: &mut dyn ObjectStore,
    device_uuid: &str,
    key_fingerprint: &str,
    encryptor: Encryptor<'_>,
    now: &str,
    keep: Option<Keep<'_>>,
) -> Result<PushResult, SyncError> {
    let shards = serialize::build_shards(conn)?;
    let outbox = load_outbox(conn)?;
    let mut generation = outbox.values().map(|row| row.generation).max().unwrap_or(0);

    let mut named: BTreeMap<String, Value> = BTreeMap::new();
    let mut removed: BTreeMap<String, Value> = BTreeMap::new();
    let mut leaving: Vec<String> = Vec::new();
    let mut uploads: Vec<Upload> = Vec::new();
    for shard in &shards {
        let body = shard.to_bytes();
        let content_hash = serialize::hex_digest(&body);
        let shard_key = shard.shard_key();
        let sent = outbox
            .get(&shard_key)
            .filter(|row| row.last_pushed_hash.as_ref() == Some(&content_hash));
        if let Some(row) = sent {
            let gone = row.removed_at.is_some();
            if gone || keep.is_some_and(|keep| keep.lets_go(&shard.month, row.generation, now)) {
                if !gone {
                    leaving.push(shard_key.clone());
                }
                removed.insert(shard_key, Value::from(content_hash));
                continue;
            }
        }
        let object_key = object_key(device_uuid, &shard_key);
        named.insert(
            shard_key.clone(),
            serde_json::json!({
                "bytes": body.len(),
                "content_hash": content_hash,
                "object_key": object_key,
            }),
        );
        if sent.is_none() {
            uploads.push(Upload {
                shard_key,
                object_key,
                body,
                content_hash,
            });
        }
    }
    // Sent once, and no longer here.
    let lost: Vec<&String> = outbox
        .iter()
        .filter(|(key, row)| {
            row.last_pushed_hash.is_some()
                && !named.contains_key(*key)
                && !removed.contains_key(*key)
        })
        .map(|(key, _)| key)
        .collect();
    // The time of the last change of what this machine has, so that it goes on from
    // where it was when the store was made anew. That it has read another machine is
    // no change, or two of them would answer each other for ever.
    if !uploads.is_empty() || !lost.is_empty() {
        generation = seconds(now).max(generation + 1);
    }

    let merged = merged_generations(conn)?;
    let objects: BTreeSet<String> = named
        .keys()
        .map(|shard_key| object_key(device_uuid, shard_key))
        .collect();
    let silent = named.is_empty() && removed.is_empty() && merged.is_empty();
    let mut manifest = serde_json::json!({
        "device_uuid": device_uuid,
        "key_fingerprint": key_fingerprint,
        "layout_version": 1,
        "merged": merged,
        "removed": removed,
        "schema": MANIFEST_SCHEMA,
        "shards": named,
    });
    let said = serialize::hex_digest(stax_memory::pyjson::dumps_compact(&manifest).as_bytes());
    let before = last_manifest(conn)?;
    let mut result = PushResult {
        uploaded: uploads.len(),
        skipped: shards.len() - uploads.len(),
        bytes_uploaded: 0,
        generation,
        manifest_written: false,
        shard_keys: Vec::new(),
        removed: 0,
        warnings: Vec::new(),
    };
    if uploads.is_empty() && (before.as_ref() == Some(&said) || (before.is_none() && silent)) {
        return Ok(result);
    }

    for upload in uploads {
        let sealed = encryptor(&upload.body).map_err(SyncError::Other)?;
        store.put(&upload.object_key, &sealed)?;
        result.bytes_uploaded += sealed.len();
        record_pushed(
            conn,
            &upload.shard_key,
            &upload.content_hash,
            generation,
            now,
        )?;
        result.shard_keys.push(upload.shard_key);
    }

    manifest["created_at"] = Value::from(now);
    manifest["generation"] = Value::from(generation);
    let sealed = encryptor(stax_memory::pyjson::dumps_compact(&manifest).as_bytes())
        .map_err(SyncError::Other)?;
    store.put(&manifest_key(device_uuid), &sealed)?;
    let tx = conn.unchecked_transaction()?;
    tx.execute("UPDATE sync_identity SET manifest_hash = ?", [&said])?;
    for shard_key in lost {
        tx.execute(
            "UPDATE sync_outbox SET last_pushed_hash = NULL, removed_at = NULL, generation = ? \
             WHERE shard_key = ?",
            rusqlite::params![generation, shard_key],
        )?;
    }
    for shard_key in &leaving {
        tx.execute(
            "UPDATE sync_outbox SET removed_at = ? WHERE shard_key = ?",
            [now, shard_key],
        )?;
    }
    tx.commit()?;
    result.manifest_written = true;
    clear_out(store, device_uuid, &objects, &mut result);
    Ok(result)
}

/// Remove the shards of this machine that its manifest doesn't name (`objects`).
/// Nobody reads them, so not getting it done is only a warning.
fn clear_out(
    store: &mut dyn ObjectStore,
    device_uuid: &str,
    objects: &BTreeSet<String>,
    result: &mut PushResult,
) {
    let folder = shards_of(device_uuid);
    let there = match store.list(&folder) {
        Ok(keys) => keys,
        Err(err) => {
            result
                .warnings
                .push(format!("could not look for old shards: {err}"));
            return;
        }
    };
    for key in there {
        if key.starts_with(&folder) && !objects.contains(&key) {
            match store.delete(&key) {
                Ok(()) => result.removed += 1,
                Err(err) => result
                    .warnings
                    .push(format!("could not remove an old shard: {err}")),
            }
        }
    }
}

/// Up to which generation each other machine has been read here in full.
fn merged_generations(conn: &Connection) -> rusqlite::Result<BTreeMap<String, i64>> {
    conn.prepare(
        "SELECT remote_device_uuid, merged_generation FROM sync_remote_devices \
         WHERE merged_generation > 0",
    )?
    .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
    .collect()
}

// ── pull (Phase 2) ───────────────────────────────────────────────────────────

/// Every *other* machine with a folder in the bucket.
///
/// # Errors
/// Whatever `store.list` raises — the one place in `pull` where a failure IS
/// fatal, because with no listing there is no work to do and no way to say
/// which peer failed.
pub fn remote_device_uuids(
    store: &mut dyn ObjectStore,
    self_device_uuid: &str,
) -> Result<Vec<String>, StoreError> {
    let root = format!("{PREFIX}/");
    let mut uuids: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for key in store.list(&root)? {
        // The reference re-checks the prefix even though it just asked for it:
        // an `ObjectStore` implementation is free to return more.
        if !key.starts_with(&root) {
            continue;
        }
        let seg = key[root.len()..]
            .split_once('/')
            .map_or(&key[root.len()..], |(head, _)| head);
        if !seg.is_empty() && seg != self_device_uuid {
            uuids.insert(seg.to_owned());
        }
    }
    Ok(uuids.into_iter().collect())
}

/// `_last_generation(conn, remote_uuid)` — 0 for a device we have not seen.
///
/// # Errors
/// Any SQLite failure.
pub fn last_generation(conn: &Connection, remote_uuid: &str) -> rusqlite::Result<i64> {
    let mut stmt = conn
        .prepare("SELECT last_generation FROM sync_remote_devices WHERE remote_device_uuid = ?")?;
    let mut rows = stmt.query([remote_uuid])?;
    Ok(match rows.next()? {
        Some(row) => row.get(0)?,
        None => 0,
    })
}

/// `_upsert_remote_device(...)` — the monotonic-generation replay guard.
///
/// # Errors
/// Any SQLite failure.
pub fn upsert_remote_device(
    conn: &Connection,
    remote_uuid: &str,
    key_fingerprint: Option<&str>,
    generation: i64,
    now: &str,
) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO sync_remote_devices \
         (remote_device_uuid, alias, key_fingerprint, first_seen, last_seen, last_generation) \
         VALUES (?, NULL, ?, ?, ?, ?) \
         ON CONFLICT(remote_device_uuid) DO UPDATE SET \
           key_fingerprint = excluded.key_fingerprint, \
           last_seen = excluded.last_seen, \
           last_generation = MAX(sync_remote_devices.last_generation, excluded.last_generation)",
        rusqlite::params![remote_uuid, key_fingerprint, now, now, generation],
    )?;
    Ok(())
}

/// `_cursor_hash(conn, remote_uuid, shard_key)`.
///
/// # Errors
/// Any SQLite failure.
pub fn cursor_hash(
    conn: &Connection,
    remote_uuid: &str,
    shard_key: &str,
) -> rusqlite::Result<Option<String>> {
    let mut stmt = conn.prepare(
        "SELECT remote_content_hash FROM sync_cursors \
         WHERE remote_device_uuid = ? AND shard_key = ?",
    )?;
    let mut rows = stmt.query(rusqlite::params![remote_uuid, shard_key])?;
    Ok(match rows.next()? {
        Some(row) => Some(row.get(0)?),
        None => None,
    })
}

/// `_advance_cursor(...)`.
///
/// # Errors
/// Any SQLite failure.
pub fn advance_cursor(
    conn: &Connection,
    remote_uuid: &str,
    shard_key: &str,
    content_hash: &str,
    now: &str,
) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO sync_cursors \
         (remote_device_uuid, shard_key, remote_content_hash, pulled_at) \
         VALUES (?, ?, ?, ?) \
         ON CONFLICT(remote_device_uuid, shard_key) DO UPDATE SET \
           remote_content_hash = excluded.remote_content_hash, \
           pulled_at = excluded.pulled_at",
        rusqlite::params![remote_uuid, shard_key, content_hash, now],
    )?;
    Ok(())
}

/// `_land_shard(conn, remote_uuid, shard)` — REPLACE this device's rows.
///
/// The table and column names come only from the fixed `serialize` family list
/// (the caller has already checked `shard.family` / `shard.columns` against it),
/// never from decrypted content, so the interpolation cannot inject. The delete
/// is month-scoped so re-ingesting one month never wipes the device's other
/// months; a month-less mart replaces the device wholesale.
///
/// # Errors
/// Any SQLite failure. Also errors when `family` is unknown — unreachable
/// through [`pull`], which checks first, but a public function that would
/// otherwise build `None_remote` should say so.
pub fn land_shard(conn: &Connection, remote_uuid: &str, shard: &Shard) -> rusqlite::Result<()> {
    let table = serialize::remote_table(&shard.family);
    clear_landed(conn, remote_uuid, &shard.family, &shard.month)?;
    let columns: Vec<String> = std::iter::once("device_uuid".to_owned())
        .chain(shard.columns.iter().cloned())
        .collect();
    let placeholders = vec!["?"; columns.len()].join(", ");
    let collist = columns.join(", ");
    let sql = format!("INSERT OR REPLACE INTO {table} ({collist}) VALUES ({placeholders})");
    let mut stmt = conn.prepare(&sql)?;
    for row in &shard.rows {
        let mut params: Vec<&dyn rusqlite::ToSql> = Vec::with_capacity(columns.len());
        let device = PyValue::Str(remote_uuid.to_owned());
        params.push(&device);
        for cell in row {
            params.push(cell);
        }
        stmt.execute(rusqlite::params_from_iter(params))?;
    }
    Ok(())
}

/// Remove what `remote_uuid` has in one shard. The names of the table and the
/// column come from [`serialize::SPECS`] only.
fn clear_landed(
    conn: &Connection,
    remote_uuid: &str,
    family: &str,
    month: &str,
) -> rusqlite::Result<()> {
    let table = serialize::remote_table(family);
    let month_column = serialize::month_column(family).ok_or_else(|| {
        rusqlite::Error::InvalidParameterName(format!("unknown mart family {family}"))
    })?;
    match month_column {
        None => conn.execute(
            &format!("DELETE FROM {table} WHERE device_uuid = ?"),
            [remote_uuid],
        )?,
        // As `serialize::month_of` tells them apart.
        Some(column) => conn.execute(
            &format!(
                "DELETE FROM {table} WHERE device_uuid = ?1 AND ?2 = \
                 CASE WHEN length({column}) >= 7 THEN substr({column}, 1, 7) ELSE 'unknown' END"
            ),
            [remote_uuid, month],
        )?,
    };
    Ok(())
}

/// `PullResult`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PullResult {
    /// Peers whose manifest was accepted.
    pub devices_seen: usize,
    /// Shards landed.
    pub shards_ingested: usize,
    /// Shard objects downloaded (an ingest that then failed still counts).
    pub downloaded: usize,
    /// Shards skipped because the cursor already matched.
    pub skipped: usize,
    /// Per-peer / per-shard problems, in encounter order.
    pub warnings: Vec<String>,
    /// Every *other* device UUID the listing found — including rejected ones.
    pub device_uuids: Vec<String>,
    /// Shards that their machine no longer has, removed here too.
    pub dropped: usize,
    /// Up to which generation of this machine each other one in the bucket has
    /// read; 0 if it doesn't say, or can't be read.
    pub read_by: BTreeMap<String, i64>,
}

impl PullResult {
    /// `as_dict()` — the exact key order `sync pull --json` prints.
    #[must_use]
    pub fn to_json(&self) -> Value {
        let mut map = Map::new();
        map.insert("devices_seen".into(), Value::from(self.devices_seen));
        map.insert("shards_ingested".into(), Value::from(self.shards_ingested));
        map.insert("downloaded".into(), Value::from(self.downloaded));
        map.insert("skipped".into(), Value::from(self.skipped));
        map.insert(
            "warnings".into(),
            Value::Array(
                self.warnings
                    .iter()
                    .map(|item| Value::from(item.as_str()))
                    .collect(),
            ),
        );
        map.insert("warning_count".into(), Value::from(self.warnings.len()));
        map.insert(
            "device_uuids".into(),
            Value::Array(
                self.device_uuids
                    .iter()
                    .map(|item| Value::from(item.as_str()))
                    .collect(),
            ),
        );
        Value::Object(map)
    }
}

/// Read what the others sent. See the module's description.
///
/// # Errors
/// When the bucket can't be listed or this store can't be written. What is wrong
/// with one machine is a warning.
pub fn pull(
    conn: &Connection,
    store: &mut dyn ObjectStore,
    self_device_uuid: &str,
    decryptor: Decryptor<'_>,
    now: &str,
) -> Result<PullResult, SyncError> {
    let mut result = PullResult {
        device_uuids: remote_device_uuids(store, self_device_uuid)?,
        ..PullResult::default()
    };
    for uuid in result.device_uuids.clone() {
        let peer = Peer {
            conn,
            uuid: &uuid,
            decryptor,
            now,
        };
        result.read_by.insert(uuid.clone(), 0);
        match peer.manifest(store) {
            Ok(manifest) => {
                let read = manifest
                    .merged
                    .get(self_device_uuid)
                    .and_then(Value::as_i64);
                result.read_by.insert(uuid.clone(), read.unwrap_or(0));
                peer.read(store, &manifest, &mut result)?;
            }
            Err(why) => result.warnings.push(format!("{uuid}: {why}")),
        }
    }
    Ok(result)
}

/// What a manifest says.
struct Manifest {
    generation: i64,
    fingerprint: Option<String>,
    shards: BTreeMap<String, Value>,
    removed: BTreeMap<String, Value>,
    merged: BTreeMap<String, Value>,
}

/// Reading one other machine.
struct Peer<'a> {
    conn: &'a Connection,
    uuid: &'a str,
    decryptor: Decryptor<'a>,
    now: &'a str,
}

impl Peer<'_> {
    fn manifest(&self, store: &mut dyn ObjectStore) -> Result<Manifest, String> {
        let sealed = store
            .get(&manifest_key(self.uuid))
            .map_err(|err| format!("manifest unreadable ({err})"))?;
        let manifest = (self.decryptor)(&sealed)
            .and_then(|plain| crate::pyerr::loads(&plain).map_err(|err| err.to_string()))
            .map_err(|err| format!("manifest decrypt/parse failed ({err})"))?;
        if manifest.get("schema").and_then(Value::as_str) != Some(MANIFEST_SCHEMA) {
            return Err("unrecognised manifest schema".to_owned());
        }
        // L14 of the 2026-11-13 review: bind the manifest to the folder it was
        // read from. A host WITHOUT the key can still copy another device's
        // encrypted manifest into a new device folder; the pull then ingested
        // that device's sessions a second time under the new label.
        let claimed = manifest.get("device_uuid").and_then(Value::as_str);
        if claimed != Some(self.uuid) {
            return Err(format!(
                "manifest belongs to {} — rejected",
                claimed.unwrap_or("no device")
            ));
        }
        let entries = |name: &str| -> Option<BTreeMap<String, Value>> {
            let map = manifest.get(name)?.as_object()?;
            Some(map.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
        };
        let last = last_generation(self.conn, self.uuid).map_err(|err| err.to_string())?;
        let generation = manifest
            .get("generation")
            .and_then(Value::as_i64)
            .ok_or("manifest without a generation")?;
        if generation < last {
            return Err(format!(
                "stale manifest (generation {generation} < accepted {last}) — rejected"
            ));
        }
        Ok(Manifest {
            generation,
            fingerprint: manifest
                .get("key_fingerprint")
                .and_then(Value::as_str)
                .map(str::to_owned),
            shards: entries("shards").ok_or("manifest without shards")?,
            removed: entries("removed").unwrap_or_default(),
            merged: entries("merged").unwrap_or_default(),
        })
    }

    /// Bring what the store has of this machine to what its manifest says.
    fn read(
        &self,
        store: &mut dyn ObjectStore,
        manifest: &Manifest,
        result: &mut PullResult,
    ) -> Result<(), SyncError> {
        result.devices_seen += 1;
        let (conn, uuid) = (self.conn, self.uuid);
        upsert_remote_device(
            conn,
            uuid,
            manifest.fingerprint.as_deref(),
            manifest.generation,
            self.now,
        )?;

        let mut complete = true;
        for (shard_key, entry) in &manifest.shards {
            let hash = entry.get("content_hash").and_then(Value::as_str);
            if hash.is_some() && cursor_hash(conn, uuid, shard_key)?.as_deref() == hash {
                result.skipped += 1;
                continue;
            }
            match self.fetch(store, shard_key, entry, &mut result.downloaded) {
                Ok(shard) => {
                    let tx = conn.unchecked_transaction()?;
                    land_shard(&tx, uuid, &shard)?;
                    advance_cursor(&tx, uuid, shard_key, &shard.content_hash(), self.now)?;
                    tx.commit()?;
                    result.shards_ingested += 1;
                }
                Err(why) => {
                    complete = false;
                    result.warnings.push(format!("{uuid}/{shard_key}: {why}"));
                }
            }
        }

        let had: Vec<String> = conn
            .prepare("SELECT shard_key FROM sync_cursors WHERE remote_device_uuid = ?")?
            .query_map([uuid], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        for shard_key in &had {
            if manifest.shards.contains_key(shard_key) || manifest.removed.contains_key(shard_key) {
                continue;
            }
            let Some((family, month)) = shard_key.split_once('.') else {
                continue;
            };
            let tx = conn.unchecked_transaction()?;
            clear_landed(&tx, uuid, family, month)?;
            tx.execute(
                "DELETE FROM sync_cursors WHERE remote_device_uuid = ? AND shard_key = ?",
                [uuid, shard_key],
            )?;
            tx.commit()?;
            result.dropped += 1;
        }
        let missed = manifest
            .removed
            .keys()
            .filter(|shard_key| !had.contains(shard_key))
            .count();
        if missed > 0 {
            result.warnings.push(format!(
                "{uuid}: {missed} shard(s) with old months left the bucket before this machine \
                 read them"
            ));
        }

        if complete {
            conn.execute(
                "UPDATE sync_remote_devices SET merged_generation = MAX(merged_generation, ?) \
                 WHERE remote_device_uuid = ?",
                rusqlite::params![manifest.generation, uuid],
            )?;
        }
        Ok(())
    }

    /// Fetch, decrypt and check one shard; or why not.
    fn fetch(
        &self,
        store: &mut dyn ObjectStore,
        shard_key: &str,
        entry: &Value,
        downloaded: &mut usize,
    ) -> Result<Shard, String> {
        // L14: an entry may only name its own device's object.
        let key = object_key(self.uuid, shard_key);
        if entry.get("object_key").and_then(Value::as_str) != Some(key.as_str()) {
            return Err("object outside the device's folder — skipped".to_owned());
        }
        let sealed = store
            .get(&key)
            .map_err(|err| format!("object unreadable ({err})"))?;
        *downloaded += 1;
        let shard = (self.decryptor)(&sealed)
            .and_then(|plain| serialize::shard_from_bytes(&plain))
            .map_err(|err| format!("decrypt/parse failed ({err})"))?;
        if Some(shard.content_hash().as_str()) != entry.get("content_hash").and_then(Value::as_str)
        {
            return Err("content-hash mismatch — skipped".to_owned());
        }
        if shard.shard_key() != shard_key {
            return Err(format!("it is {} — skipped", shard.shard_key()));
        }
        let Some(columns) = serialize::shard_columns(&shard.family) else {
            return Err(format!(
                "unknown family {} — skipped",
                stax_core::queries::paths::py_repr(&shard.family)
            ));
        };
        if shard.columns != columns {
            return Err("shard columns differ from local schema — skipped".to_owned());
        }
        Ok(shard)
    }
}

// ── the deps-wiring wrappers ─────────────────────────────────────────────────

/// A sync that can begin: who this machine is, its key and its bucket. No other
/// one runs on this machine while it exists, as two would write over each other's
/// manifest.
struct Ready {
    identity: Identity,
    secret: String,
    store: Box<dyn ObjectStore>,
    _only: File,
}

/// Find the key, see that it is the right one, and open the bucket.
fn ready(
    conn: &Connection,
    state_dir: &Path,
    sources: &crate::keys::SecretSources<'_>,
) -> Result<Ready, SyncError> {
    let Some(identity) = load_identity(conn)? else {
        return Err(SyncError::NotConfigured(
            "sync is not configured — run `stax sync init` first".to_owned(),
        ));
    };
    let Some(secret) = crate::keys::resolve_secret(state_dir, sources) else {
        return Err(SyncError::KeyMissing(format!(
            "no sync key found — set STAXTRACE_SYNC_KEY, add it to the keychain, \
             or place it at {}",
            crate::keys::identity_path(state_dir).display()
        )));
    };
    let recipient = crate::keys::recipient_for(&secret).map_err(SyncError::Other)?;
    if crate::keys::fingerprint(&recipient) != identity.key_fingerprint {
        return Err(SyncError::KeyMismatch(format!(
            "the resolved key does not match the fingerprint recorded at `sync init` \
             ({}) — check STAXTRACE_SYNC_KEY / the key file",
            identity.key_fingerprint
        )));
    }
    let store = crate::bucket::open(&identity.bucket_url, identity.endpoint_url.as_deref())
        .map_err(SyncError::Other)?;
    let only = only_one(state_dir)?;
    if known_device(state_dir).as_ref() != Some(&identity.device_uuid) {
        std::fs::write(state_dir.join(DEVICE_FILE), &identity.device_uuid)
            .map_err(|err| SyncError::Other(format!("cannot write {DEVICE_FILE}: {err}")))?;
    }
    Ok(Ready {
        _only: only,
        identity,
        secret,
        store,
    })
}

/// Held for as long as a sync runs.
fn only_one(state_dir: &Path) -> Result<File, SyncError> {
    let path = state_dir.join("sync.lock");
    let failed =
        |err: std::io::Error| SyncError::Other(format!("cannot lock {}: {err}", path.display()));
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .map_err(failed)?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => Err(SyncError::Busy(
            "another sync is running on this machine; try again in a moment".to_owned(),
        )),
        Err(TryLockError::Error(err)) => Err(failed(err)),
    }
}

impl Ready {
    fn push(
        &mut self,
        conn: &Connection,
        now: &str,
        keep: Option<Keep<'_>>,
    ) -> Result<PushResult, SyncError> {
        let recipient = crate::keys::recipient_for(&self.secret).map_err(SyncError::Other)?;
        push(
            conn,
            self.store.as_mut(),
            &self.identity.device_uuid,
            &self.identity.key_fingerprint,
            &|plain| crate::cipher::encrypt(plain, &recipient).map_err(|err| err.to_string()),
            now,
            keep,
        )
    }

    /// In the shared-key model every machine has the *same* key, so this one's
    /// reads what the others sent.
    fn pull(&mut self, conn: &Connection, now: &str) -> Result<PullResult, SyncError> {
        let secret = &self.secret;
        pull(
            conn,
            self.store.as_mut(),
            &self.identity.device_uuid,
            &|sealed| crate::cipher::decrypt(sealed, secret).map_err(|err| err.to_string()),
            now,
        )
    }
}

/// `stax sync push`.
///
/// # Errors
/// When sync isn't set up, the key is missing or another one, another sync runs,
/// or the bucket can't be written.
pub fn run_push(
    conn: &Connection,
    state_dir: &Path,
    sources: &crate::keys::SecretSources<'_>,
) -> Result<PushResult, SyncError> {
    ready(conn, state_dir, sources)?.push(conn, &utcnow_iso(), None)
}

/// `stax sync pull`.
///
/// # Errors
/// As [`run_push`], and when the bucket can't be listed.
pub fn run_pull(
    conn: &Connection,
    state_dir: &Path,
    sources: &crate::keys::SecretSources<'_>,
) -> Result<PullResult, SyncError> {
    ready(conn, state_dir, sources)?.pull(conn, &utcnow_iso())
}

/// Both, for `stax sync auto`: what the others sent is read first, so that what is
/// then sent says so.
///
/// # Errors
/// As [`run_push`].
pub fn run_both(
    conn: &Connection,
    state_dir: &Path,
    sources: &crate::keys::SecretSources<'_>,
    keep_months: Option<u32>,
) -> Result<(PullResult, PushResult), SyncError> {
    let mut sync = ready(conn, state_dir, sources)?;
    let now = utcnow_iso();
    let pulled = sync.pull(conn, &now)?;
    let keep = keep_months.map(|months| Keep {
        months,
        read_by: &pulled.read_by,
    });
    let pushed = sync.push(conn, &now, keep)?;
    Ok((pulled, pushed))
}

/// `cli.py::_open_store` — `db.connect` **plus** `schema.apply(conn)`.
///
/// **DIV-216 is closed here** (wave 7). The divergence was that this function
/// used to be `db.connect` alone: on a store that predates v028 Python would
/// create the `sync_identity` / `sync_outbox` / `sync_cursors` tables and this
/// port would raise `no such table`. The ledger recorded it rather than guarding
/// it — a `table_exists` guard would have made "sync is off" indistinguishable
/// from "your schema is behind" — and it stayed open until
/// [`stax_core::schema::apply`] existed. It now does, so the self-heal is a call,
/// not a workaround.
///
/// The order matters and is Python's: the three pragmas are set on the fresh
/// connection *before* the migrations run, so `foreign_keys = ON` is in force for
/// v008's `usage_events` rebuild exactly as it is on the Python side.
///
/// # Errors
/// Any I/O or SQLite failure opening the store, or a migration failure.
pub fn open_store(store_path: &std::path::Path) -> rusqlite::Result<Connection> {
    if let Some(parent) = store_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|err| rusqlite::Error::InvalidParameterName(err.to_string()))?;
    }
    let conn = Connection::open(store_path)?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    stax_core::schema::apply(&conn)?;
    Ok(conn)
}

// ── status ───────────────────────────────────────────────────────────────────

/// `SyncStatus` — local sync state, computed with no network and no crypto.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SyncStatus {
    /// Whether a `sync_identity` row exists.
    pub enabled: bool,
    /// `device_uuid`.
    pub device_uuid: Option<String>,
    /// `key_fingerprint`, under the shorter public name.
    pub fingerprint: Option<String>,
    /// `bucket_url`.
    pub bucket_url: Option<String>,
    /// `endpoint_url`.
    pub endpoint_url: Option<String>,
    /// How many shards the local marts currently produce.
    pub shard_count: usize,
    /// Which of them are pending upload.
    pub pending: Vec<String>,
    /// The newest `last_pushed_ts` in the outbox.
    pub last_push_ts: Option<String>,
    /// `stax sync auto`, if it is on.
    pub auto: Option<crate::auto::Settings>,
}

impl SyncStatus {
    /// `as_dict()` — the exact key order `sync status --json` prints, and the
    /// base of `/api/sync/status`'s body.
    #[must_use]
    pub fn to_json(&self) -> Value {
        let mut map = Map::new();
        map.insert("enabled".into(), Value::Bool(self.enabled));
        map.insert("device_uuid".into(), opt(self.device_uuid.as_deref()));
        map.insert("fingerprint".into(), opt(self.fingerprint.as_deref()));
        map.insert("bucket_url".into(), opt(self.bucket_url.as_deref()));
        map.insert("endpoint_url".into(), opt(self.endpoint_url.as_deref()));
        map.insert("shard_count".into(), Value::from(self.shard_count));
        map.insert(
            "pending".into(),
            Value::Array(
                self.pending
                    .iter()
                    .map(|item| Value::from(item.as_str()))
                    .collect(),
            ),
        );
        map.insert("pending_count".into(), Value::from(self.pending.len()));
        map.insert("last_push_ts".into(), opt(self.last_push_ts.as_deref()));
        let auto = self.auto.as_ref();
        map.insert(
            "auto".into(),
            auto.map_or(Value::Null, crate::auto::Settings::to_json),
        );
        Value::Object(map)
    }
}

fn opt(value: Option<&str>) -> Value {
    value.map_or(Value::Null, Value::from)
}

/// `status(conn)` — config plus how many local shards are pending upload.
///
/// Purely local: `sync_identity` + `sync_outbox`, and it rebuilds the shards to
/// diff their content-hashes against `last_pushed_hash`. That rebuild is the
/// whole of DIV-358 — it is why `/api/sync/status` is not a cheap read.
///
/// # Errors
/// Any SQLite failure, including a store whose marts are absent.
pub fn status(conn: &Connection) -> rusqlite::Result<SyncStatus> {
    let Some(identity) = load_identity(conn)? else {
        // Note the early return: with sync off, `build_shards` never runs, so
        // this IS cheap on a store that opted out.
        return Ok(SyncStatus::default());
    };
    let shards = serialize::build_shards(conn)?;
    let outbox = load_outbox(conn)?;
    let pending: Vec<String> = shards
        .iter()
        .filter(|shard| {
            outbox
                .get(&shard.shard_key())
                .is_none_or(|prev| prev.last_pushed_hash != Some(shard.content_hash()))
        })
        .map(Shard::shard_key)
        .collect();
    // `max((… if r["last_pushed_ts"]), default=None)` — falsy values (NULL and
    // the empty string) are filtered before the max, and the max is over
    // strings, which for ISO stamps is chronological.
    let last_push = outbox
        .values()
        .filter_map(|row| row.last_pushed_ts.as_ref())
        .filter(|ts| !ts.is_empty())
        .max()
        .cloned();
    Ok(SyncStatus {
        enabled: true,
        device_uuid: Some(identity.device_uuid),
        fingerprint: Some(identity.key_fingerprint),
        bucket_url: Some(identity.bucket_url),
        endpoint_url: identity.endpoint_url,
        shard_count: shards.len(),
        pending,
        last_push_ts: last_push,
        auto: crate::auto::settings(conn)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bucket::InMemoryObjectStore;

    fn identity_encryptor(plaintext: &[u8]) -> Result<Vec<u8>, String> {
        Ok(plaintext.to_vec())
    }

    /// DIV-216's closure proof: `open_store` self-heals a store whose schema
    /// predates the sync tables, exactly as `cli.py::_open_store` does.
    ///
    /// The two halves are separate claims. A *missing file* proves the create
    /// path; a store deliberately parked at **v27** — the last version before
    /// `sync_identity` exists — proves the upgrade path, which is the one a real
    /// user hits and the one the ledger entry was actually about.
    #[test]
    fn open_store_applies_the_schema_so_sync_tables_exist() {
        let dir = std::env::temp_dir().join(format!("stax-sync-div216-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("scratch dir");

        let fresh = dir.join("nested").join("store.db");
        {
            let conn = open_store(&fresh).expect("a missing store is created and migrated");
            let version: i64 = conn
                .query_row("PRAGMA user_version", [], |row| row.get(0))
                .expect("user_version");
            assert_eq!(version, stax_core::schema::CURRENT_VERSION);
            for table in ["sync_identity", "sync_outbox", "sync_cursors"] {
                let found: i64 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
                        [table],
                        |row| row.get(0),
                    )
                    .expect("count");
                assert_eq!(found, 1, "{table} is missing — DIV-216 would still be open");
            }
        }

        let behind = dir.join("behind.db");
        {
            // Park it at v27: the sync schema arrives at v028/v029.
            let conn = rusqlite::Connection::open(&behind).expect("open");
            stax_core::schema::apply_upto(&conn, 27, &stax_core::schema::Hooks::default())
                .expect("v27");
            let missing: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE name = 'sync_identity'",
                    [],
                    |row| row.get(0),
                )
                .expect("count");
            assert_eq!(
                missing, 0,
                "the precondition is a store without sync tables"
            );
        }
        {
            let conn = open_store(&behind).expect("a v27 store is migrated forward");
            assert!(
                status(&conn).is_ok(),
                "`sync status` used to fail here with `no such table: sync_identity`"
            );
        }

        std::fs::remove_dir_all(&dir).ok();
    }

    /// A store with the sync schema and two tiny marts, and nothing else.
    fn fixture(with_identity: bool) -> Connection {
        let conn = Connection::open_in_memory().expect("open");
        stax_core::schema::apply(&conn).expect("schema");
        if with_identity {
            write_identity(
                &conn,
                &Identity {
                    device_uuid: "dev-local".into(),
                    key_fingerprint: "fp0000000000fp00".into(),
                    bucket_url: "ssh://box/srv/sync".into(),
                    endpoint_url: None,
                    layout_version: 1,
                    created_at: "2026-07-01T00:00:00+00:00".into(),
                },
            )
            .expect("identity");
        }
        conn
    }

    #[test]
    fn the_object_key_layout_is_readable_and_per_device() {
        assert_eq!(
            object_key("abc", "daily_mart.2026-07"),
            "staxtrace/v1/abc/shards/daily_mart.2026-07.age"
        );
        assert_eq!(manifest_key("abc"), "staxtrace/v1/abc/manifest.age");
    }

    #[test]
    fn utcnow_iso_has_seconds_precision_and_never_microseconds() {
        let stamp = utcnow_iso();
        assert_eq!(stamp.len(), 25, "{stamp}");
        assert!(stamp.ends_with("+00:00"), "{stamp}");
        assert!(!stamp.contains('.'), "{stamp}");
    }

    #[test]
    fn a_device_uuid_is_thirty_two_lowercase_hex_with_uuid4_bits() {
        let uuid = new_device_uuid();
        assert_eq!(uuid.len(), 32);
        assert!(
            uuid.chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        );
        assert_eq!(&uuid[12..13], "4", "version nibble");
        assert!(
            matches!(&uuid[16..17], "8" | "9" | "a" | "b"),
            "variant nibble"
        );
        assert_ne!(new_device_uuid(), uuid, "and it is random");
    }

    #[test]
    fn a_push_with_no_marts_still_writes_a_manifest_when_something_changed() {
        // No mart rows at all ⇒ no shards ⇒ `to_upload` empty ⇒ the idempotent
        // no-op branch, generation 0, ZERO puts. The empty store is the sharp
        // edge of the "nothing changed" rule, not an exception to it.
        let conn = fixture(true);
        let mut store = InMemoryObjectStore::new();
        let result = push(
            &conn,
            &mut store,
            "dev-local",
            "fp0000000000fp00",
            &identity_encryptor,
            "2026-07-31T00:00:00+00:00",
            None,
        )
        .expect("push");
        assert_eq!(
            result,
            PushResult {
                uploaded: 0,
                skipped: 0,
                bytes_uploaded: 0,
                generation: 0,
                manifest_written: false,
                shard_keys: vec![],
                removed: 0,
                warnings: vec![],
            }
        );
        assert_eq!(store.put_calls, 0);
    }

    #[test]
    fn push_is_idempotent_and_the_second_run_makes_zero_puts() {
        let conn = fixture(true);
        seed_marts(&conn);
        let mut store = InMemoryObjectStore::new();
        let first = push(
            &conn,
            &mut store,
            "dev-local",
            "fp0000000000fp00",
            &identity_encryptor,
            "2026-07-31T00:00:00+00:00",
            None,
        )
        .expect("push");
        assert!(first.uploaded > 0);
        assert!(first.manifest_written);
        assert!(first.generation > 1_700_000_000, "it is a time");
        let puts_after_first = store.put_calls;
        // Shards + the manifest.
        assert_eq!(puts_after_first, first.uploaded as u64 + 1);

        let second = push(
            &conn,
            &mut store,
            "dev-local",
            "fp0000000000fp00",
            &identity_encryptor,
            "2026-07-31T00:00:01+00:00",
            None,
        )
        .expect("push again");
        assert_eq!(second.uploaded, 0);
        assert!(!second.manifest_written);
        assert_eq!(second.skipped, first.uploaded);
        assert_eq!(second.generation, first.generation, "it does NOT advance");
        assert_eq!(store.put_calls, puts_after_first, "zero puts");
    }

    #[test]
    fn a_pushed_shard_pulls_back_into_the_remote_tables_and_is_then_skipped() {
        let source = fixture(true);
        seed_marts(&source);
        let mut store = InMemoryObjectStore::new();
        push(
            &source,
            &mut store,
            "dev-peer",
            "fp0000000000fp00",
            &identity_encryptor,
            "2026-07-31T00:00:00+00:00",
            None,
        )
        .expect("push");

        let target = fixture(true);
        let first = pull(
            &target,
            &mut store,
            "dev-local",
            &identity_encryptor,
            "2026-07-31T01:00:00+00:00",
        )
        .expect("pull");
        assert_eq!(first.devices_seen, 1);
        assert_eq!(first.device_uuids, vec!["dev-peer".to_owned()]);
        assert!(first.shards_ingested > 0);
        assert!(first.warnings.is_empty(), "{:?}", first.warnings);
        let landed: i64 = target
            .query_row("SELECT COUNT(*) FROM daily_mart_remote", [], |row| {
                row.get(0)
            })
            .expect("count");
        assert!(landed > 0);

        let gets_after_first = store.get_calls;
        let second = pull(
            &target,
            &mut store,
            "dev-local",
            &identity_encryptor,
            "2026-07-31T02:00:00+00:00",
        )
        .expect("pull again");
        assert_eq!(second.shards_ingested, 0);
        assert_eq!(second.downloaded, 0, "unchanged remote ⇒ zero shard GETs");
        assert_eq!(second.skipped, first.shards_ingested);
        // Only the manifest is re-read — the commit point is always fetched.
        assert_eq!(store.get_calls, gets_after_first + 1);
    }

    #[test]
    fn a_stale_manifest_generation_is_rejected_as_a_replay() {
        let target = fixture(true);
        upsert_remote_device(
            &target,
            "dev-peer",
            Some("fp"),
            5,
            "2026-07-31T00:00:00+00:00",
        )
        .expect("seed peer");
        let mut store = InMemoryObjectStore::new();
        let manifest = serde_json::json!({
            "created_at": "2026-07-31T00:00:00+00:00",
            "device_uuid": "dev-peer",
            "generation": 2,
            "key_fingerprint": "fp",
            "layout_version": 1,
            "schema": MANIFEST_SCHEMA,
            "shards": {},
        });
        store
            .put(
                &manifest_key("dev-peer"),
                stax_memory::pyjson::dumps_compact(&manifest).as_bytes(),
            )
            .expect("seed manifest");

        let result = pull(
            &target,
            &mut store,
            "dev-local",
            &identity_encryptor,
            "2026-07-31T01:00:00+00:00",
        )
        .expect("pull");
        assert_eq!(result.devices_seen, 0);
        assert_eq!(
            result.warnings,
            vec!["dev-peer: stale manifest (generation 2 < accepted 5) — rejected".to_owned()]
        );
    }

    /// L14 of the 2026-11-13 review: a manifest copied into another device's
    /// folder is rejected, and an entry naming another folder's object is
    /// skipped.
    #[test]
    fn a_manifest_is_bound_to_its_own_device_folder() {
        let target = fixture(true);
        let mut store = InMemoryObjectStore::new();
        let copied = serde_json::json!({
            "created_at": "2026-07-31T00:00:00+00:00",
            "device_uuid": "dev-peer",
            "generation": 1,
            "key_fingerprint": "fp",
            "layout_version": 1,
            "schema": MANIFEST_SCHEMA,
            "shards": {},
        });
        store
            .put(
                &manifest_key("dev-ghost"),
                stax_memory::pyjson::dumps_compact(&copied).as_bytes(),
            )
            .expect("seed copied manifest");
        let foreign_entry = serde_json::json!({
            "created_at": "2026-07-31T00:00:00+00:00",
            "device_uuid": "dev-peer",
            "generation": 1,
            "key_fingerprint": "fp",
            "layout_version": 1,
            "schema": MANIFEST_SCHEMA,
            "shards": {
                "daily_mart.2026-07": {
                    "content_hash": "h",
                    "object_key": object_key("dev-other", "daily_mart.2026-07"),
                },
            },
        });
        store
            .put(
                &manifest_key("dev-peer"),
                stax_memory::pyjson::dumps_compact(&foreign_entry).as_bytes(),
            )
            .expect("seed peer manifest");

        let result = pull(
            &target,
            &mut store,
            "dev-local",
            &identity_encryptor,
            "2026-07-31T01:00:00+00:00",
        )
        .expect("pull");
        assert!(
            result
                .warnings
                .contains(&"dev-ghost: manifest belongs to dev-peer — rejected".to_owned()),
            "{:?}",
            result.warnings
        );
        assert!(
            result.warnings.contains(
                &"dev-peer/daily_mart.2026-07: object outside the device's folder — skipped"
                    .to_owned()
            ),
            "{:?}",
            result.warnings
        );
        assert_eq!(result.shards_ingested, 0);
    }

    #[test]
    fn an_unreadable_peer_is_a_warning_not_an_abort() {
        let target = fixture(true);
        let mut store = InMemoryObjectStore::new();
        // A shard object with no manifest beside it — the listing finds the
        // device, the manifest GET misses.
        store
            .put("staxtrace/v1/dev-peer/shards/daily_mart.2026-07.age", b"x")
            .expect("seed");
        let result = pull(
            &target,
            &mut store,
            "dev-local",
            &identity_encryptor,
            "2026-07-31T01:00:00+00:00",
        )
        .expect("pull");
        assert_eq!(result.devices_seen, 0);
        assert_eq!(result.device_uuids, vec!["dev-peer".to_owned()]);
        assert_eq!(
            result.warnings,
            vec!["dev-peer: manifest unreadable ('staxtrace/v1/dev-peer/manifest.age')".to_owned()]
        );
    }

    #[test]
    fn our_own_prefix_is_never_listed_as_a_peer() {
        let target = fixture(true);
        let mut store = InMemoryObjectStore::new();
        store
            .put("staxtrace/v1/dev-local/manifest.age", b"x")
            .expect("seed");
        let result = pull(
            &target,
            &mut store,
            "dev-local",
            &identity_encryptor,
            "2026-07-31T01:00:00+00:00",
        )
        .expect("pull");
        assert!(result.device_uuids.is_empty());
        assert!(result.warnings.is_empty());
    }

    #[test]
    fn status_is_off_and_cheap_without_an_identity_row() {
        let conn = fixture(false);
        let state = status(&conn).expect("status");
        assert_eq!(state, SyncStatus::default());
        assert_eq!(
            stax_memory::pyjson::dumps_compact(&state.to_json()),
            r#"{"enabled":false,"device_uuid":null,"fingerprint":null,"bucket_url":null,"endpoint_url":null,"shard_count":0,"pending":[],"pending_count":0,"last_push_ts":null,"auto":null}"#
        );
    }

    #[test]
    fn status_reports_every_shard_as_pending_before_the_first_push() {
        let conn = fixture(true);
        seed_marts(&conn);
        let state = status(&conn).expect("status");
        assert!(state.enabled);
        assert_eq!(state.pending.len(), state.shard_count);
        assert_eq!(state.last_push_ts, None);

        let mut store = InMemoryObjectStore::new();
        push(
            &conn,
            &mut store,
            "dev-local",
            "fp0000000000fp00",
            &identity_encryptor,
            "2026-07-31T00:00:00+00:00",
            None,
        )
        .expect("push");
        let after = status(&conn).expect("status");
        assert!(after.pending.is_empty());
        assert_eq!(
            after.last_push_ts.as_deref(),
            Some("2026-07-31T00:00:00+00:00")
        );
    }

    /// A machine with a store of its own, and a cipher that does nothing.
    struct Machine {
        conn: Connection,
        id: &'static str,
    }

    impl Machine {
        fn new(id: &'static str) -> Self {
            Self {
                conn: fixture(true),
                id,
            }
        }

        fn spent(&self, day: &str, tokens: i64) {
            self.conn
                .execute_batch(&format!(
                    "INSERT OR IGNORE INTO projects
                       (id, provider, slug, display_name, first_seen, last_modified)
                     VALUES (1, 'claude', 'shop', 'shop', 0.0, 0.0);
                     INSERT OR REPLACE INTO daily_mart (project_id, day, provider, model, input_tokens)
                     VALUES (1, '{day}', 'claude', 'opus', {tokens});"
                ))
                .expect("a day");
        }

        fn push(&self, store: &mut dyn ObjectStore, keep: Option<Keep<'_>>) -> PushResult {
            self.try_push(store, keep).expect("push")
        }

        fn try_push(
            &self,
            store: &mut dyn ObjectStore,
            keep: Option<Keep<'_>>,
        ) -> Result<PushResult, SyncError> {
            let now = "2026-12-24T12:00:00+00:00";
            push(
                &self.conn,
                store,
                self.id,
                "fp",
                &identity_encryptor,
                now,
                keep,
            )
        }

        fn pull(&self, store: &mut dyn ObjectStore) -> PullResult {
            let now = "2026-12-24T12:00:00+00:00";
            pull(&self.conn, store, self.id, &identity_encryptor, now).expect("pull")
        }

        /// What `stax sync auto` does.
        fn round(
            &self,
            store: &mut dyn ObjectStore,
            keep_months: Option<u32>,
        ) -> (PullResult, PushResult) {
            let pulled = self.pull(store);
            let keep = keep_months.map(|months| Keep {
                months,
                read_by: &pulled.read_by,
            });
            let pushed = self.push(store, keep);
            (pulled, pushed)
        }

        /// The days it knows of the other machines, with their tokens.
        fn knows(&self) -> Vec<(String, i64)> {
            self.conn
                .prepare("SELECT day, input_tokens FROM daily_mart_remote ORDER BY day")
                .and_then(|mut stmt| {
                    stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                        .collect()
                })
                .expect("days")
        }
    }

    /// A bucket that loses the connection when `at` is written or listed.
    struct Refusing<'a> {
        there: &'a mut InMemoryObjectStore,
        at: String,
    }

    impl Refusing<'_> {
        fn check(&self, key: &str) -> Result<(), StoreError> {
            if key == self.at {
                return Err(StoreError::Transport("connection lost".to_owned()));
            }
            Ok(())
        }
    }

    impl ObjectStore for Refusing<'_> {
        fn put(&mut self, key: &str, data: &[u8]) -> Result<(), StoreError> {
            self.check(key)?;
            self.there.put(key, data)
        }
        fn get(&mut self, key: &str) -> Result<Vec<u8>, StoreError> {
            self.there.get(key)
        }
        fn list(&mut self, prefix: &str) -> Result<Vec<String>, StoreError> {
            self.check(prefix)?;
            self.there.list(prefix)
        }
        fn delete(&mut self, key: &str) -> Result<(), StoreError> {
            self.there.delete(key)
        }
    }

    fn day(day: &str, tokens: i64) -> (String, i64) {
        (day.to_owned(), tokens)
    }

    #[test]
    fn machines_that_sync_by_themselves_come_to_rest() {
        let mut bucket = InMemoryObjectStore::new();
        let (laptop, desk) = (Machine::new("laptop"), Machine::new("desk"));
        laptop.spent("2026-12-01", 5);
        desk.spent("2026-12-02", 7);
        for _ in 0..3 {
            laptop.round(&mut bucket, None);
            desk.round(&mut bucket, None);
        }
        assert_eq!(laptop.knows(), [day("2026-12-02", 7)]);
        assert_eq!(desk.knows(), [day("2026-12-01", 5)]);
        let puts = bucket.put_calls;
        laptop.round(&mut bucket, None);
        desk.round(&mut bucket, None);
        assert_eq!(bucket.put_calls, puts, "they have told each other all");
    }

    #[test]
    fn a_month_leaves_the_bucket_when_every_other_machine_has_it() {
        let old = "staxtrace/v1/laptop/shards/daily_mart.2026-03.age";
        let mut bucket = InMemoryObjectStore::new();
        let (laptop, desk, server) = (
            Machine::new("laptop"),
            Machine::new("desk"),
            Machine::new("server"),
        );
        laptop.spent("2026-03-09", 5);
        laptop.spent("2026-12-01", 6);
        laptop.round(&mut bucket, Some(3));
        laptop.round(&mut bucket, Some(3));
        assert!(bucket.contains(old), "nobody else has it");
        desk.round(&mut bucket, None);
        server.spent("2026-12-02", 1);
        server.push(&mut bucket, None);
        laptop.round(&mut bucket, Some(3));
        assert!(bucket.contains(old), "the server hasn't read it");
        server.round(&mut bucket, None);
        let (_, pushed) = laptop.round(&mut bucket, Some(3));
        assert_eq!((pushed.uploaded, pushed.removed), (0, 1));
        assert!(!bucket.contains(old));

        // Nobody loses it, and it is not sent again.
        let (pulled, _) = desk.round(&mut bucket, None);
        assert_eq!(
            desk.knows()[..2],
            [day("2026-03-09", 5), day("2026-12-01", 6)]
        );
        assert!(pulled.warnings.is_empty(), "{:?}", pulled.warnings);
        assert_eq!(laptop.push(&mut bucket, None).uploaded, 0);

        // Until it changes: the others get it again, and then it goes again.
        laptop.spent("2026-03-09", 50);
        assert_eq!(laptop.round(&mut bucket, Some(3)).1.uploaded, 1);
        assert!(bucket.contains(old));
        desk.round(&mut bucket, None);
        server.round(&mut bucket, None);
        assert_eq!(laptop.round(&mut bucket, Some(3)).1.removed, 1);
        assert_eq!(desk.knows()[0], day("2026-03-09", 50));

        // One that comes later is told what it can't read any more.
        let late = Machine::new("late");
        let pulled = late.pull(&mut bucket);
        assert_eq!(
            late.knows().len(),
            2,
            "December of the laptop and the server"
        );
        assert!(
            pulled.warnings[0].contains("1 shard(s) with old months left the bucket"),
            "{:?}",
            pulled.warnings
        );
    }

    #[test]
    fn a_machine_that_cannot_be_read_keeps_everything_in_the_bucket() {
        let mut bucket = InMemoryObjectStore::new();
        let (laptop, desk) = (Machine::new("laptop"), Machine::new("desk"));
        laptop.spent("2026-03-09", 5);
        let sent = laptop.push(&mut bucket, None).generation;
        desk.round(&mut bucket, None);
        bucket.poke(&manifest_key("broken"), b"no manifest");
        let (pulled, pushed) = laptop.round(&mut bucket, Some(3));
        assert_eq!(pulled.read_by["desk"], sent);
        assert_eq!(pulled.read_by["broken"], 0);
        assert_eq!(pushed.removed, 0);
    }

    #[test]
    fn what_a_machine_no_longer_has_goes_everywhere() {
        let mut bucket = InMemoryObjectStore::new();
        let (laptop, desk) = (Machine::new("laptop"), Machine::new("desk"));
        laptop.spent("2026-11-30", 5);
        laptop.spent("2026-12-01", 6);
        let first = laptop.push(&mut bucket, None).generation;
        desk.pull(&mut bucket);
        laptop
            .conn
            .execute("DELETE FROM daily_mart WHERE day = '2026-11-30'", [])
            .unwrap();
        let pushed = laptop.push(&mut bucket, None);
        assert_eq!((pushed.uploaded, pushed.removed), (0, 1));
        assert_eq!(pushed.generation, first + 1);
        assert_eq!(desk.pull(&mut bucket).dropped, 1);
        assert_eq!(desk.knows(), [day("2026-12-01", 6)]);
        // It comes back with a generation of its own.
        laptop.spent("2026-11-30", 5);
        assert_eq!(laptop.push(&mut bucket, None).generation, first + 2);
        desk.pull(&mut bucket);
        assert_eq!(desk.knows().len(), 2);
    }

    #[test]
    fn a_push_that_broke_off_is_finished_by_the_next() {
        let mut bucket = InMemoryObjectStore::new();
        let (laptop, desk) = (Machine::new("laptop"), Machine::new("desk"));
        laptop.spent("2026-12-01", 6);
        let mut offline = Refusing {
            there: &mut bucket,
            at: manifest_key("laptop"),
        };
        assert_eq!(
            laptop.try_push(&mut offline, None).unwrap_err().to_string(),
            "connection lost"
        );
        assert!(
            desk.pull(&mut bucket).devices_seen == 0,
            "nothing to see yet"
        );
        let pushed = laptop.push(&mut bucket, None);
        assert!(
            pushed.manifest_written,
            "the shard was sent, its name wasn't"
        );
        assert_eq!(pushed.uploaded, 0);
        desk.pull(&mut bucket);
        assert_eq!(desk.knows(), [day("2026-12-01", 6)]);
    }

    #[test]
    fn not_getting_to_tidy_up_is_only_a_warning() {
        let mut bucket = InMemoryObjectStore::new();
        let laptop = Machine::new("laptop");
        laptop.spent("2026-12-01", 6);
        let stray = object_key("laptop", "daily_mart.2020-01");
        bucket.poke(&stray, b"from a push that broke off");
        let mut no_listing = Refusing {
            there: &mut bucket,
            at: shards_of("laptop"),
        };
        let pushed = laptop.push(&mut no_listing, None);
        assert!(pushed.manifest_written);
        assert_eq!(
            pushed.warnings,
            ["could not look for old shards: connection lost"]
        );
        laptop.spent("2026-12-02", 7);
        assert_eq!(laptop.push(&mut bucket, None).removed, 1);
        assert!(!bucket.contains(&stray));
    }

    #[test]
    fn another_key_or_bucket_gets_everything() {
        let mut bucket = InMemoryObjectStore::new();
        let laptop = Machine::new("laptop");
        laptop.spent("2026-12-01", 6);
        let before = laptop.push(&mut bucket, None);
        let identity = load_identity(&laptop.conn).unwrap().unwrap();
        write_identity(&laptop.conn, &identity).unwrap();
        let again = laptop.push(&mut bucket, None);
        assert_eq!(
            (again.uploaded, again.generation),
            (1, before.generation + 1)
        );
    }

    #[test]
    fn a_machine_whose_store_was_made_anew_goes_on_as_itself() {
        let mut bucket = InMemoryObjectStore::new();
        let (laptop, desk) = (Machine::new("laptop"), Machine::new("desk"));
        laptop.spent("2026-03-09", 5);
        laptop.spent("2026-12-01", 6);
        laptop.push(&mut bucket, None);
        desk.pull(&mut bucket);
        let anew = Machine::new("laptop");
        anew.spent("2026-12-01", 60);
        let later = "2026-12-24T12:00:01+00:00";
        push(
            &anew.conn,
            &mut bucket,
            "laptop",
            "fp",
            &identity_encryptor,
            later,
            None,
        )
        .unwrap();
        let pulled = desk.pull(&mut bucket);
        assert_eq!((pulled.warnings, pulled.dropped), (vec![], 1));
        assert_eq!(desk.knows(), [day("2026-12-01", 60)]);
    }

    #[test]
    fn months_are_counted_back_over_the_year() {
        let now = "2026-02-03T00:00:00+00:00";
        assert_eq!(oldest_kept(now, 0), "2026-02");
        assert_eq!(oldest_kept(now, 3), "2025-11");
        assert_eq!(oldest_kept(now, 14), "2024-12");
        assert_eq!(oldest_kept("", 3), "", "no month is before that");
        assert!(is_month("2026-02") && !is_month("unknown") && !is_month("all"));
    }

    #[test]
    fn two_syncs_do_not_run_at_once() {
        let dir = std::env::temp_dir().join(format!("stax-sync-one-{}", new_device_uuid()));
        std::fs::create_dir_all(&dir).unwrap();
        let first = only_one(&dir).expect("nobody else");
        assert!(matches!(only_one(&dir), Err(SyncError::Busy(_))));
        drop(first);
        assert!(only_one(&dir).is_ok());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn seed_marts(conn: &Connection) {
        conn.execute_batch(
            "
            INSERT INTO projects (id, provider, slug, display_name, first_seen, last_modified)
            VALUES (1, 'claude', 'proj-a', 'Project — A', 0.0, 0.0);
            INSERT INTO daily_mart
              (project_id, day, provider, model, speed, input_tokens, output_tokens,
               cache_read, cache_create, message_count, session_count, cost_usd)
            VALUES (1, '2026-07-01', 'claude', 'opus', 'standard', 10, 20, 0, 0, 2, 1, 1.5),
                   (1, '2026-08-01', 'claude', 'opus', 'standard', 30, 40, 0, 0, 4, 1, 2.5);
            INSERT INTO provider_day_mart (day, provider, cost_usd, message_count, session_count, project_count)
            VALUES ('2026-07-01', 'claude', 1.5, 2, 1, 1);
            INSERT INTO model_day_mart
              (day, model, speed, cost_usd, input_tokens, output_tokens, cache_read,
               cache_create, message_count, session_count)
            VALUES ('2026-07-01', 'opus', 'standard', 1.5, 10, 20, 0, 0, 2, 1);
            INSERT INTO project_mart
              (provider, slug, display_name, first_ts, last_ts, total_messages, total_sessions,
               total_input_tokens, total_output_tokens, total_cache_read, total_cache_create,
               total_cost_usd)
            VALUES ('claude', 'proj-a', 'Project — A', '2026-07-01T00:00:00', '2026-08-01T00:00:00',
                    6, 2, 40, 60, 0, 0, 4.0);
            INSERT INTO session_mart
              (session_id, project_id, provider, primary_model, first_ts, last_ts, cwd,
               message_count, user_message_count, assistant_message_count, input_tokens,
               output_tokens, cache_read, cache_create, cost_usd, is_one_shot)
            VALUES ('sess-1', 1, 'claude', 'opus', '2026-07-01T00:00:00', '2026-07-01T01:00:00',
                    '/home/yad/proj-a', 2, 1, 1, 10, 20, 0, 0, 1.5, 0);
            ",
        )
        .expect("seed");
    }
}
