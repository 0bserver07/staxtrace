//! `stax sync`: the totals of several machines, added up.
//!
//! Off until `stax sync init`. What leaves the machine is encrypted here and goes
//! to a place of the user's: a folder they reach over ssh, or a bucket. The work
//! is in `stax-sync`; this is what a terminal says about it.

use std::io::IsTerminal as _;
use std::path::{Path, PathBuf};

use anyhow::Result;
use clap::{Args, Subcommand};
use stax_etl::ingest::lock;
use stax_sync::keys::{self, AgeIdentity, SecretSources};
use stax_sync::{auto, bucket, runner};

/// `stax sync` — the verb group.
#[derive(Debug, Args)]
pub struct SyncArgs {
    /// Which sync verb to run.
    #[command(subcommand)]
    pub verb: SyncVerb,
}

/// The `sync` subcommands.
#[derive(Debug, Subcommand)]
pub enum SyncVerb {
    /// Set up this machine: its key, and where the totals go
    Init(SyncInitArgs),
    /// Encrypt this machine's totals and send what changed
    Push,
    /// Read the totals that your other machines sent
    Pull(SyncJsonArgs),
    /// Do both every so often, while the dashboard runs
    Auto(SyncAutoArgs),
    /// What is set up, and what waits to be sent. Doesn't go online
    Status(SyncJsonArgs),
}

/// `sync init`'s flags.
#[derive(Debug, Args)]
pub struct SyncInitArgs {
    /// Where to sync: ssh://[user@]host[:port]/abs/path, a folder on a machine
    /// you can reach, or s3://bucket[/folder] with the `aws` program
    #[arg(long = "bucket", value_name = "BUCKET_URL")]
    pub bucket_url: String,
    /// The address of a storage service other than Amazon's, for s3://
    #[arg(long = "endpoint", value_name = "ENDPOINT_URL")]
    pub endpoint_url: Option<String>,
    /// The key of a machine that syncs already, to add this one to it: its key
    /// file, or - to read it from standard input
    #[arg(long, value_name = "FILE")]
    pub key: Option<PathBuf>,
    /// Replace this machine's key. What was encrypted with the old one can't be
    /// read without it, so save that first.
    #[arg(long, default_value_t = false)]
    pub force: bool,
}

/// `sync auto`'s flags.
#[derive(Debug, Args)]
pub struct SyncAutoArgs {
    /// Sync by itself from now on
    #[arg(long, conflicts_with = "disable")]
    pub enable: bool,
    /// Stop doing that
    #[arg(long)]
    pub disable: bool,
    /// How often
    #[arg(long, value_name = "MINUTES", default_value_t = 30, requires = "enable",
          value_parser = clap::value_parser!(u32).range(5..=1440))]
    pub every: u32,
    /// Remove older months from the bucket once every other machine has read them.
    /// This many before the current one stay
    #[arg(long, value_name = "MONTHS", requires = "enable",
          value_parser = clap::value_parser!(u32).range(1..=1200))]
    pub keep_months: Option<u32>,
}

/// The `--json` flag `pull` and `status` share.
#[derive(Debug, Args)]
pub struct SyncJsonArgs {
    /// Emit machine-readable JSON
    #[arg(long = "json", default_value_t = false)]
    pub as_json: bool,
}

const NOT_CONFIGURED: &str =
    "  Sync is not configured. Run: stax sync init --bucket ssh://you@host/abs/path";

/// Exit with 1; the message is on stdout already.
fn exit_1() -> ! {
    use std::io::Write as _;

    let _ = std::io::stdout().flush();
    std::process::exit(1);
}

/// [`exit_1`], with the store closed first: `exit` runs no destructors, and SQLite
/// would leave its `-wal` and `-shm` files behind.
fn exit_1_closing(conn: rusqlite::Connection) -> ! {
    drop(conn);
    exit_1();
}

