//! The configuration file.
//!
//! ```toml
//! listen = "0.0.0.0:6443"          # default 127.0.0.1:6443
//!
//! [tls]                            # leave out to serve plain HTTP
//! cert_file = "/etc/mola/tls/server.crt"
//! key_file = "/etc/mola/tls/server.key"
//!
//! [auth]
//! token_file = "/etc/mola/tokens"  # `token,user` or `token,user,group1;group2` per line
//! admins = ["alice", "group:ops"]  # optional: allowed everything without a binding
//!
//! [store]
//! url = "postgres://mola:secret@db.internal/mola"
//! schema = "mola"                  # optional
//! max_connections = 16             # optional
//! op_timeout_ms = 10000            # optional: limit per store operation
//!
//! [store.tls]                      # leave out to connect without TLS
//! ca_file = "/etc/mola/db/ca.crt"  # optional: system roots otherwise
//! cert_file = "/etc/mola/db/client.crt"  # optional, with key_file
//! key_file = "/etc/mola/db/client.key"
//!
//! [watch_cache]                    # optional
//! enabled = true                   # off: every watch opens a store watch of its own
//! history = 1000                   # changes kept per kind; how far a watch may fall behind
//!
//! [log]
//! level = "info"                   # or per target: "info,mola_apiserver=debug"
//! format = "text"                  # or "json"
//! ```
//!
//! Relative paths are taken from the directory of the configuration file.

use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
};

use serde::Deserialize;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default = "default_listen")]
    pub listen: SocketAddr,
    pub tls: Option<ServerTls>,
    pub auth: Auth,
    pub store: Store,
    #[serde(default)]
    pub watch_cache: WatchCache,
    #[serde(default)]
    pub log: Log,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WatchCache {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_history")]
    pub history: usize,
}

impl Default for WatchCache {
    fn default() -> Self {
        Self {
            enabled: true,
            history: default_history(),
        }
    }
}

