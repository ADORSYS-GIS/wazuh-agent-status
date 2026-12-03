# ADR-0009: Self-Contained OS Update & Restart Reminders in the Server

> The privileged agent server detects pending OS updates and required restarts locally (no gateway dependency), and the client reminds users on a fixed weekly schedule, with a persistent daily banner and a one-time notice after seven days. The gateway-derived grace/countdown is removed.

## Metadata

| Field             | Value                                                                                    |
| :---------------- | :--------------------------------------------------------------------------------------- |
| **Document ID**   | ADR-0009                                                                                 |
| **Status**        | `Proposed`                                                                               |
| **Date**          | 2026-12-02                                                                               |
| **Deciders**      | Wazuh maintainers                                                                        |
| **Governs**       | `wazuh-agent-status-rust-server/src/os_check.rs`, `models.rs`, `manager.rs`, `config.rs`; `wazuh-agent-status-rust-client/src/utils/osReminders.ts`, `App.tsx`, `types/agent.ts` |
| **Amends**        | N/A                                                                                      |
| **Amended by**    | N/A                                                                                      |
| **Supersedes**    | N/A                                                                                      |
| **Superseded by** | N/A                                                                                      |

## Context

Wazuh workstations must not run with pending OS updates or without a recent restart. The Agent Status application should detect this locally and remind the user, without depending on the gateway, without a compliance rescan cadence, and without a countdown/grace UX.

Deep research of the gateway and the helm SCA policies established two decisive facts:

1. **The gateway does no OS-level detection of its own.** It only re-serves raw SCA results that the Wazuh agent already collected (`GET /sca/{id}/checks`), which are at most ~12 hours stale (the SCA `<interval>12h</interval>`). Calling `GET /agents/{id}/compliance` cannot add freshness; it also requires the client to authenticate with an HMAC proof over `{agent_id}:{timestamp}:{nonce}` using the agent's enrollment key and an unused nonce within a 30s window.
2. **The actual detection commands live in the helm SCA policies** (`charts/wazuh/files/configs/sca/adorsys_baseline_{linux,macos,windows}.yml`), executed on the agent by the Wazuh SCA module. These are the authoritative per-OS checks.

The deciding forces: remove the gateway dependency, get a fresh signal on demand, run detection in a privileged layer (the server already runs as root), avoid running slow shell commands inside the tight 5s status poll, remove the countdown/grace UX in favour of a simple weekly reminder, and support macOS and Linux first.


## Decision

The `wazuh-agent-status-rust-server` (the privileged background service) becomes the local authority for OS update / restart readiness on macOS and Linux. It re-implements the two helm SCA checks locally, exposes two booleans in the agent state, and the client reminds the user on a fixed schedule. The gateway is not involved and the grace/countdown concept is **removed** (no `grace_remaining_days`, no countdown text, no grace-period countdown UI).

### Detection (server, macOS + Linux only for now)

- New module `src/os_check.rs` runs the exact helm SCA commands per OS and returns two booleans:
  - `updates_outstanding`
  - `restart_outstanding`
- The detection runs on its **own slow ticker** (default **hourly**), separate from the 5s status poll, and executes via `tokio::task::spawn_blocking` so slow or network-touching package-manager commands never stall the poll loop.
- Results are stored as a new `os_checks: OsChecksState` field on `AgentState` (`#[serde(default)]` for backward compatibility) and streamed to clients through the existing `STATUS_UPDATE:` broadcast. No protocol change is required.
- **Windows is skipped initially** (out of scope); the architecture leaves room to add it later via `status_provider/windows.rs`.

**Ported checks (authoritative source: helm SCA policies):**

| OS | `updates_outstanding` is true when | `restart_outstanding` is true when |
| :-- | :-- | :-- |
| Linux | `apt-get -s -o Debug::NoLocking=true upgrade \| grep -c ^Inst` is not 0 (or `dnf -q check-update` exit 100, or `zypper -q lu` lists updates) | `/var/run/reboot-required` exists, or `needs-restarting -r` fails, or `/proc/uptime` is >= 604800s (7 days) |
| macOS | `softwareupdate -l` output contains `Label:` | `softwareupdate -l` output has `Action: restart`, or last boot (`sysctl -n kern.boottime`) is >= 7 days |

### Reminder policy (client)

The client does **not** consume the gateway or any countdown. It reads `agentState.os_checks.*` from the local status stream and reminds as follows:

| Reminder | Schedule |
| :-- | :-- |
| **Persistent banner** | **Every day** while either check is outstanding (Compliance tab) |
| **Weekly toast** | **Every Friday morning (09:00–11:59)**, repeating weekly while a check is outstanding (once per that Friday) |
| **Seven-day notice** | **Once**, after the issue has been outstanding for **7 days**, as a single escalation |
| **Grace / countdown** | **Removed**; not implemented |

The restart check is defined so that a machine with uptime of 7 days or more is `restart_outstanding`. That remains true until the machine is actually rebooted (uptime resets). As a result the weekly toast repeats **every Friday morning (09:00–11:59)** while the machine has not restarted, and the daily banner continues. The once-after-7-days notice is an additional single escalation; it does not stop the recurring Friday toast or the daily banner, and it is distinct from the removed grace/countdown concept.

