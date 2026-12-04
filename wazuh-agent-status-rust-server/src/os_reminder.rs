//! Self-contained OS update & restart reminder scheduler and native prompt
//! runner (ADR-0009).
//!
//! Runs inside the privileged background server (`wazuh-agent-status-rust-server`)
//! so reminders fire on schedule (Friday mornings and once after 7 days) even
//! when the client WebView is minimized, hidden to the tray, or closed.
//!
//! Kept strictly separate from application version updates (`check_and_auto_update`).

use crate::models::OsChecksState;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::process::Command;
use tracing::{debug, info, warn};

const SEVEN_DAYS_SECS: u64 = 7 * 24 * 60 * 60;
const REMINDER_SCRIPT_TIMEOUT: Duration = Duration::from_secs(900);

/// Exit codes returned by `adorsys-os-reminder.sh`.
const EXIT_ACTION_COMPLETED: i32 = 0;
const EXIT_REMIND_LATER: i32 = 10;
const EXIT_USER_CANCELLED: i32 = 11;
const EXIT_NO_ACTIVE_SESSION: i32 = 20;

/// Which OS maintenance notification should be shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReminderKind {
    UpdatesOnly,
    RestartOnly,
    Both,
    SevenDayOverdue,
}

/// Static copy and action button labels for a reminder notification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReminderPrompt {
    pub kind: ReminderKind,
    pub state_arg: &'static str,
    pub title: &'static str,
    pub body: &'static str,
    pub primary_label: &'static str,
    pub secondary_label: &'static str,
}

impl ReminderKind {
    /// Return the exact notification copy and dual-button labels per ADR-0009.
    ///
    /// The notification *title* is the same brand constant for every OS
    /// reminder state ("Adorsys wazuh security alert"); the distinction between
    /// `Updates only` / `Restart only` / `Both` / `Seven-day notice` is carried
    /// in the `body` plus the primary action label.
    #[must_use]
    pub const fn prompt(self) -> ReminderPrompt {
        match self {
            Self::UpdatesOnly => ReminderPrompt {
                kind: self,
                state_arg: "updates",
                title: "Adorsys wazuh security alert",
                body: "Your computer has pending operating system updates. Install them to ensure your device has the latest security fixes and improvements.",
                primary_label: "Update now",
                secondary_label: "Remind me later",
            },
            Self::RestartOnly => ReminderPrompt {
                kind: self,
                state_arg: "restart",
                title: "Adorsys wazuh security alert",
                body: "Your computer has not been restarted recently. Restart it to keep it running properly and ensure any changes take effect.",
                primary_label: "Restart now",
                secondary_label: "Remind me later",
            },
            Self::Both => ReminderPrompt {
                kind: self,
                state_arg: "both",
                title: "Adorsys wazuh security alert",
                body: "Your computer has pending operating system updates and needs a restart. Install the updates and restart your computer to keep it secure and up to date.",
                primary_label: "Update now",
                secondary_label: "Remind me later",
            },
            Self::SevenDayOverdue => ReminderPrompt {
                kind: self,
                state_arg: "overdue",
                title: "Adorsys wazuh security alert",
                body: "your computer has pending updates and has not been restarted for more than 7days. please install the updates and restart your computer",
                primary_label: "Update now",
                secondary_label: "Remind me later",
            },
        }
    }
}

/// Calendar and clock fields in local time used for scheduling decisions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalTimeParts {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    /// Weekday where 0 = Sunday .. 5 = Friday .. 6 = Saturday.
    pub weekday: u32,
    pub hour: u32,
}

impl LocalTimeParts {
    /// Format as `YYYY-MM-DD`.
    #[must_use]
    pub fn day_key(self) -> String {
        format!("{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }

    /// True during Friday 09:00–11:59 local time.
    #[must_use]
    pub fn is_friday_morning(self) -> bool {
        self.weekday == 5 && (9..12).contains(&self.hour)
    }
}

/// Persisted reminder episode and schedule state (ADR-0009).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OsReminderState {
    pub first_update_outstanding_epoch: Option<u64>,
    pub first_restart_outstanding_epoch: Option<u64>,
    pub last_friday_notified: Option<String>,
    pub seven_day_notified: bool,
}

/// Reason a notification is due on the current evaluation tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScheduleSlot {
    FridayWeekly,
    SevenDayOverdue,
}

