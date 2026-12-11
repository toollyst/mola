//! mola-api-server: assembly only. Logic lives in crates/core and crates/parts.
//!
//! `mola-api-server --config <file>`; the file is described in the `config` module.

mod config;

use std::{path::PathBuf, process::ExitCode, sync::Arc};

use mola_apiserver::{App, ServerTls, Tokens};
use mola_parts::resource_store::ResourceStore;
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
    // Cheap checks first, so a bad file fails before connecting anywhere.
    let tokens = Tokens::from_file(&config.auth.token_file)?;
    let tls = config.tls.as_ref().map(|t| ServerTls {
        cert_file: t.cert_file.clone(),
        key_file: t.key_file.clone(),
    });

    let store = connect_store(&config.store).await?;
    mola_apiserver::ensure_default_namespace(&*store)
        .await
        .map_err(|e| format!("cannot create the default namespace: {e}"))?;

    let listener = TcpListener::bind(config.listen)
        .await
        .map_err(|e| format!("cannot listen on {}: {e}", config.listen))?;
    let addr = listener.local_addr().map_err(|e| e.to_string())?;
    tracing::info!(%addr, tls = tls.is_some(), version = env!("CARGO_PKG_VERSION"), "listening");
    App::new(store, tokens)
        .serve(listener, tls.as_ref(), shutdown_signal())
        .await
}

async fn connect_store(cfg: &config::Store) -> Result<Arc<dyn ResourceStore>, String> {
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
            pg.tls = cfg.tls.as_ref().map(|t| mola_store_postgres::Tls {
                ca_file: t.ca_file.clone(),
                cert_file: t.cert_file.clone(),
                key_file: t.key_file.clone(),
            });
            let db = mola_store_postgres::Postgres::connect(pg)
                .await
                .map_err(|e| e.to_string())?;
            tracing::info!(schema = db.schema(), "store connected");
            Ok(Arc::new(db.resource_store()))
        }
        _ => Err("store.url: only postgres:// and postgresql:// URLs are supported".into()),
    }
}

/// Completes on SIGTERM or Ctrl-C.
async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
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
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
    tracing::info!("shutdown requested");
}

#[cfg(test)]
mod tests {
    use super::parse_args;

    fn args(list: &[&str]) -> Result<Option<std::path::PathBuf>, String> {
        parse_args(list.iter().map(|s| s.to_string()))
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