impl From<&WatchCache> for mola_apiserver::WatchCache {
    fn from(c: &WatchCache) -> Self {
        Self {
            enabled: c.enabled,
            history: c.history,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerTls {
    pub cert_file: PathBuf,
    pub key_file: PathBuf,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Auth {
    pub token_file: PathBuf,
    /// Users, and groups as `group:name`.
    #[serde(default)]
    pub admins: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Store {
    pub url: String,
    pub schema: Option<String>,
    pub max_connections: Option<usize>,
    pub op_timeout_ms: Option<u64>,
    pub tls: Option<StoreTls>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StoreTls {
    pub ca_file: Option<PathBuf>,
    pub cert_file: Option<PathBuf>,
    pub key_file: Option<PathBuf>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Log {
    #[serde(default = "default_level")]
    pub level: String,
    #[serde(default)]
    pub format: LogFormat,
}

impl Default for Log {
    fn default() -> Self {
        Self {
            level: default_level(),
            format: LogFormat::default(),
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogFormat {
    #[default]
    Text,
    Json,
}

fn default_listen() -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], 6443))
}

fn default_true() -> bool {
    true
}

fn default_history() -> usize {
    mola_apiserver::WatchCache::default().history
}

fn default_level() -> String {
    "info".into()
}

/// Checks `level`, or `level,target=level,...`. The filter's own parser would take a
/// misspelled level for a target name.
fn check_level(filter: &str) -> Result<(), String> {
    const LEVELS: [&str; 6] = ["trace", "debug", "info", "warn", "error", "off"];
    for part in filter.split(',') {
        let level = part.rsplit_once('=').map_or(part, |(_, l)| l).trim();
        if !LEVELS.contains(&level.to_ascii_lowercase().as_str()) {
            return Err(format!("{level:?} is not one of {}", LEVELS.join(", ")));
        }
    }
    filter
        .parse::<tracing_subscriber::filter::Targets>()
        .map(drop)
        .map_err(|e| e.to_string())
}

impl Config {
    /// Reads and checks the file.
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let mut config = Self::parse(&text).map_err(|e| format!("{}: {e}", path.display()))?;
        config.resolve(path.parent().unwrap_or(Path::new(".")));
        Ok(config)
    }

    pub fn parse(text: &str) -> Result<Self, String> {
        let config: Self = toml::from_str(text).map_err(|e| e.to_string())?;
        check_level(&config.log.level).map_err(|e| format!("log.level {:?}: {e}", config.log.level))?;
        if config.store.op_timeout_ms == Some(0) {
            return Err("store.op_timeout_ms must be greater than 0".into());
        }
        mola_apiserver::Admins::new(&config.auth.admins).map_err(|e| format!("auth.admins: {e}"))?;
        if config.watch_cache.history == 0 {
            return Err("watch_cache.history must be greater than 0".into());
        }
        Ok(config)
    }

    /// Makes relative paths relative to `dir`.
    fn resolve(&mut self, dir: &Path) {
        let fix = |p: &mut PathBuf| {
            if p.is_relative() {
                *p = dir.join(&*p);
            }
        };
        if let Some(tls) = &mut self.tls {
            fix(&mut tls.cert_file);
            fix(&mut tls.key_file);
        }
        fix(&mut self.auth.token_file);
        if let Some(tls) = &mut self.store.tls {
            for p in [&mut tls.ca_file, &mut tls.cert_file, &mut tls.key_file]
                .into_iter()
                .flatten()
            {
                fix(p);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINIMAL: &str = r#"
        [auth]
        token_file = "tokens"
        [store]
        url = "postgres://localhost/mola"
    "#;

    #[test]
    fn minimal_file_gets_defaults() {
        let c = Config::parse(MINIMAL).unwrap();
        assert_eq!(c.listen, "127.0.0.1:6443".parse().unwrap());
        assert!(c.tls.is_none() && c.store.tls.is_none());
        assert_eq!(c.log.level, "info");
        assert_eq!(c.log.format, LogFormat::Text);
        assert_eq!(c.store.schema, None);
        assert!(c.watch_cache.enabled);
        assert!(c.auth.admins.is_empty());
        assert_eq!(
            mola_apiserver::WatchCache::from(&c.watch_cache),
            mola_apiserver::WatchCache::default()
        );
    }

    #[test]
    fn full_file() {
        let c = Config::parse(
            r#"
            listen = "0.0.0.0:7443"
            [tls]
            cert_file = "/tls/server.crt"
            key_file = "tls/server.key"
            [auth]
            token_file = "tokens"
            admins = ["alice", "group:ops"]
            [store]
            url = "postgres://localhost/mola"
            schema = "prod"
            max_connections = 4
            op_timeout_ms = 2500
            [store.tls]
            ca_file = "db/ca.crt"
            [watch_cache]
            enabled = false
            history = 50
            [log]
            level = "warn,mola_apiserver=debug"
            format = "json"
            "#,
        )
        .unwrap();
        assert_eq!(c.listen.port(), 7443);
        assert_eq!(c.store.schema.as_deref(), Some("prod"));
        assert_eq!(c.auth.admins, ["alice", "group:ops"]);
        assert_eq!(c.store.max_connections, Some(4));
        assert_eq!(c.store.op_timeout_ms, Some(2500));
        assert_eq!(c.log.format, LogFormat::Json);
        assert_eq!(
            mola_apiserver::WatchCache::from(&c.watch_cache),
            mola_apiserver::WatchCache {
                enabled: false,
                history: 50
            }
        );
        // One key alone keeps the other's default.
        let only = Config::parse(&format!("{MINIMAL}\n[watch_cache]\nhistory = 7")).unwrap();
        assert!(only.watch_cache.enabled);
        assert_eq!(only.watch_cache.history, 7);

        let mut c = c;
        c.resolve(Path::new("/etc/mola"));
        let tls = c.tls.unwrap();
        assert_eq!(tls.cert_file, Path::new("/tls/server.crt"), "absolute paths stay");
        assert_eq!(tls.key_file, Path::new("/etc/mola/tls/server.key"));
        assert_eq!(c.auth.token_file, Path::new("/etc/mola/tokens"));
        assert_eq!(
            c.store.tls.unwrap().ca_file.unwrap(),
            Path::new("/etc/mola/db/ca.crt")
        );
    }

    #[test]
    fn mistakes_are_reported() {
        let missing_auth = "[store]\nurl = \"postgres://x\"";
        assert!(Config::parse(missing_auth).unwrap_err().contains("auth"));
        let typo = format!("{MINIMAL}\n[log]\nlevle = \"debug\"");
        assert!(Config::parse(&typo).unwrap_err().contains("levle"));
        let bad_addr = format!("listen = \"localhost\"\n{MINIMAL}");
        assert!(Config::parse(&bad_addr).is_err());
        let bad_format = format!("{MINIMAL}\n[log]\nformat = \"xml\"");
        assert!(Config::parse(&bad_format).is_err());
        for level in ["loud", "info,mola=lots", "", "info,"] {
            let bad = format!("{MINIMAL}\n[log]\nlevel = {level:?}");
            assert!(
                Config::parse(&bad).unwrap_err().contains("log.level"),
                "{level:?}"
            );
        }
        for level in ["debug", "WARN", "warn,mola_apiserver=debug,hyper=off"] {
            let good = format!("{MINIMAL}\n[log]\nlevel = {level:?}");
            assert!(Config::parse(&good).is_ok(), "{level:?}");
        }
        let no_time = MINIMAL.replace("[store]", "[store]\nop_timeout_ms = 0");
        assert!(Config::parse(&no_time).unwrap_err().contains("op_timeout_ms"));
        let bad_admin = MINIMAL.replace("[store]", "admins = [\"group:\"]\n[store]");
        assert!(Config::parse(&bad_admin).unwrap_err().contains("auth.admins"));
        let no_history = format!("{MINIMAL}\n[watch_cache]\nhistory = 0");
        assert!(
            Config::parse(&no_history)
                .unwrap_err()
                .contains("watch_cache.history")
        );
        let typo = format!("{MINIMAL}\n[watch_cache]\nenable = false");
        assert!(Config::parse(&typo).unwrap_err().contains("enable"));
        let half_tls = format!("[tls]\ncert_file = \"a\"\n{MINIMAL}");
        assert!(Config::parse(&half_tls).unwrap_err().contains("key_file"));
    }
}