/// A due notification paired with its schedule slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DueReminder {
    pub slot: ScheduleSlot,
    pub prompt: ReminderPrompt,
}

/// Outcome returned by executing the native OS reminder script.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptOutcome {
    /// User chose the primary action and the workflow completed (or rebooted).
    ActionCompleted,
    /// User chose "Remind me later", dismissed the prompt, or cancelled final confirmation.
    RemindLater,
    /// No active GUI session or helper script missing; do not claim the slot.
    NotAvailable,
    /// Primary workflow ran and failed; user was notified of the error.
    Failed,
}

/// Reconcile `state` against the latest `checks` and decide if a native
/// reminder should be shown right now.
///
/// Updates episode start timestamps when checks turn dirty and clears them
/// once resolved so reminders stop and a future occurrence gets a fresh 7-day
/// timer. Does **not** mark Friday/7-day slots as claimed yet; call
/// [`record_delivery`] after the prompt actually reaches the user.
pub fn plan_reminder(
    state: &mut OsReminderState,
    checks: OsChecksState,
    now_epoch: u64,
    local_time: LocalTimeParts,
) -> Option<DueReminder> {
    if checks.updates_outstanding {
        state
            .first_update_outstanding_epoch
            .get_or_insert(now_epoch);
    } else {
        state.first_update_outstanding_epoch = None;
    }

    if checks.restart_outstanding {
        state
            .first_restart_outstanding_epoch
            .get_or_insert(now_epoch);
    } else {
        state.first_restart_outstanding_epoch = None;
    }

    // Everything resolved: stop sending reminders and reset the 7-day escalation
    // guard so a future outstanding episode starts clean.
    if !checks.updates_outstanding && !checks.restart_outstanding {
        state.seven_day_notified = false;
        return None;
    }

    // 1. Weekly Friday morning reminder (09:00–11:59 local time), once per Friday.
    let today = local_time.day_key();
    if local_time.is_friday_morning() && state.last_friday_notified.as_deref() != Some(&today) {
        let kind = match (checks.updates_outstanding, checks.restart_outstanding) {
            (true, true) => ReminderKind::Both,
            (true, false) => ReminderKind::UpdatesOnly,
            (false, true) => ReminderKind::RestartOnly,
            (false, false) => unreachable!(),
        };
        return Some(DueReminder {
            slot: ScheduleSlot::FridayWeekly,
            prompt: kind.prompt(),
        });
    }

    // 2. Additional one-time overdue notice once any active issue is >= 7 days old.
    if !state.seven_day_notified && is_any_overdue(state, now_epoch) {
        return Some(DueReminder {
            slot: ScheduleSlot::SevenDayOverdue,
            prompt: ReminderKind::SevenDayOverdue.prompt(),
        });
    }

    None
}

fn is_any_overdue(state: &OsReminderState, now_epoch: u64) -> bool {
    let update_overdue = state
        .first_update_outstanding_epoch
        .is_some_and(|t| now_epoch.saturating_sub(t) >= SEVEN_DAYS_SECS);
    let restart_overdue = state
        .first_restart_outstanding_epoch
        .is_some_and(|t| now_epoch.saturating_sub(t) >= SEVEN_DAYS_SECS);
    update_overdue || restart_overdue
}

/// Update `state` after attempting to display `due` to the user.
///
/// Only marks the slot as handled when the prompt was actually presented to an
/// active GUI session AND the action either completed or the user deferred
/// (`ActionCompleted` / `RemindLater`). When the prompt never reached an active
/// session (`NotAvailable`) or the primary action ran but failed (`Failed`),
/// the slot remains unclaimed so the reminder can retry on a later tick instead
/// of being silently dropped (ADR-0009).
pub fn record_delivery(
    state: &mut OsReminderState,
    due: DueReminder,
    outcome: PromptOutcome,
    local_time: LocalTimeParts,
) {
    if matches!(outcome, PromptOutcome::NotAvailable | PromptOutcome::Failed) {
        return;
    }

    match due.slot {
        ScheduleSlot::FridayWeekly => {
            state.last_friday_notified = Some(local_time.day_key());
        }
        ScheduleSlot::SevenDayOverdue => {
            state.seven_day_notified = true;
        }
    }
}

