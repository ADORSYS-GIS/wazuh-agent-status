//! Local OS update / restart readiness detection (ADR-0009).
//!
//! Re-implements the two helm SCA checks (`adorsys_baseline_{linux,macos}.yml`,
//! checks 90001/90002 and 90200/90201) in the privileged server so the client
//! can remind the user from a fresh, local signal instead of the gateway.
//!
//! # Fail-safe contract
//! Every command failure (binary absent, spawn error, timeout, empty output)
//! yields "not outstanding". We never alarm the user because of our own probe
//! failure (ADR-0009 consequences/risks). Log with `tracing::warn!` instead.

use crate::models::OsChecksState;
use std::path::Path;
use std::process::Command;
use tracing::warn;

/// Run the native per-OS checks. Fail-safe on error.
pub fn check_system() -> OsChecksState {
    check_for_os()
}

#[cfg(target_os = "linux")]
fn check_for_os() -> OsChecksState {
    OsChecksState {
        updates_outstanding: updates_outstanding_linux(),
        restart_outstanding: restart_outstanding_linux(),
    }
}

#[cfg(target_os = "macos")]
fn check_for_os() -> OsChecksState {
    let output = run("softwareupdate", &["-l"]).unwrap_or_default();
    let outdated = sofwareupdate_has_labels(&output);
    let restart = sofwareupdate_needs_restart(&output) || boot_older_than_7d();
    OsChecksState {
        updates_outstanding: outdated,
        restart_outstanding: restart,
    }
}

#[cfg(target_os = "windows")]
fn check_for_os() -> OsChecksState {
    OsChecksState::default() // Windows skipped initially (ADR-0009)
}

// ── Linux ─────────────────────────────────────────────────────────────────────

#[cfg(target_os = "linux")]
fn updates_outstanding_linux() -> bool {
    if command_exists("apt-get") {
        if let Some(out) = run("apt-get", &["-s", "-o", "Debug::NoLocking=true", "upgrade"]) {
            return apt_has_updates(&out);
        }
        return false; // apt-get present but failed -> fail safe
    }
    if command_exists("dnf") {
        if let Some(exit) = run_exit("dnf", &["-q", "check-update"]) {
            return dnf_exit_has_updates(exit);
        }
        return false;
    }
    if command_exists("zypper") {
        if let Some(out) = run("zypper", &["-q", "lu"]) {
            return zypper_has_updates(&out);
        }
        return false;
    }
    warn!("os_check: no supported package manager found on Linux");
    false
}

#[cfg(target_os = "linux")]
fn restart_outstanding_linux() -> bool {
    if Path::new("/var/run/reboot-required").exists() {
        return true;
    }
    if command_exists("needs-restarting")
            && run_exit("needs-restarting", &["-r"]).is_some_and(|exit| exit != Some(0))
        {
            // Exit code != 0 means a restart is required.
            return true;
        }
        if read_uptime_seconds().is_some_and(uptime_over_7d) {
            return true;
        }
        false
}

/// Parse `/proc/uptime`: first field is seconds since boot, may be fractional.
#[cfg(target_os = "linux")]
fn read_uptime_seconds() -> Option<u64> {
    let content = std::fs::read_to_string("/proc/uptime").ok()?;
    content
        .split_whitespace()
        .next()?
        .split('.')
        .next()?
        .parse::<u64>()
        .ok()
}

// ── Command helpers ───────────────────────────────────────────────────────────

/// Runs a command, returns Some(stdout) on success or None on spawn failure.
/// Blocking; callers wrap this in `spawn_blocking` (see manager::run_os_check).
fn run(cmd: &str, args: &[&str]) -> Option<String> {
    match Command::new(cmd).args(args).output() {
        Ok(o) => Some(String::from_utf8_lossy(&o.stdout).into_owned()),
        Err(e) => {
            warn!(cmd = %cmd, error = %e, "os_check: command failed");
            None
        }
    }
}

/// Runs a command, returns Some(exit code) on success or None on spawn failure.
fn run_exit(cmd: &str, args: &[&str]) -> Option<Option<i32>> {
    match Command::new(cmd).args(args).output() {
        Ok(o) => Some(o.status.code()),
        Err(e) => {
            warn!(cmd = %cmd, error = %e, "os_check: command failed");
            None
        }
    }
}

