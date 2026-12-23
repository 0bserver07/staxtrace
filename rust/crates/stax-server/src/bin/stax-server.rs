//! The dashboard binary — `stax start`'s uvicorn call, in Rust.
//!
//! Everything the app needs is resolved here and injected; nothing below this
//! file reads the environment. The default port is **8096**, not 8081 and never
//! 8095: `docs/specs/rust-port.md` §5 reserves 8095 for the running Python
//! instance on the maintainer's machine, and the campaign binds 8096.

use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::Parser;
use stax_server::state::{AppState, Config};

/// The campaign's port. 8095 belongs to the maintainer's Python server and is
/// never bound by anything in this workspace.
const DEFAULT_PORT: u16 = 8096;

/// The frontend-development override for the compiled-in bundle.
const STATIC_DIR_ENV: &str = "STAX_STATIC_DIR";

#[derive(Parser, Debug)]
#[command(
    name = "stax-server",
    about = "Serve the staxtrace dashboard",
    long_about = None,
)]
struct Cli {
    /// Bind address.
    #[arg(long, default_value = "127.0.0.1")]
    host: IpAddr,

    /// Bind port. Never 8095 — that is the Python server's.
    #[arg(long, default_value_t = DEFAULT_PORT)]
    port: u16,

    /// Data directory (`$STAXTRACE_HOME`). Defaults to the same
    /// resolution `settings.app_dir()` performs.
    #[arg(long)]
    data_dir: Option<PathBuf>,

    /// A package directory to read data files from.
    /// `data/models.toml` and `infra/model_candidates.json` are read from it
    /// when it exists, and fall back to the copies compiled into the binary
    /// when it does not.
    #[arg(long)]
    package_dir: Option<PathBuf>,

    /// Serve `/static`, `/assets`, `/favicon.ico` and the SPA from this
    /// directory instead of from the bundle compiled into the binary.
    ///
    /// The frontend-development override, and the only way to reach the disk
    /// for a static file: point it at a `vite build` output and every static
    /// read goes back through `tower_http`'s `ServeDir`, exactly as it did
    /// before the bundle was embedded. `$STAX_STATIC_DIR` sets the same thing;
    /// the flag wins.
    ///
    /// (The variable is read in `main`, not by `clap`'s `env` feature — taking
    /// that feature would be a workspace-wide manifest change for one string.)
    #[arg(long)]
    static_dir: Option<PathBuf>,

    /// Print the resolved paths and exit without binding.
    #[arg(long)]
    check: bool,

    /// Permit binding 8095 — the resident port.
    ///
    /// The flip (2026-08-05): the maintainer's resident server IS this binary,
    /// which retires the reservation's premise — but only for a supervised,
    /// deliberate boot. `stax start` passes this when the resolved port is
    /// 8095; every unsupervised invocation (harnesses spawn this binary raw)
    /// still refuses, so a parity run can never take the resident port by
    /// accident.
    #[arg(long)]
    resident: bool,

    /// Run one static-analysis verb and exit without binding — the DIV-308
    /// spawn surface for `stax analyze {session,backfill,quality}`.
    ///
    /// The value is a JSON request: `{"verb": "session"|"backfill"|"quality",
    /// …verb args…}`. The response is one JSON object on stdout (the CLI
    /// renders text from it); a failure is `{"error": {"kind", "message"}}`
    /// on stdout with exit 1, so the CLI can map `bad_parameter` onto
    /// click's rendering. This lives on THIS binary because the analyzers
    /// need Playback v2 and grading, which `stax-cli` may not link.
    #[arg(long, value_name = "REQUEST_JSON")]
    analyze: Option<String>,

    /// Serve ONLY `/api/webhooks/*` — `cli.py`'s `ingest webhook serve`.
    ///
    /// The reference builds a second, bare `FastAPI()` and includes just the
    /// webhook router, so the receiver can face a tunnel without the dashboard
    /// facing it too. Same shape here, through
    /// [`stax_server::webhook_receiver_app`]. It is a flag on this binary
    /// rather than a binary of its own for the reason `start` spawns this one:
    /// `stax-cli`'s dependency graph deliberately contains no axum.
    #[arg(long)]
    webhooks_only: bool,

    /// Stop when standard input closes.
    ///
    /// `stax start` holds the other end of it, so this server never outlives
    /// the command that started it, however that command ended.
    #[arg(long)]
    stop_with_stdin: bool,
}