/// Load persisted reminder state from disk, falling back to [`Default`] if absent
/// or unreadable.
pub fn load_state(path: &Path) -> OsReminderState {
    match std::fs::read_to_string(path) {
        Ok(raw) => serde_json::from_str(&raw).unwrap_or_else(|e| {
            warn!(path = %path.display(), error = %e, "os_reminder: corrupt state file; starting fresh");
            OsReminderState::default()
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => OsReminderState::default(),
        Err(e) => {
            warn!(path = %path.display(), error = %e, "os_reminder: failed to read state file; starting fresh");
            OsReminderState::default()
        }
    }
}

/// Persist reminder state atomically via temp file + rename.
pub fn save_state(path: &Path, state: &OsReminderState) -> std::io::Result<()> {
    if path.as_os_str().is_empty() {
        return Ok(());
    }
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_string_pretty(state).map_err(std::io::Error::other)?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, json)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

fn current_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(unix)]
pub fn local_time_from_epoch(epoch_secs: u64) -> Option<LocalTimeParts> {
    let time_t = libc::time_t::try_from(epoch_secs).ok()?;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let res = unsafe { libc::localtime_r(&time_t, &mut tm) };
    if res.is_null() {
        return None;
    }
    Some(LocalTimeParts {
        year: tm.tm_year + 1900,
        month: (tm.tm_mon + 1) as u32,
        day: tm.tm_mday as u32,
        weekday: tm.tm_wday as u32,
        hour: tm.tm_hour as u32,
    })
}

#[cfg(not(unix))]
pub fn local_time_from_epoch(_epoch_secs: u64) -> Option<LocalTimeParts> {
    None
}

fn is_effective_root() -> bool {
    #[cfg(unix)]
    {
        unsafe { libc::geteuid() == 0 }
    }
    #[cfg(not(unix))]
    {
        false
    }
}

fn requires_sudo_wrapper(script_path: &Path) -> bool {
    if is_effective_root() {
        return false;
    }
    let s = script_path.to_string_lossy();
    s.starts_with("/var/ossec/") || s.starts_with("/Library/Ossec/")
}

/// Invoke the per-OS native reminder script for `due` and wait for its exit
/// status.
pub async fn run_reminder_script(
    script_path: &Path,
    due: DueReminder,
    checks: OsChecksState,
) -> PromptOutcome {
    if script_path.as_os_str().is_empty() || !script_path.exists() {
        debug!(
            script = %script_path.display(),
            "os_reminder: helper script not present; skipping native prompt"
        );
        return PromptOutcome::NotAvailable;
    }

    let args = vec![
        "--state".to_string(),
        due.prompt.state_arg.to_string(),
        "--updates".to_string(),
        checks.updates_outstanding.to_string(),
        "--restart".to_string(),
        checks.restart_outstanding.to_string(),
        "--title".to_string(),
        due.prompt.title.to_string(),
        "--body".to_string(),
        due.prompt.body.to_string(),
        "--primary-label".to_string(),
        due.prompt.primary_label.to_string(),
        "--secondary-label".to_string(),
        due.prompt.secondary_label.to_string(),
    ];

    let mut cmd = if requires_sudo_wrapper(script_path) {
        let mut c = Command::new("sudo");
        c.arg("-n").arg(script_path.as_os_str()).args(&args);
        c
    } else {
        let mut c = Command::new(script_path.as_os_str());
        c.args(&args);
        c
    };

    #[cfg(unix)]
    cmd.process_group(0);

    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            warn!(script = %script_path.display(), error = %e, "os_reminder: failed to spawn helper script");
            return PromptOutcome::NotAvailable;
        }
    };

    match tokio::time::timeout(REMINDER_SCRIPT_TIMEOUT, child.wait_with_output()).await {
        Ok(Ok(out)) => {
            let code = out.status.code().unwrap_or(1);
            let stderr = String::from_utf8_lossy(&out.stderr);
            if !stderr.trim().is_empty() {
                debug!(stderr = %stderr.trim(), code, "os_reminder helper output");
            }
            match code {
                EXIT_ACTION_COMPLETED => PromptOutcome::ActionCompleted,
                EXIT_REMIND_LATER | EXIT_USER_CANCELLED => PromptOutcome::RemindLater,
                EXIT_NO_ACTIVE_SESSION => PromptOutcome::NotAvailable,
                _ => {
                    warn!(code, stderr = %stderr.trim(), "os_reminder: helper reported failure");
                    PromptOutcome::Failed
                }
            }
        }
        Ok(Err(e)) => {
            warn!(error = %e, "os_reminder: failed waiting on helper script");
            PromptOutcome::Failed
        }
        Err(_) => {
            warn!(
                timeout_secs = REMINDER_SCRIPT_TIMEOUT.as_secs(),
                "os_reminder: helper script timed out"
            );
            PromptOutcome::Failed
        }
    }
}