/// Run `stax sync …`.
///
/// # Errors
/// When the store can't be opened or written. Everything else is said and exits
/// with 1.
pub fn run_sync(args: &SyncArgs) -> Result<()> {
    let store_path = stax_core::settings::store_path();
    let state_dir = stax_core::settings::app_dir();
    match &args.verb {
        SyncVerb::Init(init) => run_init(&store_path, &state_dir, init),
        SyncVerb::Push => run_push(&store_path, &state_dir),
        SyncVerb::Pull(flags) => run_pull(&store_path, &state_dir, flags.as_json),
        SyncVerb::Auto(flags) => run_auto(&store_path, &state_dir, flags),
        SyncVerb::Status(flags) => run_status(&store_path, flags.as_json),
    }
}

fn run_status(store_path: &Path, as_json: bool) -> Result<()> {
    let conn = runner::open_store(store_path)?;
    let state = runner::status(&conn)?;
    drop(conn);

    if as_json {
        println!("{}", stax_memory::pyjson::dumps_pretty(&state.to_json()));
        return Ok(());
    }

    if !state.enabled {
        println!("  Sync: off (no key on this device).");
        println!("  Enable with: stax sync init --bucket ssh://you@host/abs/path");
        return Ok(());
    }

    let or = |value: &Option<String>, instead: &str| {
        let value = value.as_deref().filter(|value| !value.is_empty());
        value.unwrap_or(instead).to_owned()
    };
    println!("  Sync: on");
    println!("    device:          {}", or(&state.device_uuid, "?"));
    println!("    key fingerprint: {}", or(&state.fingerprint, "?"));
    println!("    bucket:          {}", or(&state.bucket_url, "?"));
    if let Some(endpoint) = state.endpoint_url.as_deref().filter(|url| !url.is_empty()) {
        println!("    endpoint:        {endpoint}");
    }
    println!("    shards (local):  {}", state.shard_count);
    println!("    pending upload:  {}", state.pending.len());
    println!("    last push:       {}", or(&state.last_push_ts, "never"));
    match &state.auto {
        None => println!("    by itself:       no (stax sync auto --enable)"),
        Some(auto) => println!(
            "    by itself:       every {} minutes; {}",
            auto.every_minutes,
            last_round(auto)
        ),
    }
    Ok(())
}

/// How the last automatic round went.
fn last_round(auto: &auto::Settings) -> String {
    match (&auto.tried_at, &auto.error) {
        (None, _) => "not yet".to_owned(),
        (Some(at), None) => format!("last at {at}"),
        (Some(at), Some(why)) => format!("failed at {at}: {why}"),
    }
}

fn run_auto(store_path: &Path, state_dir: &Path, args: &SyncAutoArgs) -> Result<()> {
    let conn = runner::open_store(store_path)?;
    if args.disable {
        let was_on = auto::turn_off(&conn)?;
        println!(
            "  This machine {} syncs by itself.",
            if was_on { "no longer" } else { "never" }
        );
        return Ok(());
    }
    if args.enable {
        if !runner::is_enabled(&conn)? {
            println!("{NOT_CONFIGURED}");
            exit_1_closing(conn);
        }
        auto::turn_on(&conn, args.every, args.keep_months)?;
    }
    let Some(auto) = auto::settings(&conn)? else {
        println!("  This machine doesn't sync by itself. To have it do that:");
        println!("  stax sync auto --enable");
        return Ok(());
    };
    println!(
        "  This machine syncs every {} minutes while its dashboard runs.",
        auto.every_minutes
    );
    if !args.enable {
        println!("  The last time: {}.", last_round(&auto));
    }
    if let Some(months) = auto.keep_months {
        println!(
            "  Months before the last {months} leave the bucket when every other machine has them."
        );
    }
    if lock::reader(&state_dir.join(lock::FILE_NAME)).is_none() {
        println!("  The dashboard isn't running now. Start it with: stax start");
    }
    Ok(())
}

