use rusqlite::Connection;
use serial_test::serial;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use wazuh_agent_status_rust_server::config::{AgentPaths, Config};
use wazuh_agent_status_rust_server::manager::AgentManager;
use wazuh_agent_status_rust_server::server::TcpServer;

async fn read_line_timeout<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut tokio::io::Lines<R>,
) -> String {
    tokio::time::timeout(Duration::from_secs(5), reader.next_line())
        .await
        .expect("socket read timed out")
        .expect("socket read error")
        .expect("connection closed unexpectedly")
}

#[tokio::test]
#[serial]
async fn test_server_invalid_command() {
    let (_manager, addr) = setup_test_server().await;

    let stream = TcpStream::connect(&addr).await.unwrap();
    let (mut reader_raw, mut writer) = tokio::io::split(stream);

    writer.write_all(b"UNKNOWN_COMMAND\n").await.unwrap();

    let mut reader = BufReader::new(&mut reader_raw).lines();
    let line = read_line_timeout(&mut reader).await;
    assert_eq!(line, "ERROR: Unknown command: UNKNOWN_COMMAND");
}

#[tokio::test]
#[serial]
async fn test_server_large_payload() {
    let (_manager, addr) = setup_test_server().await;

    let mut stream = TcpStream::connect(&addr).await.unwrap();
    // Send 2KB of data (exceeds 1024 limit)
    let large_data = vec![b'A'; 2048];
    let _ = stream.write_all(&large_data).await;
    let _ = stream.write_all(b"\n").await;

    // Server should close connection or error out
    let mut reader = BufReader::new(&mut stream).lines();
    let res = tokio::time::timeout(Duration::from_secs(5), reader.next_line()).await;
    if let Ok(Ok(Some(line))) = res {
        assert!(line.contains("ERROR"));
    }
}

#[tokio::test]
#[serial]
async fn test_server_concurrent_clients() {
    let (_manager, addr) = setup_test_server().await;

    let mut handles = vec![];
    for _ in 0..10 {
        // Increased to 10 for better stress
        let addr_clone = addr.clone();
        handles.push(tokio::spawn(async move {
            let mut stream = TcpStream::connect(addr_clone)
                .await
                .expect("Failed to connect");
            stream.write_all(b"get-version\n").await.unwrap();
            let mut reader = BufReader::new(&mut stream).lines();
            let line = read_line_timeout(&mut reader).await;
            assert!(line.contains("Version:") || line.contains("Unknown"));
        }));
    }

    for h in handles {
        h.await.unwrap();
    }
}

#[tokio::test]
#[serial]
async fn test_server_subscribe_logs() {
    let (_manager, addr) = setup_test_server().await;

    let stream = TcpStream::connect(&addr).await.unwrap();
    let (mut reader_raw, mut writer) = tokio::io::split(stream);

    writer.write_all(b"subscribe-logs\n").await.unwrap();

    let mut reader = BufReader::new(&mut reader_raw).lines();
    let line = read_line_timeout(&mut reader).await;
    assert!(line.starts_with("LOG_LINE:"));
    // The stream closes after the error line since the log file doesn't exist in tests
}

#[tokio::test]
#[serial]
async fn test_server_get_version() {
    let (_manager, addr) = setup_test_server().await;

    let mut stream = TcpStream::connect(&addr).await.unwrap();
    stream.write_all(b"get-version\n").await.unwrap();

    let mut reader = BufReader::new(&mut stream).lines();
    let line = read_line_timeout(&mut reader).await;
    assert!(line.starts_with("VERSION_CHECK: "));
}

#[tokio::test]
#[serial]
async fn test_server_subscribe_status() {
    let (_manager, addr) = setup_test_server().await;

    let mut stream = TcpStream::connect(&addr).await.unwrap();
    stream.write_all(b"subscribe-status\n").await.unwrap();

    let mut reader = BufReader::new(&mut stream).lines();
    let initial_line = read_line_timeout(&mut reader).await;
    assert!(initial_line.starts_with("STATUS_UPDATE: "));

    drop(stream); // Disconnect client cleanly
}

#[tokio::test]
#[serial]
async fn test_server_empty_line_and_spaces() {
    let (_manager, addr) = setup_test_server().await;

    let mut stream = TcpStream::connect(&addr).await.unwrap();
    stream.write_all(b"   \n\nget-version\n").await.unwrap();

    let mut reader = BufReader::new(&mut stream).lines();
    let line = read_line_timeout(&mut reader).await;
    assert!(line.starts_with("VERSION_CHECK: "));
}

