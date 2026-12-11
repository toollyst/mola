//! Runs the binary: against Postgres when `MOLA_TEST_POSTGRES_URL` is set (required in CI),
//! and without it for the failures that come before connecting.
#![cfg(unix)]

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_mola-api-server");
const TOKEN: &str = "test-token";

fn test_url() -> Option<String> {
    let url = std::env::var("MOLA_TEST_POSTGRES_URL").ok();
    assert!(
        url.is_some() || std::env::var_os("CI").is_none(),
        "CI must set MOLA_TEST_POSTGRES_URL"
    );
    url
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("mola-api-server-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A schema name the store-postgres tests' sweep recognises and drops if this test is killed.
fn schema_name() -> String {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
    format!("t_{secs:x}_{}_bin", std::process::id())
}

fn drop_schema(url: &str, schema: &str) {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let (client, conn) = tokio_postgres::connect(url, tokio_postgres::NoTls).await.unwrap();
        tokio::spawn(conn);
        client
            .batch_execute(&format!("DROP SCHEMA IF EXISTS {schema} CASCADE"))
            .await
            .unwrap();
    });
}

/// The server process and its log lines, parsed from JSON.
struct Server {
    child: Child,
    logs: mpsc::Receiver<Value>,
}

impl Server {
    fn start(config: &Path) -> Self {
        let mut child = Command::new(BIN)
            .arg("--config")
            .arg(config)
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, logs) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                let value = serde_json::from_str(&line).unwrap_or_else(|_| json!({ "raw": line }));
                if tx.send(value).is_err() {
                    break;
                }
            }
        });
        Self { child, logs }
    }

    /// Waits for a log line whose message is `message`.
    fn log(&self, message: &str, timeout: Duration) -> Value {
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.logs.recv_timeout(left) {
                Ok(line) if line["message"] == message => return line,
                Ok(line) => eprintln!("server: {line}"),
                Err(e) => panic!("no {message:?} log line: {e}"),
            }
        }
    }

    fn wait(&mut self, timeout: Duration) -> std::process::ExitStatus {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status;
            }
            assert!(Instant::now() < deadline, "server did not exit");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// One HTTP/1.1 request on a new connection; returns the status and the raw body.
fn http(
    addr: SocketAddr,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (u16, String) {
    let mut s = TcpStream::connect(addr).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    s.write_all(request(method, path, token, body).as_bytes())
        .unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).unwrap();
    let status = out[9..12].parse().unwrap();
    let body = out
        .split_once("\r\n\r\n")
        .map(|(_, b)| b.to_owned())
        .unwrap_or_default();
    (status, body)
}

