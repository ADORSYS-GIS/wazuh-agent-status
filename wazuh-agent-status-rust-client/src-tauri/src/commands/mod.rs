pub mod ai_commands;

use crate::agent::{AgentManager, AgentState, AgentStatus};
use crate::config::AppConfig;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tauri::{Emitter, State};

#[tauri::command]
pub fn get_agent_status(manager: State<'_, Arc<AgentManager>>) -> AgentState {
    manager.get_state()
}

#[tauri::command]
pub fn get_config(config: State<'_, AppConfig>) -> AppConfig {
    config.inner().clone()
}

#[cfg(target_os = "windows")]
#[tauri::command]
pub fn notify_update_available(
    app: tauri::AppHandle,
    current_version: String,
    latest_version: String,
) {
    use tauri::Manager;
    use tauri_plugin_notification::NotificationExt;

    let _ = app
        .notification()
        .builder()
        .title("Update available")
        .body(format!(
            "A newer version is available: v{latest_version} (installed: v{current_version})."
        ))
        .show();

    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

#[cfg(not(target_os = "windows"))]
#[tauri::command]
pub fn notify_update_available(
    _app: tauri::AppHandle,
    _current_version: String,
    _latest_version: String,
) {
}

/// Shows a desktop notification reminding the user to update or restart
/// (ADR-0003). Returns `true` if a native notification was sent.
///
/// macOS only delivers notifications from Developer ID–signed app bundles,
/// which the client is not yet (ADORSYS-GIS/wazuh#2282), so on macOS this
/// returns `false` and the app shows its in-app banner instead.
#[cfg(not(target_os = "macos"))]
#[tauri::command]
pub fn notify_os_reminder(app: tauri::AppHandle, title: String, body: String) -> bool {
    use tauri_plugin_notification::NotificationExt;

    app.notification()
        .builder()
        .title(title)
        .body(body)
        .show()
        .is_ok()
}

#[cfg(target_os = "macos")]
#[tauri::command]
pub fn notify_os_reminder(_app: tauri::AppHandle, _title: String, _body: String) -> bool {
    false
}

#[tauri::command]
pub async fn check_for_updates(
    manager: State<'_, Arc<AgentManager>>,
) -> Result<serde_json::Value, String> {
    manager.check_updates().await.map_err(|e| e.to_string())
}

#[tauri::command]
pub fn get_system_metrics(manager: State<'_, Arc<AgentManager>>) -> serde_json::Value {
    let state = manager.get_state();
    serde_json::json!({
        "cpu_usage": state.metrics.cpu_usage,
        "memory_usage": state.metrics.memory_usage,
        "total_memory": state.metrics.total_memory,
        "used_memory": state.metrics.used_memory,
        "agent_running": matches!(state.status, AgentStatus::Active)
    })
}

#[tauri::command]
pub async fn start_update(
    window: tauri::Window,
    manager: State<'_, Arc<AgentManager>>,
    is_prerelease: bool,
) -> Result<(), String> {
    let mut rx = manager
        .run_update(is_prerelease)
        .await
        .map_err(|e| e.to_string())?;

    tauri::async_runtime::spawn(async move {
        while let Some(line) = rx.recv().await {
            let _ = window.emit("update-log", line);
        }
    });

    Ok(())
}

#[tauri::command]
pub async fn start_log_stream(
    window: tauri::Window,
    manager: State<'_, Arc<AgentManager>>,
) -> Result<(), String> {
    let mut rx = manager.stream_logs().await.map_err(|e| e.to_string())?;

    tauri::async_runtime::spawn(async move {
        while let Some(line) = rx.recv().await {
            let _ = window.emit("log-line", line);
        }
    });

    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComplianceCheckResult {
    pub check_id: u32,
    pub title: String,
    pub status: String,
    pub mandatory: bool,
    pub remediation: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComplianceCategory {
    pub name: String,
    pub status: String,
    pub passed_count: usize,
    pub failed_count: usize,
    pub untested_count: usize,
    pub checks: Vec<ComplianceCheckResult>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComplianceReport {
    pub agent_id: String,
    pub agent_name: String,
    pub os: String,
    pub score: u32,
    pub compliance_status: String,
    pub total_passed_count: usize,
    pub total_failed_count: usize,
    pub total_untested_count: usize,
    pub categories: Vec<ComplianceCategory>,
}

fn parse_compliance_line(line: &str) -> Result<ComplianceReport, String> {
    let trimmed = line.trim();
    if let Some(json) = trimmed.strip_prefix("COMPLIANCE_REPORT: ") {
        return serde_json::from_str::<ComplianceReport>(json)
            .map_err(|e| format!("Failed to parse compliance report: {}", e));
    }
    if let Some(message) = trimmed.strip_prefix("ERROR: ") {
        return Err(message.to_string());
    }
    Err(format!("Unexpected compliance response: {trimmed}"))
}

#[tauri::command]
pub async fn fetch_compliance(config: State<'_, AppConfig>) -> Result<ComplianceReport, String> {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

    log::debug!(
        "Fetching local compliance report from server at {}",
        config.server_addr
    );

    let stream = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        tokio::net::TcpStream::connect(&config.server_addr),
    )
    .await
    .map_err(|_| {
        format!(
            "Timed out connecting to local server at {}",
            config.server_addr
        )
    })?
    .map_err(|e| {
        format!(
            "Failed to connect to local server at {}: {}",
            config.server_addr, e
        )
    })?;

    let mut stream = stream;
    stream
        .write_all(b"get-compliance\n")
        .await
        .map_err(|e| format!("Failed to send compliance request: {}", e))?;

    let mut reader = tokio::io::BufReader::new(stream);
    let mut line = String::new();
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        reader.read_line(&mut line),
    )
    .await
    .map_err(|_| "Timed out reading compliance report from local server".to_string())?
    .map_err(|e| format!("Failed to read compliance report: {}", e))?;

    if line.is_empty() {
        return Err("Local server closed the connection without a compliance report".to_string());
    }

    parse_compliance_line(&line)
}

// ── Download Logs ─────────────────────────────────────────────────────────────

/// Write `content` (assembled by the frontend from its in-memory log state)
/// into the user's native Downloads folder.
///
/// Receiving the log content from the frontend avoids any need for the client
/// process to read privileged files (e.g. /var/ossec/logs/ossec.log) directly —
/// the data was already delivered through the privileged server stream.
const MAX_PAYLOAD_SIZE: usize = 50 * 1024 * 1024; // 50MB
const MAX_FILENAME_LEN: usize = 128;

#[tauri::command]
pub async fn download_logs(content: String, filename: String) -> Result<String, String> {
    let dest_dir = dirs::download_dir()
        .ok_or_else(|| "Could not locate standard Downloads folder".to_string())?;
    write_logs_to_dir(content, filename, dest_dir).await
}

pub(crate) async fn write_logs_to_dir(
    content: String,
    filename: String,
    mut dest: std::path::PathBuf,
) -> Result<String, String> {
    if content.len() > MAX_PAYLOAD_SIZE {
        return Err("Payload too large (max 50MB)".to_string());
    }

    let safe_filename = filename.replace(['/', '\\', '\0'], "_");
    let safe_filename = safe_filename.trim_start_matches('.');
    if safe_filename.is_empty() || safe_filename.len() > MAX_FILENAME_LEN {
        return Err("Invalid filename".to_string());
    }

    dest.push(safe_filename);

    tokio::fs::write(&dest, content.as_bytes())
        .await
        .map_err(|e| format!("Failed to write log file to {}: {}", dest.display(), e))?;

    Ok(dest.to_string_lossy().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_download_logs_payload_too_large() {
        let content = "a".repeat(MAX_PAYLOAD_SIZE + 1);
        let res = write_logs_to_dir(content, "test.log".to_string(), std::env::temp_dir()).await;
        assert!(res.is_err());
        assert_eq!(res.unwrap_err(), "Payload too large (max 50MB)");
    }

    #[tokio::test]
    async fn test_download_logs_invalid_filename() {
        let res =
            write_logs_to_dir("test".to_string(), ".".to_string(), std::env::temp_dir()).await;
        assert!(res.is_err());
        assert_eq!(res.unwrap_err(), "Invalid filename");

        let long_name = "a".repeat(MAX_FILENAME_LEN + 1);
        let res = write_logs_to_dir("test".to_string(), long_name, std::env::temp_dir()).await;
        assert!(res.is_err());
        assert_eq!(res.unwrap_err(), "Invalid filename");
    }

    #[tokio::test]
    async fn test_download_logs_sanitization() {
        let mut expected_path = std::env::temp_dir();
        let content = "test content".to_string();
        let filename = "../../../etc/passwd".to_string();

        let res = write_logs_to_dir(content, filename, std::env::temp_dir()).await;
        if let Ok(saved_path) = res {
            // filename replaces / with _
            // ../../../etc/passwd -> .._.._.._etc_passwd
            // trim_start_matches('.') removes leading .. -> _.._.._etc_passwd
            expected_path.push("_.._.._etc_passwd");
            assert_eq!(saved_path, expected_path.to_string_lossy().to_string());

            let _ = tokio::fs::remove_file(expected_path).await;
        }
    }

    #[tokio::test]
    async fn test_download_logs_success() {
        let res = write_logs_to_dir(
            "hello world\n".to_string(),
            "sample_test_download.log".to_string(),
            std::env::temp_dir(),
        )
        .await;
        assert!(res.is_ok());
        let path = res.unwrap();
        let p = std::path::PathBuf::from(&path);
        assert!(p.exists());
        let _ = tokio::fs::remove_file(p).await;
    }

    #[test]
    fn test_parse_compliance_line_ok() {
        let line = r#"COMPLIANCE_REPORT: {"agent_id":"001","agent_name":"test-agent","os":"linux","score":85,"compliance_status":"compliant","total_passed_count":1,"total_failed_count":0,"total_untested_count":0,"categories":[{"name":"Baseline","status":"Passed","passed_count":1,"failed_count":0,"untested_count":0,"checks":[{"check_id":1001,"title":"Check SSH","status":"Passed","mandatory":true,"rationale":"","remediation":"None"}]}]}"#;
        let report = parse_compliance_line(line).unwrap();
        assert_eq!(report.score, 85);
        assert_eq!(report.categories[0].checks[0].check_id, 1001);
    }

    #[test]
    fn test_parse_compliance_line_error() {
        let err = parse_compliance_line("ERROR: SCA database not found").unwrap_err();
        assert_eq!(err, "SCA database not found");
        assert!(parse_compliance_line("nonsense").is_err());
    }

    #[test]
    fn test_compliance_report_serde() {
        let report = ComplianceReport {
            agent_id: "001".to_string(),
            agent_name: "test-agent".to_string(),
            os: "linux".to_string(),
            score: 85,
            compliance_status: "compliant".to_string(),
            total_passed_count: 10,
            total_failed_count: 2,
            total_untested_count: 0,
            categories: vec![ComplianceCategory {
                name: "System".to_string(),
                status: "passed".to_string(),
                passed_count: 10,
                failed_count: 2,
                untested_count: 0,
                checks: vec![ComplianceCheckResult {
                    check_id: 1001,
                    title: "Check SSH".to_string(),
                    status: "passed".to_string(),
                    mandatory: true,
                    remediation: "None".to_string(),
                }],
            }],
        };

        let json = serde_json::to_string(&report).unwrap();
        let deserialized: ComplianceReport = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.agent_id, "001");
        assert_eq!(deserialized.score, 85);
        assert_eq!(deserialized.categories.len(), 1);
        assert_eq!(deserialized.categories[0].checks[0].check_id, 1001);
    }
}