#[tokio::test]
#[serial]
async fn test_server_get_compliance_missing_db() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing").join("sca.db");
    let missing_display = missing.display().to_string();
    let (_manager, addr) = setup_test_server_with_sca(missing).await;

    let mut stream = TcpStream::connect(&addr).await.unwrap();
    stream.write_all(b"get-compliance\n").await.unwrap();

    let mut reader = BufReader::new(&mut stream).lines();
    let line = read_line_timeout(&mut reader).await;
    assert_eq!(
        line,
        format!("ERROR: SCA database not found: {missing_display}")
    );
}

#[tokio::test]
#[serial]
async fn test_server_get_compliance_valid_db() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("sca.db");
    let conn = Connection::open(&db).unwrap();
    conn.execute_batch(
        "CREATE TABLE sca_policy (id TEXT PRIMARY KEY, name TEXT);
         CREATE TABLE sca_check (id TEXT PRIMARY KEY, policy_id TEXT, name TEXT, result TEXT, rationale TEXT, remediation TEXT);
         INSERT INTO sca_policy VALUES ('adorsys_baseline_linux', 'Company Baseline Linux');
         INSERT INTO sca_policy VALUES ('cis_debian10', 'CIS');
         INSERT INTO sca_policy VALUES ('adorsysXbaselineXother', 'Wildcard policy');
         INSERT INTO sca_check VALUES ('90008', 'adorsys_baseline_linux', 'SSH PermitRootLogin disabled', 'Passed', 'r', 'rem');
         INSERT INTO sca_check VALUES ('9001', 'cis_debian10', 'CIS check', 'Failed', 'r', 'rem');
         INSERT INTO sca_check VALUES ('9002', 'adorsysXbaselineXother', 'Wildcard check', 'Failed', 'r', 'rem');",
    )
    .unwrap();
    drop(conn);

    let (_manager, addr) = setup_test_server_with_sca(db).await;

    let mut stream = TcpStream::connect(&addr).await.unwrap();
    stream.write_all(b"get-compliance\n").await.unwrap();

    let mut reader = BufReader::new(&mut stream).lines();
    let line = read_line_timeout(&mut reader).await;
    let json = line
        .strip_prefix("COMPLIANCE_REPORT: ")
        .expect("compliance response prefix");
    let report: serde_json::Value = serde_json::from_str(json).unwrap();
    assert_eq!(report["total_passed_count"], 1);
    assert_eq!(report["total_failed_count"], 0);
    assert_eq!(report["score"], 100);
    assert_eq!(report["categories"].as_array().unwrap().len(), 1);
    assert_eq!(report["categories"][0]["name"], "SSH hardening");
    assert_eq!(
        report["categories"][0]["checks"][0]["title"],
        "SSH PermitRootLogin disabled"
    );
}

// ── Helpers ───────────────────────────────────────────────────────────────────

async fn setup_test_server() -> (Arc<AgentManager>, String) {
    setup_test_server_with_sca(AgentPaths::native().sca_db).await
}

async fn setup_test_server_with_sca(sca_db: PathBuf) -> (Arc<AgentManager>, String) {
    // Find a free port by binding to 0
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("Failed to bind port 0");
    let addr = listener.local_addr().expect("Failed to get local addr");
    let addr_str = addr.to_string();
    drop(listener); // Release it so the server can bind to it

    // Give OS a tiny moment to release
    tokio::time::sleep(Duration::from_millis(10)).await;

    let config = Arc::new(Config {
        listen_addr: addr_str.clone(),
        max_connections: 20,
        self_healing: false,
        poll_interval: Duration::from_millis(50),
        ..Config::default()
    });
    let mut paths = AgentPaths::native();
    paths.sca_db = sca_db;
    let paths = Arc::new(paths);
    let manager = Arc::new(AgentManager::new(Arc::clone(&config), Arc::clone(&paths)));

    let server = TcpServer::new(addr_str.clone(), Arc::clone(&manager));

    tokio::spawn(async move {
        let _ = server.start().await;
    });

    // Wait for server to start
    let mut retry = 0;
    while retry < 10 {
        if TcpStream::connect(&addr_str).await.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        retry += 1;
    }

    (manager, addr_str)
}
