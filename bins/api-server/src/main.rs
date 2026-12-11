//! mola-api-server: assembly only. Logic lives in crates/core and crates/parts.
//!
//! `mola-api-server --config <file>`; the file is described in the `config` module.

mod config;

use std::{future::Future, path::PathBuf, process::ExitCode, sync::Arc, time::Duration};

use mola_apiserver::{App, ServerTls, Tokens};
use mola_parts::resource_store::{ResourceStore, StoreError};
use tokio::net::TcpListener;

use config::{Config, LogFormat};

const USAGE: &str = "usage: mola-api-server --config <file>";

fn main() -> ExitCode {
    let path = match parse_args(std::env::args().skip(1)) {
        Ok(Some(path)) => path,
        Ok(None) => return ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("mola-api-server: {e}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let config = match Config::load(&path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("mola-api-server: {e}");
            return ExitCode::from(2);
        }
    };
    init_logging(&config);
    let runtime = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("mola-api-server: cannot start the runtime: {e}");
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(run(config)) {
        Ok(()) => {
            tracing::info!("stopped");
            ExitCode::SUCCESS
        }
        Err(e) => {
            tracing::error!(error = %e, "cannot run");
            ExitCode::FAILURE
        }
    }
}

/// The config path, or `None` after printing the version or help.
fn parse_args(mut args: impl Iterator<Item = String>) -> Result<Option<PathBuf>, String> {
    let mut config = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--config" | "-c" => {
                let path = args.next().ok_or("--config needs a file")?;
                config = Some(PathBuf::from(path));
            }
            "--version" | "-V" => {
                println!("mola-api-server {}", env!("CARGO_PKG_VERSION"));
                return Ok(None);
            }
            "--help" | "-h" => {
                println!("{USAGE}");
                return Ok(None);
            }
            other => match other.strip_prefix("--config=") {
                Some(path) => config = Some(PathBuf::from(path)),
                None => return Err(format!("unknown argument {other:?}")),
            },
        }
    }
    config.map(Some).ok_or_else(|| "--config is required".into())
}

fn init_logging(config: &Config) {
    let filter: tracing_subscriber::filter::Targets = config
        .log
        .level
        .parse()
        .expect("checked when the config was read");
    use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};
    let registry = tracing_subscriber::registry().with(filter);
    match config.log.format {
        LogFormat::Text => registry.with(tracing_subscriber::fmt::layer()).init(),
        LogFormat::Json => registry
            .with(tracing_subscriber::fmt::layer().json().flatten_event(true))
            .init(),
    }
}

async fn run(config: Config) -> Result<(), String> {
    // Watch for SIGTERM from the start, so a stop while waiting for the store is clean.
    let signal = shutdown_signal();
    tokio::pin!(signal);

    // Cheap checks first, so a bad file fails before connecting anywhere.
    let tokens = Tokens::from_file(&config.auth.token_file)?;
    let tls = config.tls.as_ref().map(|t| ServerTls {
        cert_file: t.cert_file.clone(),
        key_file: t.key_file.clone(),
    });

    let Some(store) = retry("connect to the store", &mut signal, || {
        connect_store(&config.store)
    })
    .await?
    else {
        return Ok(());
    };
    let created = retry("create the defaults", &mut signal, || async {
        mola_apiserver::ensure_defaults(&*store)
            .await
            .map_err(store_failure)
    })
    .await?;
    if created.is_none() {
        return Ok(());
    }

    let listener = TcpListener::bind(config.listen)
        .await
        .map_err(|e| format!("cannot listen on {}: {e}", config.listen))?;
    let addr = listener.local_addr().map_err(|e| e.to_string())?;
    tracing::info!(%addr, tls = tls.is_some(), version = env!("CARGO_PKG_VERSION"), "listening");
    let options = mola_apiserver::Options {
        watch_cache: (&config.watch_cache).into(),
        admins: mola_apiserver::Admins::new(&config.auth.admins)?,
    };
    App::new(store, tokens, options)
        .serve(listener, tls.as_ref(), signal)
        .await
}

/// Limit for one try of a startup step.
const STEP_TIMEOUT: Duration = Duration::from_secs(10);

/// Why a startup step failed, and whether trying again may help.
struct Failure {
    message: String,
    retryable: bool,
}

/// Only an unreachable store may work on a later try.
fn store_failure(e: StoreError) -> Failure {
    Failure {
        retryable: matches!(e, StoreError::Unavailable(_)),
        message: e.to_string(),
    }
}

/// The wait before try number `n + 1` (counting from 0): 1s, 2s, 4s ... up to 30s.
fn backoff(n: u32) -> Duration {
    Duration::from_secs(1 << n.min(5)).min(Duration::from_secs(30))
}