The toast uses the existing per-OS backends: `notify-rust` on Linux and `osascript` on macOS. The banner "How to fix" drill-down and click-to-navigate behaviour are preserved.

### Message copy (proposed, subject to team review)

The banner and toast use plain, action-oriented language so the user immediately knows what to do. Proposed wording (kept consistent across the banner and the toast):

| State | Title | Body |
|---|---|---|
| Updates only | OS updates are pending | Your computer has pending operating system updates. Install them to ensure your device has the latest security fixes and improvements. |
| Restart only | Your computer needs a restart | Your computer has not been restarted recently. Restart it to keep it running properly and ensure any changes take effect. |
| Both | Updates and restart required | Your computer has pending operating system updates and needs a restart. Install the updates and restart your computer to keep it secure and up to date. |
| Seven-day notice | Action required: Maintenance overdue | Your computer has had pending updates or has not been restarted for more than 7 days. Please install the updates or restart your computer as soon as possible. |

The copy aims to be short, jargon-free, and actionable. Every banner card shows a "How to fix" button that opens the relevant Compliance category; the toast focuses the app and navigates to the same check when clicked.

## Options considered

| Option | Verdict | Why (one line) |
| :-- | :-- | :-- |
| Depend on the gateway `GET /agents/{id}/compliance` API | Rejected | Keeps the gateway + stale-data dependency and adds HMAC/nonce auth overhead; still only ~12h fresh. |
| Re-implement the helm SCA checks locally in the server | Adopted | Fresh, privileged, and removes the gateway dependency entirely, with no new server-side constraints. |
| Keep the grace/countdown countdown UX | Rejected | Complex, tightly coupled to the gateway, and unused by a fixed weekly schedule; a simple schedule is preferred. |
| Remind during the whole outstanding period | Rejected | Nags every day; a fixed Friday + once-after-7-days schedule is preferred. |
| Single banner + weekly toast + once-after-7-days notice | Adopted | Predictable, low-noise, no countdown. |

## Consequences

**Not part of this decision:** changing how the gateway or SOC badge reports these checks, Windows support, real-time (sub-second) detection, and a countdown/escalation ladder.

### Impact

**Benefits**

- No gateway dependency for this notification; fully local and self-contained.
- Fresh signal on demand rather than a ~12h SCA snapshot.
- Privileged server can run the authoritative per-OS commands.
- Predictable, low-noise reminder policy; no ambiguous countdown states.
- Backward-compatible by adding a `#[serde(default)]` field to the streamed state.

**Costs**

- Duplicates per-OS command logic that also lives in the helm SCA policies (the source of truth must stay aligned).
- The local reminder may diverge from what the SOC badge shows until both are reconciled.

**Risks**

- `apt-get` / `softwareupdate` can be slow or touch the network; mitigated by the separate hourly ticker and `spawn_blocking`.
- Shell command failures must fail safe (treat as "not outstanding, do not alarm") rather than nag on an error.
- macOS `softwareupdate -l` reachability can vary; a failed probe should not trigger reminders.

### Accepted limits

- Windows reminders are not implemented initially.
- Detection is at most hourly fresh (configurable via `WAZUH_STATUS_OS_CHECK_INTERVAL_SECS`).
- The reminder policy (Friday, once-after-7-days) is best-effort and not tied to the gateway countdown.

### Done when

- [ ] `os_check.rs` implements the per-OS checks and returns the two booleans.
- [ ] `os_checks` is added to `AgentState` with `#[serde(default)]` and defaulted.
- [ ] A separate hourly ticker runs the check and merges results via `spawn_blocking`.
- [ ] The client reads `os_checks.*` from the status stream (no `fetch_compliance` for reminders).
- [ ] The client shows the persistent banner each day while outstanding.
- [ ] The client sends a toast every Friday while outstanding.
- [ ] The client sends a one-time notice once the issue has been outstanding for 7 days.
- [ ] Grace/countdown code and UI are removed.
- [ ] Tests cover detection, cadence, serialization, and the reminder schedule on macOS and Linux.

### Revisit when

- Windows support is required (re-open and implement via `status_provider/windows.rs`).
- The reminder cadence needs to be configurable per machine or policy.
- Parity with the SOC badge becomes a requirement.

## Rollback

The feature is additive and gated by a feature flag (`config.features.os_updates_check`). Disabling the flag restores prior clients behaviour. Reverting the ADR and the additive `os_checks` field (defaulted) is safe; remote version-check and other status functionality is unaffected.

## References

- Helm SCA policies: `charts/wazuh/files/configs/sca/adorsys_baseline_{linux,macos,windows}.yml`
- Helm ADR-0003 "OS update and restart compliance" (`docs/adr/0003-os-update-and-restart-compliance.md`)
- wazuh-gateway compliance evaluation (`src/compliance/mod.rs`, `src/compliance/grace.rs`, `src/compliance_profiles/*.json`)
- ADR-0006 "Unify SCA Compliance Views"
- [ADR template](https://github.com/ADORSYS-GIS/wazuh/blob/main/docs/adr/template.md)
- [ADR writing guide](https://github.com/ADORSYS-GIS/wazuh/blob/main/docs/adr/GUIDE.md)

## Solution implementation

| Kind   | Tracking | Status | What it covers |
| :----- | :------- | :----- | :------------- |
| ADR    | This commit | 2026-12-02 | Documents the design and reminder policy; implementation pending |