/// How long requests in flight get to finish once the server is told to stop.
///
/// Without a limit an open dashboard tab would hold it forever: the live page
/// keeps one request open for as long as it is shown.
const STOP_GRACE: std::time::Duration = std::time::Duration::from_secs(1);

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();

    anyhow::ensure!(
        cli.port != 8095 || cli.resident,
        "port 8095 is the resident port — pass --resident to take it deliberately \
         (harness and parity invocations never do; see the flag's doc)"
    );

    let app_dir = cli.data_dir.unwrap_or_else(stax_core::settings::app_dir);
    // M8 of the 2026-11-13 review: keep the data dir private to its owner.
    stax_core::settings::tighten_app_dir(&app_dir);
    let store_path = app_dir.join("store.db");
    let package_dir = cli.package_dir.unwrap_or_else(default_package_dir);
    let static_dir = cli.static_dir.or_else(|| {
        std::env::var_os(STATIC_DIR_ENV)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    });
    let mut config = Config::load(&app_dir);
    // L11 of the 2026-11-13 review: the CORS allow-list is built from
    // `config.port`, which defaults to 8081 while a standalone server binds
    // 8096, so the origin of whatever ran on 8081 was trusted here. Use the
    // port actually requested (0 asks the OS for one; leave the config alone).
    if cli.port != 0 {
        config.port = cli.port;
    }

    if let Some(request) = &cli.analyze {
        let (payload, code) =
            stax_server::services::static_analysis::run_bin_request(request, &store_path);
        println!("{payload}");
        std::process::exit(code);
    }

    if cli.check {
        println!("store    {}", store_path.display());
        println!("package  {}", package_dir.display());
        match &static_dir {
            Some(dir) => println!("static   {} (override)", dir.display()),
            None => println!(
                "static   embedded ({} files, {} bytes)",
                stax_server::assets::len(),
                stax_server::assets::keys()
                    .filter_map(stax_server::assets::get)
                    .map(<[u8]>::len)
                    .sum::<usize>()
            ),
        }
        println!("currency {}", config.currency);
        return Ok(());
    }

    anyhow::ensure!(
        store_path.is_file(),
        "no store at {} — point --data-dir at a staxtrace data folder",
        store_path.display()
    );

    let mut state = AppState::with_static_dir(store_path, package_dir, config, static_dir);
    if cli.resident {
        state = state.into_resident();
    }
    let app = if cli.webhooks_only {
        stax_server::webhook_receiver_app(state)
    } else {
        stax_server::app(state)
    };

    // M3 of the 2026-11-13 review: the dashboard has no login, so a bind
    // beyond loopback needs the explicit opt-in the Host guard needs anyway.
    // The webhook receiver serves no store data and legitimately faces out.
    let allowed_hosts = std::env::var("STAX_ALLOWED_HOSTS").unwrap_or_default();
    if !cli.webhooks_only
        && !cli.host.is_loopback()
        && !allowed_hosts
            .split(',')
            .any(|entry| !entry.trim().is_empty())
    {
        anyhow::bail!(
            "refusing to bind {}: the dashboard has no login, so anyone who can reach \
             that address could read every transcript. Bind 127.0.0.1, or expose it on \
             purpose by setting STAX_ALLOWED_HOSTS to the host names clients will use.",
            cli.host
        );
    }

    // H1 of the same review: anyone who can reach an exposed address can send
    // `Host: localhost`, so a network bind also asks for the access token.
    let app = if cli.webhooks_only || cli.host.is_loopback() {
        app
    } else {
        let token = stax_server::access_token::load_or_create(&app_dir)
            .context("preparing the access token")?;
        println!(
            "access token: {} (open the dashboard once with ?token=<token>)",
            stax_server::access_token::token_path(&app_dir).display()
        );
        stax_server::access_token::require(app, &token)
    };

    let addr = SocketAddr::new(cli.host, cli.port);
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .with_context(|| format!("binding {addr}"))?;
    // The harness waits on this line, so it goes to stdout unbuffered and says
    // the bound address rather than the requested one (port 0 is a legal ask).
    let bound = listener.local_addr().context("reading the bound address")?;
    println!("stax-server listening on http://{bound}");

    let (stopping, stopped) = tokio::sync::oneshot::channel();
    let server = axum::serve(listener, app).with_graceful_shutdown(async move {
        stop_requested(cli.stop_with_stdin).await;
        let _ = stopping.send(());
    });
    let out_of_time = async move {
        // An error here means the server ended by itself; the other arm has it.
        if stopped.await.is_err() {
            std::future::pending::<()>().await;
        }
        tokio::time::sleep(STOP_GRACE).await;
    };
    tokio::select! {
        served = server => served.context("serving")?,
        () = out_of_time => {}
    }
    // Returning would wait for every query still running on a worker thread.
    std::process::exit(0);
}

/// `deps.BASE_DIR` when the binary runs out of this worktree.
///
/// Still the compile-time repo layout, which is what every campaign invocation
/// wants and what keeps the parity harness reading one shared tree. It is no
/// longer load-bearing: as of wave-10 item 2c the static bundle is compiled in,
/// and `data/models.toml` / `infra/model_candidates.json` fall back to their
/// compiled-in copies when this path does not exist — so a binary run from a
/// machine with no `stackunderflow/` at all still serves.
fn default_package_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets")
}

/// Ctrl+C, a request to terminate, or the end of the command that started us.
async fn stop_requested(stop_with_stdin: bool) {
    let interrupted = async {
        if tokio::signal::ctrl_c().await.is_err() {
            std::future::pending::<()>().await;
        }
    };
    tokio::select! {
        () = interrupted => {}
        () = terminated() => {}
        () = stdin_closed(), if stop_with_stdin => {}
    }
}

#[cfg(unix)]
async fn terminated() {
    use tokio::signal::unix::{SignalKind, signal};
    match signal(SignalKind::terminate()) {
        Ok(mut asked) => {
            asked.recv().await;
        }
        Err(_) => std::future::pending().await,
    }
}

#[cfg(not(unix))]
async fn terminated() {
    std::future::pending().await
}

/// Standard input reached its end. Read on a thread of its own, because a
/// blocked read would hold up a worker.
async fn stdin_closed() {
    let (closed, wait) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let _ = std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink());
        let _ = closed.send(());
    });
    let _ = wait.await;
}