fn run_push(store_path: &Path, state_dir: &Path) -> Result<()> {
    let conn = runner::open_store(store_path)?;
    if !runner::is_enabled(&conn)? {
        println!("{NOT_CONFIGURED}");
        exit_1_closing(conn);
    }
    let result = match runner::run_push(&conn, state_dir, &SecretSources::from_process()) {
        Ok(result) => result,
        Err(err) => {
            println!("  sync push failed: {err}");
            exit_1_closing(conn);
        }
    };
    drop(conn);

    if result.uploaded == 0 {
        println!(
            "  Up to date — {} shard(s) unchanged, nothing to upload.",
            result.skipped
        );
    } else {
        #[allow(clippy::cast_precision_loss)]
        let mb = result.bytes_uploaded as f64 / f64::from(1_u32 << 20);
        println!(
            "  Pushed {} shard(s) ({mb:.2} MB); {} unchanged.",
            result.uploaded, result.skipped
        );
    }
    for warning in &result.warnings {
        println!("  warning: {warning}");
    }
    Ok(())
}

fn run_pull(store_path: &Path, state_dir: &Path, as_json: bool) -> Result<()> {
    let conn = runner::open_store(store_path)?;
    if !runner::is_enabled(&conn)? {
        println!("{NOT_CONFIGURED}");
        exit_1_closing(conn);
    }
    let result = match runner::run_pull(&conn, state_dir, &SecretSources::from_process()) {
        Ok(result) => result,
        Err(err) => {
            println!("  sync pull failed: {err}");
            exit_1_closing(conn);
        }
    };
    drop(conn);

    if as_json {
        println!("{}", stax_memory::pyjson::dumps_pretty(&result.to_json()));
        return Ok(());
    }

    if result.devices_seen == 0 {
        println!("  No other devices found in the bucket yet.");
    } else if result.shards_ingested + result.dropped == 0 {
        println!(
            "  Up to date — {} peer(s), nothing new to pull.",
            result.devices_seen
        );
    } else {
        println!(
            "  Pulled {} shard(s) from {} peer(s); {} unchanged.",
            result.shards_ingested, result.devices_seen, result.skipped
        );
        println!("  The Devices tab of the dashboard adds them up.");
    }
    for warning in &result.warnings {
        println!("  warning: {warning}");
    }
    Ok(())
}

fn run_init(store_path: &Path, state_dir: &Path, args: &SyncInitArgs) -> Result<()> {
    // Here and not at the first push, by when a key was made and shown.
    if let Err(why) = bucket::open(&args.bucket_url, args.endpoint_url.as_deref()) {
        println!("  Can't sync there: {why}");
        exit_1();
    }
    let given = args.key.as_deref().map(|from| match read_key(from) {
        Ok(identity) => identity,
        Err(why) => {
            println!("  Can't use that key: {why}");
            exit_1();
        }
    });

    let conn = runner::open_store(store_path)?;
    let existing = runner::load_identity(&conn)?;
    if let Some(existing) = &existing
        && !args.force
    {
        println!("  Sync is already configured on this device.");
        println!("    device:          {}", existing.device_uuid);
        println!("    key fingerprint: {}", existing.key_fingerprint);
        println!("    bucket:          {}", existing.bucket_url);
        println!("  To change that, back up the key this machine has now and re-run with");
        println!("  --force. That makes a new key, or takes the one you name with --key. What");
        println!("  was encrypted with the old key can't be read with another one.");
        exit_1_closing(conn);
    }

    let (identity, is_new) = match choose_key(state_dir, given, args.force) {
        Ok(chosen) => chosen,
        Err(why) => {
            println!("  {why}");
            exit_1_closing(conn);
        }
    };
    let device_uuid = existing
        .map(|row| row.device_uuid)
        .or_else(|| runner::known_device(state_dir))
        .unwrap_or_else(runner::new_device_uuid);
    runner::write_identity(
        &conn,
        &runner::Identity {
            device_uuid: device_uuid.clone(),
            key_fingerprint: identity.fingerprint.clone(),
            bucket_url: args.bucket_url.clone(),
            endpoint_url: args.endpoint_url.clone(),
            layout_version: 1,
            created_at: runner::utcnow_iso(),
        },
    )?;
    drop(conn);
    if is_new {
        print_new_key(&identity, &device_uuid, &args.bucket_url, state_dir);
    } else {
        println!("  This machine syncs with the machines that have the same key.");
        println!("    device:          {device_uuid}");
        println!("    key fingerprint: {}", identity.fingerprint);
        println!("    bucket:          {}", args.bucket_url);
    }
    println!();
    println!("  stax sync push sends the totals of this machine, stax sync pull reads those");
    println!("  of the others. stax sync auto --enable does both by itself.");
    Ok(())
}