fn request(method: &str, path: &str, token: Option<&str>, body: Option<Value>) -> String {
    let body = body.map(|b| b.to_string()).unwrap_or_default();
    let auth = token
        .map(|t| format!("Authorization: Bearer {t}\r\n"))
        .unwrap_or_default();
    format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\n{auth}Content-Type: application/json\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

/// Waits until `/readyz` answers 200: the store answers and permissions are loaded.
fn wait_ready(addr: SocketAddr) {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let (status, body) = http(addr, "GET", "/readyz", None, None);
        if status == 200 {
            return;
        }
        assert!(Instant::now() < deadline, "not ready: {status} {body}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Reads from `s` until `needle` appears; panics on timeout or end of stream.
fn read_until(s: &mut TcpStream, seen: &mut String, needle: &str) {
    let mut buf = [0u8; 4096];
    while !seen.contains(needle) {
        let n = s.read(&mut buf).expect("read");
        assert!(n > 0, "stream ended before {needle:?}: {seen}");
        seen.push_str(&String::from_utf8_lossy(&buf[..n]));
    }
}

#[test]
fn serves_postgres_and_stops_on_sigterm() {
    let Some(url) = test_url() else { return };
    let dir = scratch("run");
    let schema = schema_name();
    std::fs::write(dir.join("tokens"), format!("{TOKEN},alice\n")).unwrap();
    let config = dir.join("api-server.toml");
    std::fs::write(
        &config,
        format!(
            "listen = \"127.0.0.1:0\"\n\
             [auth]\ntoken_file = \"tokens\"\nadmins = [\"alice\"]\n\
             [store]\nurl = {url:?}\nschema = \"{schema}\"\nmax_connections = 4\n\
             [log]\nlevel = \"info\"\nformat = \"json\"\n"
        ),
    )
    .unwrap();

    let mut server = Server::start(&config);
    let listening = server.log("listening", Duration::from_secs(30));
    let addr: SocketAddr = listening["addr"].as_str().unwrap().parse().unwrap();
    assert_eq!(listening["tls"], false);
    // Watches below are served by the cache, which follows Postgres with one watch per kind,
    // including the internal kind of service account tokens.
    let mut kinds: Vec<String> = (0..11)
        .map(|_| {
            let ready = server.log("watch cache ready", Duration::from_secs(30));
            ready["kind"].as_str().unwrap().to_owned()
        })
        .collect();
    kinds.sort();
    assert_eq!(
        kinds,
        [
            "ApiKey",
            "ApiKeyHash",
            "ClusterRole",
            "ClusterRoleBinding",
            "Model",
            "Namespace",
            "Provider",
            "Role",
            "RoleBinding",
            "ServiceAccount",
            "ServiceAccountToken",
        ]
    );

    wait_ready(addr);
    assert_eq!(http(addr, "GET", "/apis/core/v1/namespaces", None, None).0, 401);
    let (status, body) = http(addr, "GET", "/apis/core/v1/namespaces/default", Some(TOKEN), None);
    assert_eq!(status, 200, "the default namespace exists: {body}");

    // A watch, then a change it sees.
    let mut watch = TcpStream::connect(addr).unwrap();
    watch.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    watch
        .write_all(
            request(
                "GET",
                "/apis/core/v1/namespaces/default/models?watch=true",
                Some(TOKEN),
                None,
            )
            .as_bytes(),
        )
        .unwrap();
    let mut seen = String::new();
    read_until(&mut watch, &mut seen, "\r\n\r\n");
    assert!(seen.starts_with("HTTP/1.1 200"), "{seen}");

    let model = json!({
        "apiVersion": "core/v1",
        "kind": "Model",
        "metadata": { "name": "chat" },
        "spec": { "task": "chat", "targets": [{ "provider": { "name": "up", "model": "m" } }] },
    });
    let (status, body) = http(
        addr,
        "POST",
        "/apis/core/v1/namespaces/default/models",
        Some(TOKEN),
        Some(model),
    );
    assert_eq!(status, 201, "{body}");
    read_until(&mut watch, &mut seen, "\"ADDED\"");

    // SIGTERM: the watch ends, the process exits cleanly.
    let kill = Command::new("kill")
        .args(["-TERM", &server.child.id().to_string()])
        .status()
        .unwrap();
    assert!(kill.success());
    let mut rest = String::new();
    watch
        .read_to_string(&mut rest)
        .expect("the watch ends at shutdown");
    let status = server.wait(Duration::from_secs(15));
    assert!(status.success(), "exit status {status}");

    // What was written is in Postgres, in the configured schema.
    let again = Server::start(&config);
    let addr: SocketAddr = again.log("listening", Duration::from_secs(30))["addr"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let (status, body) = http(
        addr,
        "GET",
        "/apis/core/v1/namespaces/default/models/chat",
        Some(TOKEN),
        None,
    );
    assert_eq!(status, 200, "{body}");
    drop(again);

    drop_schema(&url, &schema);
    let _ = std::fs::remove_dir_all(dir);
}

fn run(args: &[&str]) -> (Option<i32>, String, String) {
    let out = Command::new(BIN).args(args).output().unwrap();
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn bad_arguments_and_configs_exit_2() {
    let (code, stdout, _) = run(&["--version"]);
    assert_eq!(code, Some(0));
    assert!(stdout.starts_with("mola-api-server "), "{stdout}");

    let (code, _, stderr) = run(&[]);
    assert_eq!(code, Some(2));
    assert!(
        stderr.contains("--config is required") && stderr.contains("usage"),
        "{stderr}"
    );

    let dir = scratch("bad");
    let (code, _, stderr) = run(&["--config", dir.join("missing.toml").to_str().unwrap()]);
    assert_eq!(code, Some(2));
    assert!(stderr.contains("missing.toml"), "{stderr}");

    let config = dir.join("typo.toml");
    std::fs::write(
        &config,
        "[auth]\ntoken_file = \"t\"\n[store]\nurl = \"postgres://x\"\nshema = \"a\"\n",
    )
    .unwrap();
    let (code, _, stderr) = run(&["--config", config.to_str().unwrap()]);
    assert_eq!(code, Some(2));
    assert!(stderr.contains("shema"), "{stderr}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn startup_failures_exit_1_before_connecting() {
    let dir = scratch("startup");
    let config = dir.join("api-server.toml");
    // The token file is checked before the store is contacted.
    std::fs::write(
        &config,
        "[auth]\ntoken_file = \"missing-tokens\"\n[store]\nurl = \"postgres://127.0.0.1:1/x\"\n[log]\nformat = \"json\"\n",
    )
    .unwrap();
    let (code, stdout, _) = run(&["--config", config.to_str().unwrap()]);
    assert_eq!(code, Some(1));
    assert!(stdout.contains("missing-tokens"), "{stdout}");

    std::fs::write(dir.join("tokens"), "t,alice\n").unwrap();
    std::fs::write(
        &config,
        "[auth]\ntoken_file = \"tokens\"\n[store]\nurl = \"mysql://127.0.0.1/x\"\n[log]\nformat = \"json\"\n",
    )
    .unwrap();
    let (code, stdout, _) = run(&["--config", config.to_str().unwrap()]);
    assert_eq!(code, Some(1));
    assert!(stdout.contains("only postgres"), "{stdout}");
    let _ = std::fs::remove_dir_all(dir);
}

/// Forwards connections on `port` to `upstream` from now on, on background threads. Setting
/// the returned flag makes every connection go silent without closing, like a dead network.
fn forward(port: u16, upstream: String) -> Arc<AtomicBool> {
    let listener = std::net::TcpListener::bind(("127.0.0.1", port)).expect("port taken meanwhile");
    let silent = Arc::new(AtomicBool::new(false));
    let flag = silent.clone();
    std::thread::spawn(move || {
        for client in listener.incoming() {
            let Ok(client) = client else { continue };
            let Ok(server) = TcpStream::connect(&upstream) else {
                continue;
            };
            for (mut from, mut to) in [
                (client.try_clone().unwrap(), server.try_clone().unwrap()),
                (server, client),
            ] {
                let flag = flag.clone();
                std::thread::spawn(move || {
                    let mut buf = [0u8; 16 * 1024];
                    loop {
                        let n = match from.read(&mut buf) {
                            Ok(0) | Err(_) => break,
                            Ok(n) => n,
                        };
                        while flag.load(Ordering::SeqCst) {
                            std::thread::sleep(Duration::from_millis(50));
                        }
                        if to.write_all(&buf[..n]).is_err() {
                            break;
                        }
                    }
                    let _ = to.shutdown(std::net::Shutdown::Both);
                });
            }
        }
    });
    silent
}

/// A port nothing listens on, for now.
fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn write_config(dir: &Path, url: &str, schema: &str) -> PathBuf {
    std::fs::write(dir.join("tokens"), format!("{TOKEN},alice\n")).unwrap();
    let config = dir.join("api-server.toml");
    std::fs::write(
        &config,
        format!(
            "listen = \"127.0.0.1:0\"\n[auth]\ntoken_file = \"tokens\"\nadmins = [\"alice\"]\n\
             [store]\nurl = {url:?}\nschema = \"{schema}\"\n[log]\nformat = \"json\"\n"
        ),
    )
    .unwrap();
    config
}

#[test]
fn waits_for_postgres_that_starts_later() {
    let Some(url) = test_url() else { return };
    // The same database, reached through a port that is closed until the proxy opens it.
    let (head, tail) = url.split_once('@').expect("user@host in the URL");
    let (upstream, path) = tail.split_once('/').expect("/database in the URL");
    let port = free_port();
    let late_url = format!("{head}@127.0.0.1:{port}/{path}");
    let dir = scratch("late");
    let schema = schema_name() + "l";
    let config = write_config(&dir, &late_url, &schema);
    let text = std::fs::read_to_string(&config).unwrap();
    std::fs::write(
        &config,
        text.replace("[store]\n", "[store]\nop_timeout_ms = 500\n"),
    )
    .unwrap();
    let server = Server::start(&config);

    let first = server.log("startup step failed; retrying", Duration::from_secs(30));
    assert_eq!(first["step"], "connect to the store");
    assert_eq!(first["attempt"], 1);
    assert_eq!(first["retry_in_ms"], 1000);
    let second = server.log("startup step failed; retrying", Duration::from_secs(10));
    assert_eq!(second["attempt"], 2);
    assert_eq!(second["retry_in_ms"], 2000);

    let silent = forward(port, upstream.replace("localhost", "127.0.0.1"));
    let listening = server.log("listening", Duration::from_secs(15));
    let addr: SocketAddr = listening["addr"].as_str().unwrap().parse().unwrap();
    wait_ready(addr);
    let (status, body) = http(addr, "GET", "/apis/core/v1/namespaces/default", Some(TOKEN), None);
    assert_eq!(status, 200, "{body}");

    // The database goes silent: requests fail within op_timeout_ms instead of hanging.
    silent.store(true, Ordering::SeqCst);
    let started = Instant::now();
    let (status, body) = http(addr, "GET", "/apis/core/v1/namespaces/default", Some(TOKEN), None);
    assert_eq!(status, 503, "{body}");
    assert!(
        body.contains("Unavailable") && body.contains("within 500ms"),
        "{body}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "took {:?}",
        started.elapsed()
    );
    assert_eq!(http(addr, "GET", "/readyz", None, None).0, 503);
    // Back again: the server recovers without a restart.
    silent.store(false, Ordering::SeqCst);
    let (status, body) = http(addr, "GET", "/apis/core/v1/namespaces/default", Some(TOKEN), None);
    assert_eq!(status, 200, "{body}");

    drop(server);
    drop_schema(&url, &schema);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn watch_cache_can_be_turned_off() {
    let Some(url) = test_url() else { return };
    let dir = scratch("no-cache");
    let schema = schema_name() + "n";
    let config = write_config(&dir, &url, &schema);
    let text = std::fs::read_to_string(&config).unwrap();
    std::fs::write(&config, format!("{text}[watch_cache]\nenabled = false\n")).unwrap();
    let mut server = Server::start(&config);
    let listening = server.log("listening", Duration::from_secs(30));
    let addr: SocketAddr = listening["addr"].as_str().unwrap().parse().unwrap();
    // Ready once permissions are loaded: every kind they are built from is cached.
    wait_ready(addr);

    // Watches still work, straight from Postgres.
    let mut watch = TcpStream::connect(addr).unwrap();
    watch.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    watch
        .write_all(request("GET", "/apis/core/v1/namespaces?watch=true", Some(TOKEN), None).as_bytes())
        .unwrap();
    let mut seen = String::new();
    read_until(&mut watch, &mut seen, "\"default\"");

    sigterm(&server);
    let status = server.wait(Duration::from_secs(15));
    assert!(status.success(), "exit status {status}");
    // The output ends with the process. Only the kinds permissions are built from are
    // cached.
    let lines: Vec<Value> = server.logs.iter().collect();
    assert!(lines.iter().any(|l| l["message"] == "stopped"), "{lines:?}");
    let mut cached: Vec<&str> = lines
        .iter()
        .filter(|l| l["message"] == "watch cache ready")
        .map(|l| l["kind"].as_str().unwrap())
        .collect();
    cached.sort_unstable();
    assert_eq!(
        cached,
        [
            "ClusterRole",
            "ClusterRoleBinding",
            "Role",
            "RoleBinding",
            "ServiceAccount",
            "ServiceAccountToken",
        ],
        "{lines:?}"
    );
    drop(server);
    drop_schema(&url, &schema);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn sigterm_while_waiting_for_postgres_exits_0() {
    let dir = scratch("waiting");
    let config = write_config(&dir, "postgres://u:p@127.0.0.1:1/db", "unused");
    let mut server = Server::start(&config);
    server.log("startup step failed; retrying", Duration::from_secs(30));
    // During the 2 second wait after the second try.
    let second = server.log("startup step failed; retrying", Duration::from_secs(5));
    assert_eq!(second["retry_in_ms"], 2000);
    sigterm(&server);
    let status = server.wait(Duration::from_secs(1));
    assert!(status.success(), "exit status {status}");
    server.log("stopped", Duration::from_secs(1));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn wrong_store_settings_are_not_retried() {
    let dir = scratch("no-retry");
    for (url, expect) in [
        ("postgres://u:p@127.0.0.1:1/db?sslmode=require", "sslmode=require"),
        ("postgres://u:p@127.0.0.1:1/db?sslmode=bogus", "sslmode"),
    ] {
        let config = write_config(&dir, url, "unused");
        let started = Instant::now();
        let (code, stdout, _) = run(&["--config", config.to_str().unwrap()]);
        assert_eq!(code, Some(1), "{stdout}");
        assert!(stdout.contains(expect), "{stdout}");
        assert!(!stdout.contains("retrying"), "{stdout}");
        assert!(started.elapsed() < Duration::from_secs(5));
    }
    let config = write_config(&dir, "postgres://u:p@127.0.0.1:1/db", "Bad-Schema");
    let (code, stdout, _) = run(&["--config", config.to_str().unwrap()]);
    assert_eq!(code, Some(1));
    assert!(
        stdout.contains("invalid schema name") && !stdout.contains("retrying"),
        "{stdout}"
    );
    let _ = std::fs::remove_dir_all(dir);
}

fn sigterm(server: &Server) {
    let kill = Command::new("kill")
        .args(["-TERM", &server.child.id().to_string()])
        .status()
        .unwrap();
    assert!(kill.success());
}

#[test]
fn postgres_that_never_answers_times_out_and_sigterm_still_works() {
    // Accepts connections and keeps them open without a word.
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = silent.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let mut held = Vec::new();
        for conn in silent.incoming() {
            held.push(conn);
        }
    });
    let dir = scratch("silent");
    let config = write_config(&dir, &format!("postgres://u:p@127.0.0.1:{port}/db"), "unused");
    let mut server = Server::start(&config);
    let failed = server.log("startup step failed; retrying", Duration::from_secs(20));
    assert_eq!(failed["error"], "no answer within 10s");
    assert_eq!(failed["attempt"], 1);
    // In the middle of the second try, which hangs too.
    std::thread::sleep(Duration::from_millis(1500));
    sigterm(&server);
    let status = server.wait(Duration::from_secs(1));
    assert!(status.success(), "exit status {status}");
    let _ = std::fs::remove_dir_all(dir);
}

/// The server's address once it is listening and ready.
fn ready_addr(server: &Server) -> SocketAddr {
    let addr = server.log("listening", Duration::from_secs(30))["addr"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    wait_ready(addr);
    addr
}

fn api(addr: SocketAddr, method: &str, path: &str, token: &str, body: Option<Value>) -> (u16, Value) {
    let (status, body) = http(addr, method, &format!("/apis/core/v1{path}"), Some(token), body);
    let body = serde_json::from_str(&body).unwrap_or(Value::String(body));
    (status, body)
}

#[test]
fn permissions_over_postgres() {
    let Some(url) = test_url() else { return };
    let dir = scratch("rbac");
    let schema = schema_name() + "r";
    let config = write_config(&dir, &url, &schema);
    std::fs::write(dir.join("tokens"), format!("{TOKEN},alice\nbob-token,bob,dev\n")).unwrap();
    let server = Server::start(&config);
    let addr = ready_addr(&server);

    // Only the configured admin may do anything at first.
    let (status, body) = api(
        addr,
        "POST",
        "/namespaces",
        "bob-token",
        Some(json!({
            "apiVersion": "core/v1", "kind": "Namespace", "metadata": { "name": "team" }, "spec": {}
        })),
    );
    assert_eq!(status, 403, "{body}");
    let (status, body) = api(
        addr,
        "POST",
        "/namespaces",
        TOKEN,
        Some(json!({
            "apiVersion": "core/v1", "kind": "Namespace", "metadata": { "name": "team" }, "spec": {}
        })),
    );
    assert_eq!(status, 201, "{body}");
    assert_eq!(
        api(addr, "GET", "/namespaces/team/models", "bob-token", None).0,
        404
    );
    // The built-in roles are stored and readable.
    let (status, body) = api(addr, "GET", "/clusterroles/view", TOKEN, None);
    assert_eq!(status, 200, "{body}");

    // Group dev may read team, and the next request already says so.
    let binding = |name: &str, role: &str, subject: Value| {
        json!({
            "apiVersion": "core/v1",
            "kind": "RoleBinding",
            "metadata": { "name": name },
            "spec": { "roleRef": { "kind": "ClusterRole", "name": role }, "subjects": [subject] },
        })
    };
    let devs = binding("devs", "view", json!({ "kind": "Group", "name": "dev" }));
    let (status, body) = api(addr, "POST", "/namespaces/team/rolebindings", TOKEN, Some(devs));
    assert_eq!(status, 201, "{body}");
    assert_eq!(
        api(addr, "GET", "/namespaces/team/models", "bob-token", None).0,
        200
    );
    let (status, list) = api(addr, "GET", "/namespaces", "bob-token", None);
    assert_eq!(status, 200);
    assert_eq!(list["items"].as_array().unwrap().len(), 1, "{list}");
    assert_eq!(list["items"][0]["metadata"]["name"], "team");
    let model = json!({
        "apiVersion": "core/v1",
        "kind": "Model",
        "metadata": { "name": "chat" },
        "spec": { "task": "chat", "targets": [{ "provider": { "name": "up", "model": "m" } }] },
    });
    let (status, body) = api(
        addr,
        "POST",
        "/namespaces/team/models",
        "bob-token",
        Some(model.clone()),
    );
    assert_eq!(status, 403, "{body}");

    // A service account for product code: a token, a binding, and it writes.
    let sa = json!({ "apiVersion": "core/v1", "kind": "ServiceAccount", "metadata": { "name": "bot" }, "spec": {} });
    assert_eq!(
        api(addr, "POST", "/namespaces/team/serviceaccounts", TOKEN, Some(sa)).0,
        201
    );
    let (status, issued) = api(
        addr,
        "POST",
        "/namespaces/team/serviceaccounts/bot/tokens",
        TOKEN,
        None,
    );
    assert_eq!(status, 201, "{issued}");
    let sa_token = issued["token"].as_str().unwrap().to_owned();
    let id = issued["metadata"]["name"].as_str().unwrap().to_owned();
    let bot = binding("bot", "edit", json!({ "kind": "ServiceAccount", "name": "bot" }));
    assert_eq!(
        api(addr, "POST", "/namespaces/team/rolebindings", TOKEN, Some(bot)).0,
        201
    );
    let (status, body) = api(addr, "POST", "/namespaces/team/models", &sa_token, Some(model));
    assert_eq!(status, 201, "{body}");
    drop(server);
    // The token is stored as a hash only, in the object and in the change history.
    let rows = stored_tokens(&url, &schema);
    assert_eq!(rows.len(), 2, "{rows:?}");
    for row in &rows {
        assert!(!row.contains(&sa_token) && row.contains("hash"), "{row}");
    }

    // After a restart: the same permissions, and the token still works until revoked.
    let server = Server::start(&config);
    let addr = ready_addr(&server);
    assert_eq!(
        api(addr, "GET", "/namespaces/team/models/chat", &sa_token, None).0,
        200
    );
    assert_eq!(
        api(addr, "GET", "/namespaces/team/models/chat", "bob-token", None).0,
        200
    );
    let path = format!("/namespaces/team/serviceaccounts/bot/tokens/{id}");
    assert_eq!(api(addr, "DELETE", &path, TOKEN, None).0, 200);
    assert_eq!(
        api(addr, "GET", "/namespaces/team/models/chat", &sa_token, None).0,
        401
    );

    // An ApiKey's key, checked by a service account with the dispatcher role.
    let (status, created) = api(
        addr,
        "POST",
        "/namespaces/team/apikeys",
        TOKEN,
        Some(json!({
            "apiVersion": "core/v1", "kind": "ApiKey", "metadata": { "name": "svc" }, "spec": { "models": ["*"] }
        })),
    );
    assert_eq!(status, 201, "{created}");
    let key = created["key"].as_str().unwrap().to_owned();
    let sa = json!({ "apiVersion": "core/v1", "kind": "ServiceAccount", "metadata": { "name": "dispatcher" }, "spec": {} });
    assert_eq!(
        api(addr, "POST", "/namespaces/team/serviceaccounts", TOKEN, Some(sa)).0,
        201
    );
    let crb = json!({
        "apiVersion": "core/v1",
        "kind": "ClusterRoleBinding",
        "metadata": { "name": "dispatcher" },
        "spec": {
            "roleRef": { "kind": "ClusterRole", "name": "dispatcher" },
            "subjects": [{ "kind": "ServiceAccount", "name": "dispatcher", "namespace": "team" }],
        },
    });
    assert_eq!(api(addr, "POST", "/clusterrolebindings", TOKEN, Some(crb)).0, 201);
    let (_, issued) = api(
        addr,
        "POST",
        "/namespaces/team/serviceaccounts/dispatcher/tokens",
        TOKEN,
        None,
    );
    let dispatcher = issued["token"].as_str().unwrap().to_owned();
    let (status, hashes) = api(addr, "GET", "/apikeyhashes", &dispatcher, None);
    assert_eq!(status, 200, "{hashes}");
    assert_eq!(hashes["items"].as_array().unwrap().len(), 1, "{hashes}");
    let (status, review) = api(
        addr,
        "POST",
        "/apikeyreviews",
        &dispatcher,
        Some(json!({ "key": key })),
    );
    assert_eq!(status, 200, "{review}");
    assert_eq!(review["status"]["authenticated"], true, "{review}");
    assert_eq!(review["status"]["apiKey"]["name"], "svc");
    drop(server);
    // Postgres has the key's hash, never the key.
    let dump = all_objects(&url, &schema);
    assert!(!dump.contains(&key[8..]), "the key is stored");
    assert!(dump.contains(hashes["items"][0]["spec"]["sha256"].as_str().unwrap()));

    drop_schema(&url, &schema);
    let _ = std::fs::remove_dir_all(dir);
}

/// Every stored object and change, as JSON text.
fn all_objects(url: &str, schema: &str) -> String {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let (client, conn) = tokio_postgres::connect(url, tokio_postgres::NoTls).await.unwrap();
        tokio::spawn(conn);
        let rows = client
            .query(
                &format!(
                    "SELECT object::text FROM {schema}.resources \
                     UNION ALL SELECT object::text FROM {schema}.changes"
                ),
                &[],
            )
            .await
            .unwrap();
        rows.iter()
            .map(|r| r.get::<_, String>(0))
            .collect::<Vec<_>>()
            .join("\n")
    })
}

/// The stored token objects, as JSON text.
fn stored_tokens(url: &str, schema: &str) -> Vec<String> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let (client, conn) = tokio_postgres::connect(url, tokio_postgres::NoTls).await.unwrap();
        tokio::spawn(conn);
        client
            .query(
                &format!(
                    "SELECT object::text FROM {schema}.resources WHERE kind = 'ServiceAccountToken' \
                     UNION ALL SELECT object::text FROM {schema}.changes WHERE kind = 'ServiceAccountToken'"
                ),
                &[],
            )
            .await
            .unwrap()
            .iter()
            .map(|r| r.get(0))
            .collect()
    })
}