/// Evaluate the schedule for `checks`, trigger the native OS reminder if due,
/// and persist the resulting state.
///
/// Returns the [`PromptOutcome`] when a reminder was attempted.
pub async fn process_reminders(
    state_file: &Path,
    script_path: &Path,
    checks: OsChecksState,
) -> Option<PromptOutcome> {
    let now_epoch = current_epoch_secs();
    let local_time = local_time_from_epoch(now_epoch)?;

    let mut state = load_state(state_file);
    let prev_state = state.clone();
    let due = plan_reminder(&mut state, checks, now_epoch, local_time);

    let outcome = if let Some(due_reminder) = due {
        info!(
            slot = ?due_reminder.slot,
            kind = ?due_reminder.prompt.kind,
            "os_reminder: triggering native OS reminder"
        );
        let res = run_reminder_script(script_path, due_reminder, checks).await;
        record_delivery(&mut state, due_reminder, res, local_time);
        info!(?res, "os_reminder: prompt outcome recorded");
        Some(res)
    } else {
        None
    };

    if state != prev_state
        && let Err(e) = save_state(state_file, &state)
    {
        // Fall back to temp dir only when the configured directory is unwritable
        // (e.g. unprivileged dev run), keeping production errors visible.
        let fallback = fallback_state_path(state_file);
        warn!(
            path = %state_file.display(),
            fallback = %fallback.display(),
            error = %e,
            "os_reminder: failed to save state; trying fallback path"
        );
        let _ = save_state(&fallback, &state);
    }

    outcome
}