/// Runs `step` until it succeeds, waiting longer between tries; a try that takes longer than
/// [`STEP_TIMEOUT`] counts as failed. Returns `None` if `stop`
/// completes first, and an error at once for a failure that retrying cannot fix.
async fn retry<T, Fut>(
    what: &str,
    stop: &mut (impl Future<Output = ()> + Unpin),
    mut step: impl FnMut() -> Fut,
) -> Result<Option<T>, String>
where
    Fut: Future<Output = Result<T, Failure>>,
{
    let mut n = 0;
    loop {
        let failure = tokio::select! {
            result = tokio::time::timeout(STEP_TIMEOUT, step()) => match result {
                Ok(Ok(value)) => return Ok(Some(value)),
                Ok(Err(f)) if !f.retryable => return Err(format!("cannot {what}: {}", f.message)),
                Ok(Err(f)) => f,
                // A server that accepts connections but never answers.
                Err(_) => Failure {
                    message: format!("no answer within {}s", STEP_TIMEOUT.as_secs()),
                    retryable: true,
                },
            },
            () = &mut *stop => return Ok(None),
        };
        let wait = backoff(n);
        n += 1;
        tracing::warn!(
            step = what,
            attempt = n,
            error = %failure.message,
            retry_in_ms = wait.as_millis() as u64,
            "startup step failed; retrying"
        );
        tokio::select! {
            () = tokio::time::sleep(wait) => {}
            () = &mut *stop => return Ok(None),
        }
    }
}

async fn connect_store(cfg: &config::Store) -> Result<Arc<dyn ResourceStore>, Failure> {
    let scheme = cfg.url.split_once("://").map(|(s, _)| s);
    match scheme {
        Some("postgres" | "postgresql") => {
            let mut pg = mola_store_postgres::Config::new(cfg.url.clone());
            if let Some(schema) = &cfg.schema {
                pg.schema = schema.clone();
            }
            if let Some(n) = cfg.max_connections {
                pg.max_connections = n;
            }
            if let Some(ms) = cfg.op_timeout_ms {
                pg.op_timeout = Duration::from_millis(ms);
            }
            pg.tls = cfg.tls.as_ref().map(|t| mola_store_postgres::Tls {
                ca_file: t.ca_file.clone(),
                cert_file: t.cert_file.clone(),
                key_file: t.key_file.clone(),
            });
            let db = mola_store_postgres::Postgres::connect(pg)
                .await
                .map_err(|e| Failure {
                    retryable: e.is_retryable(),
                    message: e.to_string(),
                })?;
            tracing::info!(schema = db.schema(), "store connected");
            Ok(Arc::new(db.resource_store()))
        }
        _ => Err(Failure {
            message: "store.url: only postgres:// and postgresql:// URLs are supported".into(),
            retryable: false,
        }),
    }
}

/// Completes on SIGTERM or Ctrl-C. The handlers are installed when this is called, not when
/// it is first polled.
fn shutdown_signal() -> impl Future<Output = ()> {
    #[cfg(unix)]
    let term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate());
    async move {
        #[cfg(unix)]
        match term {
            Ok(mut term) => {
                tokio::select! {
                    _ = term.recv() => {}
                    _ = tokio::signal::ctrl_c() => {}
                }
            }
            Err(e) => {
                tracing::warn!(error = %e, "cannot watch SIGTERM; only Ctrl-C stops the server");
                let _ = tokio::signal::ctrl_c().await;
            }
        }
        #[cfg(not(unix))]
        {
            let _ = tokio::signal::ctrl_c().await;
        }
        tracing::info!("shutdown requested");
    }
}

#[cfg(test)]
mod tests {
    use super::parse_args;

    fn args(list: &[&str]) -> Result<Option<std::path::PathBuf>, String> {
        parse_args(list.iter().map(|s| s.to_string()))
    }

    #[test]
    fn only_an_unreachable_store_is_retried() {
        use mola_parts::resource_store::StoreError;
        assert!(super::store_failure(StoreError::Unavailable("down".into())).retryable);
        assert!(!super::store_failure(StoreError::Invalid("bad".into())).retryable);
    }

    #[test]
    fn backoff_doubles_up_to_30_seconds() {
        let secs: Vec<u64> = (0..8).map(|n| super::backoff(n).as_secs()).collect();
        assert_eq!(secs, [1, 2, 4, 8, 16, 30, 30, 30]);
    }

    #[test]
    fn arguments() {
        assert_eq!(
            args(&["--config", "a.toml"]).unwrap().unwrap().to_str(),
            Some("a.toml")
        );
        assert_eq!(
            args(&["--config=b.toml"]).unwrap().unwrap().to_str(),
            Some("b.toml")
        );
        assert_eq!(args(&["-c", "c.toml"]).unwrap().unwrap().to_str(), Some("c.toml"));
        assert_eq!(args(&["--version"]), Ok(None));
        assert!(args(&[]).unwrap_err().contains("required"));
        assert!(args(&["--config"]).unwrap_err().contains("needs a file"));
        assert!(args(&["--verbose"]).unwrap_err().contains("--verbose"));
    }
}
