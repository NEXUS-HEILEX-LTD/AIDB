//! End-to-end tests of the `aidb` binary: data commands, backups and TLS serving
//!
//! Every run uses a temporary data directory and a temporary HOME, so nothing touches the
//! user's ~/.aidb.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use aidb_core::{AgentId, MemoryObject, ScopeId};
use tempfile::TempDir;

const AIDB: &str = env!("CARGO_BIN_EXE_aidb");

/// Run `aidb` with a temporary HOME
fn aidb(home: &Path, args: &[&str]) -> Output {
    Command::new(AIDB)
        .args(args)
        .env("HOME", home)
        .env_remove("AIDB_DATA_DIR")
        .env_remove("AIDB_ADMIN_TOKEN")
        .output()
        .expect("run aidb")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn path(p: &Path) -> &str {
    p.to_str().unwrap()
}

#[test]
fn test_help_lists_the_commands() {
    let home = TempDir::new().unwrap();
    let output = aidb(home.path(), &["--help"]);
    assert!(output.status.success());
    let help = stdout(&output);
    for command in [
        "start",
        "stats",
        "export",
        "import",
        "backup",
        "restore-pitr",
        "wal-checkpoint",
        "repair",
    ] {
        assert!(
            help.contains(command),
            "{} missing from:\n{}",
            command,
            help
        );
    }
}

#[test]
fn test_import_stats_export_backup_and_restore() {
    let home = TempDir::new().unwrap();
    let work = TempDir::new().unwrap();
    let data = work.path().join("data");
    let restored = work.path().join("restored");

    let init = aidb(home.path(), &["--data-dir", path(&data), "init"]);
    assert!(init.status.success(), "{}", stderr(&init));

    // Import two memories written as JSON Lines
    let import_file = work.path().join("in.jsonl");
    let mut lines = String::new();
    for text in ["first fact", "second fact"] {
        let memory = MemoryObject::text(ScopeId::global(), AgentId::new(), text);
        lines.push_str(&serde_json::to_string(&memory).unwrap());
        lines.push('\n');
    }
    std::fs::write(&import_file, lines).unwrap();
    let import = aidb(
        home.path(),
        &[
            "--data-dir",
            path(&data),
            "import",
            "-f",
            path(&import_file),
        ],
    );
    assert!(import.status.success(), "{}", stderr(&import));
    assert!(
        stdout(&import).contains("Imported: 2"),
        "{}",
        stdout(&import)
    );

    let stats = aidb(home.path(), &["--data-dir", path(&data), "stats"]);
    assert!(stats.status.success(), "{}", stderr(&stats));
    assert!(stdout(&stats).contains("Live:     2"), "{}", stdout(&stats));
    let status = aidb(home.path(), &["--data-dir", path(&data), "status"]);
    assert!(
        stdout(&status).contains("Memories: 2 live"),
        "{}",
        stdout(&status)
    );

    let export_file = work.path().join("out.jsonl");
    let export = aidb(
        home.path(),
        &[
            "--data-dir",
            path(&data),
            "export",
            "-o",
            path(&export_file),
        ],
    );
    assert!(export.status.success(), "{}", stderr(&export));
    assert_eq!(
        std::fs::read_to_string(&export_file)
            .unwrap()
            .lines()
            .count(),
        2
    );

    // Back up, verify, restore elsewhere
    let backup = work.path().join("backup.aidb");
    let made = aidb(
        home.path(),
        &["--data-dir", path(&data), "backup", "-o", path(&backup)],
    );
    assert!(made.status.success(), "{}", stderr(&made));
    let verified = aidb(home.path(), &["verify-backup", "-i", path(&backup)]);
    assert!(
        stdout(&verified).contains("PASSED"),
        "{}",
        stdout(&verified)
    );
    let restore = aidb(
        home.path(),
        &[
            "--data-dir",
            path(&restored),
            "restore",
            "-i",
            path(&backup),
        ],
    );
    assert!(restore.status.success(), "{}", stderr(&restore));
    let stats = aidb(home.path(), &["--data-dir", path(&restored), "stats"]);
    assert!(stdout(&stats).contains("Live:     2"), "{}", stdout(&stats));

    // A non-empty target needs --force, and the failure is an error exit
    let refused = aidb(
        home.path(),
        &["--data-dir", path(&data), "restore", "-i", path(&backup)],
    );
    assert!(!refused.status.success());
    assert!(
        stderr(&refused).contains("not empty"),
        "{}",
        stderr(&refused)
    );

    // Nothing was written under the (temporary) home directory
    assert!(!home.path().join(".aidb").exists());
}

#[test]
fn test_start_needs_both_tls_files() {
    let home = TempDir::new().unwrap();
    let data = TempDir::new().unwrap();
    let output = aidb(
        home.path(),
        &[
            "--data-dir",
            path(data.path()),
            "start",
            "--port",
            "0",
            "--tls-cert",
            "cert.pem",
        ],
    );
    assert!(!output.status.success());
    assert!(stderr(&output).contains("--tls-key"), "{}", stderr(&output));
}

/// A running server, killed when the test ends
struct Server {
    child: Child,
    port: u16,
    log: PathBuf,
}

impl Server {
    /// Start a server on a port the system picks, and wait until it reports the port
    ///
    /// Choosing a free port here instead would race with the other tests: before the server
    /// binds it, the port can be taken, or still be held by a process that is just starting.
    fn start(home: &Path, data: &Path, token: &str, args: &[&str]) -> Self {
        let log = home.join("server.log");
        let output = std::fs::File::create(&log).unwrap();
        let child = Command::new(AIDB)
            .args(["--data-dir", path(data), "start", "--port", "0"])
            .args(args)
            .env("HOME", home)
            .env("AIDB_ADMIN_TOKEN", token)
            .env_remove("AIDB_DATA_DIR")
            .stdout(output.try_clone().unwrap())
            .stderr(output)
            .spawn()
            .unwrap();
        let mut server = Self {
            child,
            port: 0,
            log,
        };
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let log = server.log();
            if let Some(port) = listening_port(&log) {
                server.port = port;
                return server;
            }
            let exited = server.child.try_wait().unwrap();
            assert!(exited.is_none(), "server exited:\n{}", log);
            assert!(Instant::now() < deadline, "server did not start:\n{}", log);
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn log(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The port in the server's "Listening on http://127.0.0.1:PORT" log line, once it is complete
fn listening_port(log: &str) -> Option<u16> {
    let (_, rest) = log.split_once("Listening on http")?;
    let (line, _) = rest.split_once('\n')?;
    let (_, port) = line.rsplit_once(':')?;
    port.trim().parse().ok()
}

/// Generate a self-signed certificate for localhost with the openssl command, if present
fn self_signed_cert(dir: &Path) -> Option<(PathBuf, PathBuf)> {
    let config = dir.join("cert.cnf");
    std::fs::write(
        &config,
        "[req]\ndistinguished_name = dn\nx509_extensions = leaf\nprompt = no\n\
         [dn]\nCN = localhost\n\
         [leaf]\nbasicConstraints = critical, CA:FALSE\n\
         keyUsage = critical, digitalSignature, keyEncipherment\n\
         extendedKeyUsage = serverAuth\nsubjectAltName = DNS:localhost, IP:127.0.0.1\n",
    )
    .unwrap();
    let (cert, key) = (dir.join("cert.pem"), dir.join("key.pem"));
    let status = Command::new("openssl")
        .args([
            "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "2",
        ])
        .arg("-keyout")
        .arg(&key)
        .arg("-out")
        .arg(&cert)
        .arg("-config")
        .arg(&config)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .ok()?;
    status.success().then_some((cert, key))
}

#[tokio::test]
async fn test_tls_server_answers_https() {
    let home = TempDir::new().unwrap();
    let work = TempDir::new().unwrap();
    let Some((cert, key)) = self_signed_cert(work.path()) else {
        eprintln!("openssl is not available: skipping the TLS test");
        return;
    };

    let server = Server::start(
        home.path(),
        &work.path().join("data"),
        "tls-test-admin-token-0123456789",
        &["--tls-cert", path(&cert), "--tls-key", path(&key)],
    );
    let port = server.port;

    // A client that trusts only the self-signed certificate
    let mut roots = tokio_rustls::rustls::RootCertStore::empty();
    let pem = std::fs::read(&cert).unwrap();
    for der in rustls_pemfile::certs(&mut &pem[..]) {
        roots.add(der.unwrap()).unwrap();
    }
    let provider = Arc::new(tokio_rustls::rustls::crypto::aws_lc_rs::default_provider());
    let config = tokio_rustls::rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let connector = tokio_rustls::TlsConnector::from(Arc::new(config));
    let tcp = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    let name = tokio_rustls::rustls::pki_types::ServerName::try_from("localhost").unwrap();
    let mut tls = connector.connect(name, tcp).await.expect("TLS handshake");

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    tls.write_all(b"GET /api/health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let mut response = Vec::new();
    let _ = tls.read_to_end(&mut response).await;
    let response = String::from_utf8_lossy(&response);
    assert!(response.starts_with("HTTP/1.1 200"), "{}", response);
    assert!(response.contains("healthy"), "{}", response);

    // Plain HTTP on the TLS port gets no HTTP answer
    let mut plain = TcpStream::connect(("127.0.0.1", port)).unwrap();
    plain
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    plain
        .write_all(b"GET /api/health HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .unwrap();
    let mut buffer = [0u8; 64];
    let read = plain.read(&mut buffer).unwrap_or(0);
    assert!(!String::from_utf8_lossy(&buffer[..read]).starts_with("HTTP/1.1 200"));
}

#[test]
fn test_an_invalid_embedding_model_stops_the_server() {
    let home = TempDir::new().unwrap();
    let data = TempDir::new().unwrap();
    let output = aidb(
        home.path(),
        &[
            "--data-dir",
            path(data.path()),
            "start",
            "--port",
            "0",
            "--embedding-model",
            "openia/text-embedding-3-small",
        ],
    );
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("Unknown embedding provider"),
        "{}",
        stderr(&output)
    );
}

/// One plain HTTP/1.1 request; returns the status code and body
fn http(port: u16, method: &str, path: &str, token: &str, body: &str) -> (u16, String) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    let request = format!(
        "{} {} HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {}\r\n\
         Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        method,
        path,
        token,
        body.len(),
        body
    );
    stream.write_all(request.as_bytes()).unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    let status = response[9..12].parse().unwrap();
    let body = response
        .split_once("\r\n\r\n")
        .map(|(_, b)| b.to_string())
        .unwrap_or_default();
    (status, body)
}

#[test]
fn test_server_embeds_memories_with_a_configured_model() {
    let home = TempDir::new().unwrap();
    let data = TempDir::new().unwrap();
    let token = "embedding-test-admin-token-0123";
    let server = Server::start(
        home.path(),
        data.path(),
        token,
        &["--embedding-model", "mock/16"],
    );
    let port = server.port;

    let (status, created) = http(
        port,
        "POST",
        "/api/v1/memories",
        token,
        r#"{"scope_id": "global", "content": "the quarterly budget"}"#,
    );
    assert_eq!(status, 200, "{}", created);
    assert!(created.contains(r#""embedded":true"#), "{}", created);

    // The mock provider embeds equal text equally: the memory is its own nearest neighbour
    let (status, found) = http(
        port,
        "POST",
        "/api/v1/memories/search",
        token,
        r#"{"query": "the quarterly budget", "threshold": 0.99}"#,
    );
    assert_eq!(status, 200, "{}", found);
    assert!(found.contains("the quarterly budget"), "{}", found);
}

/// Send one raw request and return the whole response (status line, headers and body)
fn raw_response(port: u16, request: &str) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream.write_all(request.as_bytes()).unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    response
}

#[cfg(unix)]
#[test]
fn test_server_sends_security_headers_and_stops_cleanly_on_sigterm() {
    let home = TempDir::new().unwrap();
    let data = TempDir::new().unwrap();
    let mut server = Server::start(
        home.path(),
        data.path(),
        "shutdown-test-admin-token-0123456789",
        &[],
    );

    let response = raw_response(
        server.port,
        "GET /api/health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
    )
    .to_lowercase();
    assert!(response.starts_with("http/1.1 200"), "{}", response);
    for header in [
        "x-frame-options: deny",
        "x-content-type-options: nosniff",
        "referrer-policy: no-referrer",
        "content-security-policy: default-src 'self'",
    ] {
        assert!(
            response.contains(header),
            "missing {:?} in {}",
            header,
            response
        );
    }

    // SIGTERM: the server stops accepting, drains and exits with success
    let pid = server.child.id().to_string();
    let killed = Command::new("kill").args(["-TERM", &pid]).status().unwrap();
    assert!(killed.success());
    let deadline = Instant::now() + Duration::from_secs(20);
    let status = loop {
        if let Some(status) = server.child.try_wait().unwrap() {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "server did not stop after SIGTERM"
        );
        std::thread::sleep(Duration::from_millis(100));
    };
    assert!(status.success(), "exit status {:?}", status);
    let logs = server.log();
    assert!(logs.contains("Server stopped"), "{}", logs);
}