fn command_exists(cmd: &str) -> bool {
    // `command -v` exits 0 when found, non-zero (1) when not. Only treat it as
    // present when the probe itself succeeded AND the binary resolved.
    run_exit("sh", &["-c", &format!("command -v {cmd}")]) == Some(Some(0))
}

// ── macOS ─────────────────────────────────────────────────────────────────────

#[cfg(target_os = "macos")]
fn boot_older_than_7d() -> bool {
    match Command::new("sysctl").args(["-n", "kern.boottime"]).output() {
        Ok(o) => {
            let raw = String::from_utf8_lossy(&o.stdout);
            parse_kern_boottime(&raw)
                .map(|boot_epoch| now_epoch().saturating_sub(boot_epoch) >= 604800)
                .unwrap_or(false)
        }
        Err(e) => {
            warn!(error = %e, "os_check: sysctl kern.boottime failed");
            false
        }
    }
}

#[cfg(target_os = "macos")]
fn now_epoch() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Extract the `sec = N` field from `sysctl -n kern.boottime` output, e.g.
/// `{ sec = 1651234567 0 } Sun Apr 24 2026`.
#[cfg(target_os = "macos")]
fn parse_kern_boottime(raw: &str) -> Option<u64> {
    let inner = raw.split('=').nth(1)?;
    inner.split_whitespace().next()?.parse::<u64>().ok()
}

// ── Pure, testable parsers ────────────────────────────────────────────────────

/// grep -c ^Inst on `apt-get -s upgrade`: any "Inst" line means updates.
pub fn apt_has_updates(stdout: &str) -> bool {
    stdout.lines().any(|l| l.starts_with("Inst"))
}

/// `dnf -q check-update` exits 100 when updates are available.
pub fn dnf_exit_has_updates(exit: Option<i32>) -> bool {
    exit == Some(100)
}

/// `zypper -q lu` lists available updates as lines starting with `v`.
pub fn zypper_has_updates(stdout: &str) -> bool {
    stdout.lines().any(|l| l.trim_start().starts_with('v'))
}

pub fn uptime_over_7d(seconds: u64) -> bool {
    seconds >= 604800
}

/// `softwareupdate -l` shows a `Label:` line for each available update.
pub fn sofwareupdate_has_labels(stdout: &str) -> bool {
    stdout.contains("Label:")
}

/// `softwareupdate -l` shows `Action: restart` when a reboot is needed.
pub fn sofwareupdate_needs_restart(stdout: &str) -> bool {
    let lower = stdout.to_lowercase();
    lower.contains("action: restart") || lower.contains("action:re-start")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apt_parsing() {
        assert!(apt_has_updates("Inst libfoo\n"));
        assert!(!apt_has_updates("Reading package lists...\n"));
        assert!(!apt_has_updates(""));
    }

    #[test]
    fn dnf_and_zypper() {
        assert!(dnf_exit_has_updates(Some(100)));
        assert!(!dnf_exit_has_updates(Some(0)));
        assert!(!dnf_exit_has_updates(None));
        assert!(zypper_has_updates("v kernel-default\n"));
        assert!(!zypper_has_updates("S | Name\n"));
    }

    #[test]
    fn uptime_boundary() {
        assert!(uptime_over_7d(604800));
        assert!(!uptime_over_7d(604799));
    }

    #[test]
    fn macos_parsing() {
        assert!(sofwareupdate_has_labels("   Label: macOS Big Sur\n"));
        assert!(!sofwareupdate_has_labels("Software Update Tool\n"));
        assert!(sofwareupdate_needs_restart("   Action: restart\n"));
        assert!(!sofwareupdate_needs_restart("   Action: none\n"));
    }

    #[test]
    fn command_exists_ignores_nonzero_exit() {
        // A binary that exists -> true; one that does not exist -> false
        // (regression: previously the probe always returned .is_some(), so a
        // missing command was wrongly treated as present and then run, logging
        // "command failed: No such file or directory").
        assert!(command_exists("sh"));
        assert!(!command_exists("definitely-not-a-real-binary-12345"));
    }
}