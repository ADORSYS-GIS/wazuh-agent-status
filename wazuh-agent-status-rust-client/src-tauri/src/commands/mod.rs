pub mod ai_commands;

use crate::agent::{AgentManager, AgentState, AgentStatus};
use crate::config::AppConfig;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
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
/// (ADR-0003). Returns `true` if the toast was shown.
///
/// Clicking the toast raises/focuses the app window and emits an
/// `os-reminder-focus` event carrying the target category, which the frontend
/// listens for to navigate to the Compliance view and drill into the check.
///
/// macOS only delivers notifications from Developer ID–signed app bundles,
/// which the client is not yet (ADORSYS-GIS/wazuh#2282). We still attempt the
/// notification on macOS and report the real result, so signed/dev builds can
/// post toasts while unsigned builds fall back to the in-app banner (and, via
/// the client's "claim only on delivered" logic, don't consume the daily quota).
#[cfg(not(target_os = "macos"))]
#[tauri::command]
pub fn notify_os_reminder(
    app: tauri::AppHandle,
    title: String,
    body: String,
    category: Option<String>,
) -> bool {
    use tauri::{Emitter, Manager};

    let mut n = notify_rust::Notification::new();
    n.summary(&title).body(&body).auto_icon();
    // Windows toast display and click routing require an AppUserModelID that is
    // registered for the app (the bundle identifier the installer registers).
    // Without it WinRT falls back to PowerShell's AUMID, which is unreliable.
    #[cfg(windows)]
    n.app_id("com.adorsys.wazuh.agent.status");
    // Make the toast clickable: the body (and an "Open" action where the
    // platform renders one) navigates to the check on click.
    n.action("default", "Open");

    let handle = match n.show() {
        Ok(h) => h,
        Err(e) => {
            log::warn!("OS reminder toast could not be shown: {e}");
            return false;
        }
    };

    // wait_for_response blocks until the toast is clicked or closed; run it on
    // a background task so showing a toast never blocks the command handler.
    tauri::async_runtime::spawn(async move {
        let _ = handle.wait_for_response(
            |resp: &notify_rust::NotificationResponse| {
                let navigate = resp.is_default_action()
                    || matches!(resp, notify_rust::NotificationResponse::Action(key) if key == "Open");
                if !navigate {
                    return;
                }
                if let Some(window) = app.get_webview_window("main") {
                    let _ = window.set_decorations(true);
                    let _ = window.unminimize();
                    let _ = window.show();
                    let _ = window.set_focus();
                }
                let _ = app.emit("os-reminder-focus", serde_json::json!({ "category": category }));
            },
        );
    });

    true
}

#[cfg(target_os = "macos")]
#[tauri::command]
pub fn notify_os_reminder(
    _app: tauri::AppHandle,
    title: String,
    body: String,
    _category: Option<String>,
) -> bool {
    // macOS only delivers notifications from a Developer ID–signed app bundle,
    // which the client is not yet (ADORSYS-GIS/wazuh#2282). Like the update
    // scripts, post via `osascript` so the toast still shows in Notification
    // Center without signing. Caveat: this path can't capture a click, so
    // toast-click navigation on macOS only becomes possible once the app is
    // signed; the in-app banner remains the fully interactive fallback.
    std::process::Command::new("osascript")
        .arg("-e")
        .arg(format!(
            "display notification {body:?} with title {title:?}"
        ))
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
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
    /// Days left before a failing grace-period check (OS update / restart,
    /// ADR-0003) counts against compliance. Only set by the gateway while the
    /// check is failing and still inside its grace period.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grace_remaining_days: Option<u32>,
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

fn gateway_http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(|e| format!("Failed to build HTTP client: {}", e))
}

fn generate_nonce() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let pid = std::process::id();
    let count = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!("{:x}-{:x}-{:x}", pid, nanos, count)
}

fn compute_hmac_proof(agent_key: &str, agent_id: &str, timestamp: u64, nonce: &str) -> String {
    let message = format!("{}:{}:{}", agent_id, timestamp, nonce);
    let mut mac =
        Hmac::<Sha256>::new_from_slice(agent_key.as_bytes()).expect("HMAC key length is valid");
    mac.update(message.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

#[tauri::command]
pub async fn fetch_compliance(
    config: State<'_, AppConfig>,
    manager: State<'_, Arc<AgentManager>>,
    agent_id: String,
    status_filter: Option<String>,
    mandatory: Option<bool>,
    category: Option<String>,
) -> Result<ComplianceReport, String> {
    let state = manager.get_state();
    if state.agent_key.is_empty() {
        return Err(
            "No agent authentication key available. The agent may not be enrolled.".to_string(),
        );
    }

    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let nonce = generate_nonce();
    let proof = compute_hmac_proof(&state.agent_key, &agent_id, timestamp, &nonce);

    let base = config.gateway_url.trim_end_matches('/');
    let url = format!("{}/agents/{}/compliance", base, agent_id);

    log::debug!("Fetching compliance from: {}", url);

    let client = gateway_http_client()?;

    let mut req = client
        .get(&url)
        .header("x-agent-proof", &proof)
        .header("x-agent-timestamp", timestamp.to_string())
        .header("x-agent-nonce", &nonce);

    if let Some(ref s) = status_filter {
        req = req.query(&[("status", s.as_str())]);
    }
    if let Some(m) = mandatory {
        req = req.query(&[("mandatory", m)]);
    }
    if let Some(ref c) = category {
        req = req.query(&[("category", c.as_str())]);
    }

    let resp = req
        .send()
        .await
        .map_err(|e| format!("Failed to fetch compliance: {}", e))?;

    if !resp.status().is_success() {
        let status_code = resp.status();
        let body = resp.text().await.unwrap_or_default();
        let error_message = if body.is_empty() {
            format!("Gateway returned HTTP {}", status_code)
        } else {
            // Try to extract error field from JSON response
            if let Ok(val) = serde_json::from_str::<serde_json::Value>(&body) {
                val.get("error")
                    .and_then(|e| e.as_str())
                    .map(|s| s.to_string())
                    .unwrap_or(body)
            } else {
                body
            }
        };
        return Err(error_message);
    }

    let report: ComplianceReport = resp
        .json()
        .await
        .map_err(|e| format!("Failed to parse compliance report: {}", e))?;

    Ok(report)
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
    fn test_generate_nonce() {
        let n1 = generate_nonce();
        let n2 = generate_nonce();
        assert!(!n1.is_empty());
        assert!(!n2.is_empty());
        assert_ne!(n1, n2);
    }

    #[test]
    fn test_compute_hmac_proof() {
        let key = "secret-agent-key";
        let agent_id = "007";
        let timestamp = 1700000000;
        let nonce = generate_nonce();

        let proof1 = compute_hmac_proof(key, agent_id, timestamp, &nonce);
        let proof2 = compute_hmac_proof(key, agent_id, timestamp, &nonce);
        assert_eq!(proof1, proof2);
        assert_eq!(proof1.len(), 64); // SHA256 hex string

        // Changing key alters proof
        let proof_diff = compute_hmac_proof("other-key", agent_id, timestamp, &nonce);
        assert_ne!(proof1, proof_diff);
    }

    #[test]
    fn test_gateway_http_client_creation() {
        assert!(gateway_http_client().is_ok());
    }

    #[test]
    fn test_compliance_report_serde() {
        let report = ComplianceReport {
            agent_id: "001".to_string(),
            agent_name: "test-agent".to_string(),
            os: "linux".to_string(),
            score: 85,
            compliance_status: "passed".to_string(),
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
                    grace_remaining_days: None,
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