fn fallback_state_path(primary: &Path) -> PathBuf {
    let name = primary
        .file_name()
        .unwrap_or_else(|| std::ffi::OsStr::new("os-reminder-state.json"));
    std::env::temp_dir().join(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn t(year: i32, month: u32, day: u32, weekday: u32, hour: u32) -> LocalTimeParts {
        LocalTimeParts {
            year,
            month,
            day,
            weekday,
            hour,
        }
    }

    #[test]
    fn prompt_copy_and_actions_match_spec() {
        // The OS reminder title is the same brand constant for every state.
        const BRAND_TITLE: &str = "Adorsys wazuh security alert";

        let u = ReminderKind::UpdatesOnly.prompt();
        assert_eq!(u.title, BRAND_TITLE);
        assert_eq!(
            u.body,
            "Your computer has pending operating system updates. Install them to ensure your device has the latest security fixes and improvements."
        );
        assert_eq!(u.primary_label, "Update now");
        assert_eq!(u.secondary_label, "Remind me later");

        let r = ReminderKind::RestartOnly.prompt();
        assert_eq!(r.title, BRAND_TITLE);
        assert_eq!(
            r.body,
            "Your computer has not been restarted recently. Restart it to keep it running properly and ensure any changes take effect."
        );
        assert_eq!(r.primary_label, "Restart now");
        assert_eq!(r.secondary_label, "Remind me later");

        let b = ReminderKind::Both.prompt();
        assert_eq!(b.title, BRAND_TITLE);
        assert_eq!(
            b.body,
            "Your computer has pending operating system updates and needs a restart. Install the updates and restart your computer to keep it secure and up to date."
        );
        assert_eq!(b.primary_label, "Update now");
        assert_eq!(b.secondary_label, "Remind me later");

        let o = ReminderKind::SevenDayOverdue.prompt();
        assert_eq!(o.title, BRAND_TITLE);
        assert_eq!(
            o.body,
            "your computer has pending updates and has not been restarted for more than 7days. please install the updates and restart your computer"
        );
        assert_eq!(o.primary_label, "Update now");
        assert_eq!(o.secondary_label, "Remind me later");
    }

    #[test]
    fn friday_window_fires_once_per_friday_and_respects_remind_later() {
        let mut state = OsReminderState::default();
        let checks = OsChecksState {
            updates_outstanding: true,
            restart_outstanding: true,
        };
        let day_secs = 1_780_650_000_u64;

        // Before 09:00 on Friday -> none
        assert!(plan_reminder(&mut state, checks, day_secs, t(2026, 6, 5, 5, 8)).is_none());
        // After 11:59 on Friday -> none
        assert!(plan_reminder(&mut state, checks, day_secs, t(2026, 6, 5, 5, 12)).is_none());
        // Non-Friday at 09:30 -> none
        assert!(plan_reminder(&mut state, checks, day_secs, t(2026, 6, 4, 4, 9)).is_none());

        // Friday 09:00 -> fires Both
        let fri = t(2026, 6, 5, 5, 9);
        let due = plan_reminder(&mut state, checks, day_secs, fri).expect("Friday should fire");
        assert_eq!(due.slot, ScheduleSlot::FridayWeekly);
        assert_eq!(due.prompt.kind, ReminderKind::Both);

        // User selects Remind me later -> does not re-fire later that Friday
        record_delivery(&mut state, due, PromptOutcome::RemindLater, fri);
        assert!(plan_reminder(&mut state, checks, day_secs + 3600, t(2026, 6, 5, 5, 10)).is_none());

        // Next Friday (still < 7 days if e.g. 6 days? No, 7 days later: test Friday weekly
        // after seven-day already claimed)
        state.seven_day_notified = true;
        let next_fri = t(2026, 6, 12, 5, 9);
        let due_next = plan_reminder(&mut state, checks, day_secs + 7 * 86_400, next_fri)
            .expect("Next Friday should fire again");
        assert_eq!(due_next.slot, ScheduleSlot::FridayWeekly);
    }

    #[test]
    fn no_active_session_does_not_claim_slot() {
        let mut state = OsReminderState::default();
        let checks = OsChecksState {
            updates_outstanding: true,
            restart_outstanding: false,
        };
        let fri = t(2026, 6, 5, 5, 9);
        let due = plan_reminder(&mut state, checks, 1_000_000, fri).unwrap();
        record_delivery(&mut state, due, PromptOutcome::NotAvailable, fri);

        // Still eligible at 10:00 because user never saw the prompt
        let retry = plan_reminder(&mut state, checks, 1_003_600, t(2026, 6, 5, 5, 10));
        assert!(retry.is_some());
    }

    #[test]
    fn failed_action_does_not_claim_seven_day_slot() {
        // Regression: a primary action that ran but FAILED (e.g. apt lock held)
        // must not mark the 7-day overdue slot as handled, so the reminder can
        // retry on a later tick instead of being silently dropped.
        let mut state = OsReminderState::default();
        let checks = OsChecksState {
            updates_outstanding: true,
            restart_outstanding: false,
        };
        let t0 = 1_000_000_u64;
        // First-outstanding recorded + 7 days pass -> overdue due.
        let due = plan_reminder(&mut state, checks, t0, t(2026, 6, 1, 1, 10));
        assert!(due.is_none());
        let overdue = plan_reminder(
            &mut state,
            checks,
            t0 + SEVEN_DAYS_SECS,
            t(2026, 6, 8, 1, 10),
        )
        .expect("7-day overdue should fire");

        // Update failed -> slot stays open.
        record_delivery(
            &mut state,
            overdue,
            PromptOutcome::Failed,
            t(2026, 6, 8, 1, 10),
        );
        assert!(
            !state.seven_day_notified,
            "failed action must not claim the slot"
        );

        // A later tick (still same episode, still overdue) can fire again.
        let retry = plan_reminder(
            &mut state,
            checks,
            t0 + SEVEN_DAYS_SECS + 3600,
            t(2026, 6, 8, 2, 10),
        );
        assert!(
            retry.is_some(),
            "overdue should retry after a failed action"
        );

        // Whereas a successful completion does claim it.
        record_delivery(
            &mut state,
            retry.unwrap(),
            PromptOutcome::ActionCompleted,
            t(2026, 6, 8, 2, 10),
        );
        assert!(state.seven_day_notified);
    }

    #[test]
    fn seven_day_overdue_fires_once_and_resets_when_resolved() {
        let mut state = OsReminderState::default();
        let checks = OsChecksState {
            updates_outstanding: false,
            restart_outstanding: true,
        };
        let t0 = 1_000_000_u64;
        // Monday: recorded first outstanding
        assert!(plan_reminder(&mut state, checks, t0, t(2026, 6, 1, 1, 10)).is_none());
        // 6 days 23h later -> not yet overdue
        assert!(
            plan_reminder(
                &mut state,
                checks,
                t0 + SEVEN_DAYS_SECS - 1,
                t(2026, 6, 8, 1, 9)
            )
            .is_none()
        );

        // Exactly 7 days later -> overdue fires
        let mon_next = t(2026, 6, 8, 1, 10);
        let due = plan_reminder(&mut state, checks, t0 + SEVEN_DAYS_SECS, mon_next)
            .expect("7-day overdue should fire");
        assert_eq!(due.slot, ScheduleSlot::SevenDayOverdue);
        assert_eq!(due.prompt.kind, ReminderKind::SevenDayOverdue);
        record_delivery(&mut state, due, PromptOutcome::RemindLater, mon_next);

        // Same episode -> does not fire again
        assert!(
            plan_reminder(
                &mut state,
                checks,
                t0 + SEVEN_DAYS_SECS + 86_400,
                t(2026, 6, 9, 2, 10)
            )
            .is_none()
        );

        // Issue resolved -> stops reminding & clears timestamps
        let clean = OsChecksState::default();
        assert!(
            plan_reminder(
                &mut state,
                clean,
                t0 + SEVEN_DAYS_SECS + 90_000,
                t(2026, 6, 9, 2, 11)
            )
            .is_none()
        );
        assert!(state.first_restart_outstanding_epoch.is_none());
        assert!(!state.seven_day_notified);

        // New episode starts later -> does not fire immediately, needs 7 fresh days
        let new_t0 = t0 + 10 * 86_400;
        assert!(plan_reminder(&mut state, checks, new_t0, t(2026, 6, 11, 4, 10)).is_none());
        assert!(
            plan_reminder(
                &mut state,
                checks,
                new_t0 + SEVEN_DAYS_SECS,
                t(2026, 6, 18, 4, 10)
            )
            .is_some()
        );
    }

    #[test]
    fn state_persistence_round_trip() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("sub").join("os-reminder-state.json");

        assert_eq!(load_state(&path), OsReminderState::default());

        let state = OsReminderState {
            first_update_outstanding_epoch: Some(12345),
            first_restart_outstanding_epoch: None,
            last_friday_notified: Some("2026-06-05".to_string()),
            seven_day_notified: true,
        };
        save_state(&path, &state).unwrap();
        assert_eq!(load_state(&path), state);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn run_reminder_script_maps_exit_codes() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempdir().unwrap();
        let due = DueReminder {
            slot: ScheduleSlot::FridayWeekly,
            prompt: ReminderKind::UpdatesOnly.prompt(),
        };
        let checks = OsChecksState {
            updates_outstanding: true,
            restart_outstanding: false,
        };

        // Missing script -> NotAvailable
        assert_eq!(
            run_reminder_script(&dir.path().join("missing.sh"), due, checks).await,
            PromptOutcome::NotAvailable
        );

        let script = dir.path().join("mock-reminder.sh");
        for (exit_code, expected) in [
            (0, PromptOutcome::ActionCompleted),
            (10, PromptOutcome::RemindLater),
            (11, PromptOutcome::RemindLater),
            (20, PromptOutcome::NotAvailable),
            (1, PromptOutcome::Failed),
        ] {
            std::fs::write(&script, format!("#!/bin/sh\nexit {exit_code}\n")).unwrap();
            let mut perms = std::fs::metadata(&script).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&script, perms).unwrap();

            assert_eq!(
                run_reminder_script(&script, due, checks).await,
                expected,
                "exit code {exit_code}"
            );
        }
    }
}