/// The key in a file, or in what is piped in.
fn read_key(from: &Path) -> Result<AgeIdentity, String> {
    let text = if from == Path::new("-") {
        std::io::read_to_string(std::io::stdin())
    } else {
        std::fs::read_to_string(from)
    };
    keys::identity_from(&text.map_err(|err| format!("{}: {err}", from.display()))?)
}

/// The key this machine will have, and whether it was made just now: the one that
/// was given, else one that is here already, else a new one.
fn choose_key(
    state_dir: &Path,
    given: Option<AgeIdentity>,
    force: bool,
) -> Result<(AgeIdentity, bool), String> {
    let here = if force {
        None
    } else {
        keys::resolve_secret(state_dir, &SecretSources::from_process())
            .map(|secret| keys::identity_from(&secret))
            .transpose()
            .map_err(|why| format!("The key that is here already can't be used: {why}"))?
    };
    let (identity, is_new) = match (given, here) {
        (Some(given), Some(here)) if given != here => {
            return Err(format!(
                "This machine has another key already (fingerprint {}). Save it if anything\n  \
                 was encrypted with it, then re-run with --force.",
                here.fingerprint
            ));
        }
        (_, Some(here)) => return Ok((here, false)),
        (Some(given), None) => (given, false),
        (None, None) => (keys::generate_identity(), true),
    };
    keys::store_secret_file(&identity.secret, state_dir)
        .map_err(|err| format!("Can't write the key file: {err}"))?;
    Ok((identity, is_new))
}

/// The key, once, and that nothing can be read without it.
fn print_new_key(identity: &AgeIdentity, device_uuid: &str, bucket_url: &str, state_dir: &Path) {
    let line = format!("  {}", "─".repeat(64));
    let key_file = keys::identity_path(state_dir);
    println!("{line}");
    println!("  SYNC ENCRYPTION KEY — READ THIS BEFORE YOU CONTINUE");
    println!("{line}");
    println!(
        "  This device just generated a private encryption key. Everything\n  \
         pushed to your bucket is encrypted with it, and NOTHING can decrypt\n  \
         it without this key — not the bucket host, not this project, no one.\n"
    );
    println!(
        "  IF YOU LOSE THIS KEY, THE OFF-SITE COPY IS UNRECOVERABLE CIPHERTEXT.\n  \
         There is no reset, no recovery, no backdoor. That is the point.\n"
    );
    println!("  Save the key below in your password manager NOW.\n");
    // L13 of the 2026-11-13 review: when an agent (or a log) captures this
    // output, a printed key is copied into a transcript, then the store, its
    // backups and the model provider. Only a terminal gets the key itself.
    if std::io::stdout().is_terminal() {
        println!("  Key (store securely — shown once):");
        println!("    {}", identity.secret);
    } else {
        println!("  Key: not printed, because this output is not a terminal. It is in the");
        println!("  key file below; copy it into your password manager from there.");
    }
    println!();
    println!("  Fingerprint: {}", identity.fingerprint);
    println!("  Device:      {device_uuid}");
    println!("  Bucket:      {bucket_url}");
    println!("  Key file:    {}  (mode 0600)", key_file.display());
    println!("{line}");
    println!("  Your other machines need the same key. Copy the key file there and run:");
    println!("  stax sync init --bucket {bucket_url} --key FILE");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_round_says_what_went_wrong() {
        let mut auto = auto::Settings {
            every_minutes: 30,
            keep_months: None,
            tried_at: None,
            succeeded_at: None,
            error: None,
        };
        assert_eq!(last_round(&auto), "not yet");
        auto.tried_at = Some("2026-12-24T12:00:00+00:00".to_owned());
        assert_eq!(last_round(&auto), "last at 2026-12-24T12:00:00+00:00");
        auto.error = Some("no route to host".to_owned());
        assert_eq!(
            last_round(&auto),
            "failed at 2026-12-24T12:00:00+00:00: no route to host"
        );
    }
}
