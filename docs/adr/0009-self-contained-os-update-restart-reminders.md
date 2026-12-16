# ADR-0009: Self-Contained OS Update & Restart Reminders in the Server

> The privileged agent server detects pending OS updates and required restarts locally (no gateway dependency), owns the reminder schedule, and triggers native interactive OS prompts from the background daemon on Linux and macOS—even when the client UI is minimized or closed—while the client UI keeps a Compliance tab banner that navigates to the failing check. The gateway-derived grace/countdown is removed.

## Metadata

| Field             | Value                                                                                                                                      |
| :---------------- | :----------------------------------------------------------------------------------------------------------------------------------------- |
| **Document ID**   | ADR-0009                                                                                                                                   |
| **Status**        | `Proposed`                                                                                                                                 |
| **Date**          | 2026-12-04                                                                                                                                 |
| **Deciders**      | Wazuh maintainers                                                                                                                          |
| **Governs**       | `wazuh-agent-status-rust-server/src/{os_check.rs,os_reminder.rs,models.rs,manager.rs,config.rs}`; `scripts/{linux,macos}/`; `wazuh-agent-status-rust-client/src/{components/OsReminderBanner.tsx,utils/osReminders.ts,App.tsx,types/agent.ts}` |
| **Amends**        | N/A                                                                                                                                        |
| **Amended by**    | N/A                                                                                                                                        |
| **Supersedes**    | N/A                                                                                                                                        |
| **Superseded by** | N/A                                                                                                                                        |

## Context

Workstations must not run with pending OS updates or without a recent restart. The Agent Status application should detect this locally and remind the user, without depending on the gateway, without a compliance rescan cadence, and without a countdown/grace UX.

Deep research of the gateway, the helm SCA policies, and the existing application version-update mechanism established three decisive facts:

1. **The gateway does no OS-level detection of its own.** It only re-serves raw SCA results that the Wazuh agent already collected (`GET /sca/{id}/checks`), which are at most ~12 hours stale (the SCA `<interval>12h</interval>`). Calling `GET /agents/{id}/compliance` cannot add freshness; it also requires the client to authenticate with an HMAC proof over `{agent_id}:{timestamp}:{nonce}` using the agent's enrollment key and an unused nonce within a 30s window.
2. **The actual detection commands live in the helm SCA policies** (`charts/wazuh/files/configs/sca/adorsys_baseline_{linux,macos,windows}.yml`), executed on the agent by the Wazuh SCA module. These are the authoritative per-OS checks.
3. **Client WebView notifications fail when minimized/hidden, whereas the server already has a proven native-prompt pattern for app updates.**
   - On Linux and macOS, the existing application version-update flow (`AgentManager::check_and_auto_update` -> `scripts/{linux,macos}/adorsys-update.sh`) runs from the background `wazuh-agent-status-rust-server` daemon and prompts the logged-in GUI user directly via native OS tooling (`osascript display dialog` on macOS; `notify-send -A` in the user's D-Bus session on Linux). It requires neither an open WebView nor macOS Developer ID code signing.
   - By contrast, triggering OS reminders from the Tauri WebView (`App.tsx`) breaks when the window is minimized or unfocused (the WebView starts hidden and pauses status polling on `onFocusChanged`), and `tauri-plugin-notification` / passive `osascript display notification` cannot display the required dual action buttons (`Update now` / `Restart now` / `Take action` + `Remind me later`).

The deciding forces: remove the gateway dependency, run detection and reminder scheduling in the privileged background server (which runs continuously regardless of WebView state), keep application version-update and OS update/restart reminders strictly separate while reusing the same native per-OS interactive notification concept, support Linux and macOS first, and preserve the Compliance tab UI banner that deep-links to the failing check.

## Decision

The `wazuh-agent-status-rust-server` (the privileged background service) becomes the local authority for both **OS update / restart detection** and **native OS reminder scheduling & delivery** on Linux and macOS. It re-implements the two helm SCA checks locally, exposes `os_checks` in `AgentState`, evaluates the Friday / 7-day reminder schedule itself with disk-persisted state, and triggers native interactive notifications in the active user's GUI session.

The application version-update flow (`check_and_auto_update` / `adorsys-update.sh`) remains completely separate and untouched. The gateway is not involved in reminders and the grace/countdown concept is **removed** (no `grace_remaining_days`, no countdown text, no grace-period countdown UI).

### 1. Detection (server, Linux + macOS)

- Module `src/os_check.rs` runs the exact helm SCA commands per OS and returns two booleans:
  - `updates_outstanding`
  - `restart_outstanding`
- Detection runs on its **own slow ticker** (default **hourly**, configurable via `WAZUH_STATUS_OS_CHECK_INTERVAL_SECS`), separate from the 5s status poll, and executes via detached `tokio::task::spawn_blocking` (with a 130s timeout) so slow or network-touching package-manager commands never stall the poll loop.
- Results are stored as `os_checks: OsChecksState` on `AgentState` (`#[serde(default)]` for backward compatibility) and streamed to clients through the existing `STATUS_UPDATE:` broadcast. The 5s poll loop preserves `os_checks` without clobbering it.
- **Windows is skipped initially** in this implementation phase (`os_check.rs` returns `{false, false}`); the architecture leaves room to add Windows support later (mirroring the `scripts/windows/adorsys-update.ps1` interactive-session popup / toast pattern).

**Ported checks (authoritative source: helm SCA policies):**

| OS | `updates_outstanding` is true when | `restart_outstanding` is true when |
| :-- | :-- | :-- |
| Linux | `apt-get -s -o Debug::NoLocking=true upgrade \| grep -c ^Inst` is not 0 (or `dnf -q check-update` exit 100, or `zypper -q lu` lists updates) | `/var/run/reboot-required` exists, or `needs-restarting -r` fails, or `/proc/uptime` is >= 604800s (7 days) |
| macOS | `softwareupdate -l` output contains `Label:` | `softwareupdate -l` output has `Action: restart`, or last boot (`sysctl -n kern.boottime`) is >= 7 days |

### 2. Reminder scheduling & persistence (server, Linux + macOS)

The server owns the reminder schedule so notifications fire reliably even when the Tauri WebView is minimized, hidden to the tray, or closed:

| Reminder | Schedule |
| :-- | :-- |
| **Native interactive notification** | **Every Friday morning (`09:00–11:59` local time)** while either check is outstanding (once per Friday; combined into a single `Both` notification if both are outstanding) |
| **Seven-day overdue notice** | **Once per outstanding episode**, after either check has been outstanding for **>= 7 days**, as an additional escalation |
| **Remind me later** | Marks the current Friday window or 7-day notice as handled so the user is not re-prompted until the next scheduled reminder |
| **Completion** | Stops sending reminders once both `updates_outstanding` and `restart_outstanding` return to `false`; a later clean -> dirty transition opens a new episode with a fresh 7-day timer |
| **Compliance tab banner (UI)** | **Every day** while either check is outstanding inside the client Compliance view, with per-day dismissal and `"How to fix"` navigation to the failing check |
| **Grace / countdown** | **Removed**; not implemented |

Schedule state (`first_outstanding` per check kind, monotonic `episode` counter, `last_friday_notified`, and `seven_day_notified_episode`) is persisted to disk by the server (e.g. under `/var/lib/wazuh-agent-status/` or platform state directory, configurable for tests) rather than WebView `localStorage`.

### 3. Native interactive notification delivery & actions (Linux + macOS)

Reusing the architectural concept of `adorsys-update.sh` (without modifying `adorsys-update.sh`), the server invokes a separate OS reminder prompt/action flow in the **active GUI user's session**:

- **macOS**:
  - Resolves the logged-in console user (`stat -f "%Su" /dev/console` / UID) and executes `osascript` `display dialog` in that user's Aqua GUI session (`launchctl asuser <uid>` / `sudo -u <user>`).
  - Mirrors the existing `"Wazuh Update"` dialog look-and-feel: title, message body, Wazuh icon when present (`/Library/Application Support/Ossec/wazuh-logo.png`), secondary button `"Remind me later"`, and primary default button per state.
  - Does not require Developer ID bundle signing (unlike `UNUserNotificationCenter`).
- **Linux**:
  - Resolves the active graphical user session (`who` / `loginctl`, UID, `DBUS_SESSION_BUS_ADDRESS="unix:path=/run/user/<uid>/bus"`, `DISPLAY` / `WAYLAND_DISPLAY`).
  - Primary mechanism (matching `scripts/linux/adorsys-update.sh`): `notify-send --app-name=Wazuh -u critical` with `-A` action buttons when `notify-send` supports `--action` (libnotify >= 0.8), capturing the selected action.
  - Fallback when `notify-send` lacks `--action` or the desktop notification daemon does not return actions: use a native desktop dialog (`zenity --question` or `kdialog --yesno` if installed), or passive `notify-send` defaulting safely to `"Remind me later"` with zero unconfirmed system changes.
  - Note: Because `wazuh-agent-status` on Linux may run under `User=wazuh`, sudoers rules (or running a dedicated root-privileged helper script via passwordless `sudo`, matching `adorsys-update.sh`) grant only the scoped permission needed to display the user-session prompt and execute the confirmed OS update/restart workflow.

### 4. Message copy and actions

Each notification provides two actions and uses the following copy:

| State | Title | Body | Primary action | Secondary action |
| :--- | :--- | :--- | :--- | :--- |
| **Updates only** | Adorsys wazuh security alert | Your computer has pending operating system updates. Install them to ensure your device has the latest security fixes and improvements. | `Update now` | `Remind me later` |
| **Restart only** | Adorsys wazuh security alert | Your computer has not been restarted recently. Restart it to keep it running properly and ensure any changes take effect. | `Restart now` | `Remind me later` |
| **Both** | Adorsys wazuh security alert | Your computer has pending operating system updates and needs a restart. Install the updates and restart your computer to keep it secure and up to date. | `Update now` | `Remind me later` |
| **Seven-day notice** | Adorsys wazuh security alert | your computer has pending updates and has not been restarted for more than 7days. please install the updates and restart your computer | `Update now` | `Remind me later` |

The OS reminder **title is a single brand constant** (`Adorsys wazuh security alert`); the state is conveyed by the body and the primary action label. The application version-update prompt uses its own title (`Adorsys wazuh setup update`) and message (`new version of adorsys wazuh setup is available. would you like to upgrade?`). Copy uses no em dashes.

### 5. Action execution workflows (explicit user interaction)

No OS modification or reboot happens without explicit user interaction:

- **`Remind me later` (or dialog closed / timed out)**: Makes no system changes and respects the current Friday / 7-day reminder schedule.
- **`Update now` (Updates only)**: Confirms and runs the OS update workflow (`softwareupdate -ia` on macOS; `apt-get upgrade` / `dnf upgrade` / `zypper up` on Linux) and notifies the user of completion or failure (plus reboot prompt if the installed updates now require a restart).
- **`Restart now` (Restart only)**: Prompts for an explicit final restart confirmation ("Save your work: your computer will restart now" / macOS native restart confirmation dialog) before executing the system reboot.
- **`Update now` (Both)**: Installs OS updates **first**, and **afterwards** explicitly requests a restart (`"Restart now"` / `"Remind me later"`) rather than rebooting automatically.
- **`Update now` (Seven-day notice)**: Runs the OS update workflow only (the button "just runs the update"); the user restarts the computer separately after the install completes, per the message copy.

### 6. Client UI banner & deep-link (preserved)

- The Tauri client continues to receive `agentStatus.os_checks` via `STATUS_UPDATE:`.
- `OsReminderBanner` remains rendered inside the **Compliance** tab (`App.tsx`), showing the current card (`Updates only`, `Restart only`, or `Both`) with per-day dismissal and the `"How to fix"` button that navigates to and expands the failing SCA check in `ComplianceView`.
- The duplicate WebView-side native toast `useEffect` (`notify_os_reminder` calls in `App.tsx`) is removed so native reminders are triggered solely by the background server.

## Options considered

| Option | Verdict | Why (one line) |
| :-- | :-- | :-- |
| Depend on the gateway `GET /agents/{id}/compliance` API | Rejected | Keeps the gateway + stale-data dependency and adds HMAC/nonce auth overhead; still only ~12h fresh. |
| Trigger native reminders from the Tauri WebView (`App.tsx` + `tauri-plugin-notification`) | Rejected | WebView pauses polling when unfocused/hidden, `tauri-plugin-notification` lacks custom dual action buttons, and fails on unsigned macOS bundles. |
| Use `osascript` across all platforms | Rejected | macOS-only; violates cross-platform architecture. |
| Reuse the server-driven `adorsys-update.sh` pattern in a separate OS reminder module/workflow | Adopted | Works minimized/headless, keeps app updates separate, supports dual action buttons natively on macOS and Linux, and needs no macOS signing. |
| Keep the grace/countdown UX | Rejected | Complex, tightly coupled to the gateway, and unused by a fixed weekly schedule; a simple schedule is preferred. |
| Preserved Compliance UI banner + server weekly/7-day native prompts | Adopted | Combines background reachability and explicit action buttons with in-app `"How to fix"` check navigation. |

## Consequences

**Not part of this decision:** modifying the application version-update feature (`check_and_auto_update` / `adorsys-update.sh`), changing how the gateway or SOC badge reports these checks, Windows implementation (deferred to a follow-up), real-time (sub-second) detection, and a countdown/escalation ladder.

### Impact

**Benefits**

- No gateway dependency for detection or reminders; fully local and self-contained.
- Works reliably when the Tauri app is minimized, hidden in the tray, or closed.
- Reuses the established `adorsys-update.sh` native prompt concept while keeping app version updates and OS maintenance strictly isolated.
- Explicit user confirmation before installing updates or rebooting; `"Both"` installs updates before requesting a restart.
- Preserves the Compliance tab UI banner and `"How to fix"` navigation to the failed SCA check.
- Backward-compatible `os_checks` field (`#[serde(default)]`) on `AgentState`.

**Costs**

- Server maintains a small persisted state file for reminder scheduling/episodes.
- Linux and macOS installer/sudoers scripts must install and authorize any dedicated OS reminder/update helper (or server permission) cleanly.
- Duplicates per-OS command logic that also lives in the helm SCA policies (source of truth must stay aligned).

**Risks & Platform Limitations**

- **Linux notification actions**: `notify-send -A` requires libnotify >= 0.8, and desktop environments (GNOME, KDE, dunst, Wayland vs X11) vary in how action buttons are displayed or timed out. Mitigated by falling back to `zenity`/`kdialog` dialogs or safe `"Remind me later"` default.
- **Daemon-to-GUI session bridging**: Root/service daemons do not have direct access to the user's graphical session unless they resolve the active GUI user (`stat -f "%Su" /dev/console` + `launchctl asuser` on macOS; `who`/`loginctl` + `/run/user/$UID/bus` on Linux). If no GUI session is active, notifications must fail safe and defer rather than mark the user as having declined or run unattended changes.
- **Slow/unreachable probes**: `apt-get` / `softwareupdate` can be slow or touch the network; mitigated by the separate hourly ticker, `spawn_blocking`, and fail-safe defaults (probe errors yield "not outstanding").

### Accepted limits

- Windows OS detection and reminders are deferred (`os_check.rs` returns not-outstanding on Windows initially).
- Detection is at most hourly fresh (configurable via `WAZUH_STATUS_OS_CHECK_INTERVAL_SECS`).
- The reminder policy (Friday `09:00–11:59`, once-per-episode 7-day notice) is best-effort and not tied to the gateway countdown.

### Done when

- [x] `os_check.rs` implements the per-OS checks on Linux and macOS and returns the two booleans.
- [x] `os_checks` is added to `AgentState` with `#[serde(default)]` and defaulted.
- [x] A separate hourly ticker runs the check and merges results via detached `spawn_blocking`.
- [x] Server-side OS reminder scheduler (`os_reminder.rs`) persists episode/Friday/7-day/"Remind me later" state and fires independently of the WebView (wired into `manager::run_os_check`, gated by `WAZUH_STATUS_OS_REMINDERS_ENABLED`).
- [x] Separate native interactive prompt/action handling works on Linux (`notify-send -A` / `zenity`/`kdialog` fallback) and macOS (`osascript display dialog` in GUI user session) when the app is minimized or closed — via `scripts/{linux,macos}/adorsys-os-reminder.sh`, authorized in `setup_sudoers()`.
- [x] All four states (`Updates only`, `Restart only`, `Both`, `Seven-day notice`) show the exact title, body, primary action, and `"Remind me later"` (exit-code contract `0/10/11/20` mirrors `os_reminder.rs`).
- [x] Primary actions require explicit user interaction; `Both` installs updates first and requests a restart afterwards; `Take action` routes to the active workflow (Option A: scoped root helper performs the install/reboot).
- [x] Compliance tab banner (`OsReminderBanner`) remains intact and `"How to fix"` navigates to the failed check; duplicate WebView notification triggers are removed from `App.tsx`.
- [x] Existing application version-update checks, prompts, and upgrade scripts remain unaffected (`check_and_auto_update` / `adorsys-update.sh` untouched).
- [x] Tests cover detection, reminder scheduling/persistence, action routing, Friday & 7-day boundaries, and banner navigation on Linux and macOS.

### Revisit when

- Windows OS update/restart detection and reminders are implemented (`status_provider/windows.rs` + interactive session popup/toast).
- The reminder cadence needs to be configurable per machine or policy.
- Parity with the SOC badge becomes a requirement.

## Rollback

The feature is additive and gated by a feature flag (`config.features.os_updates_check` on the client; server OS reminder toggle/config). Disabling the feature restores prior client/server behaviour. Reverting the ADR and the additive `os_checks` field (defaulted) is safe; application version-check and other status functionality remain unaffected.

## References

- Helm SCA policies: `charts/wazuh/files/configs/sca/adorsys_baseline_{linux,macos,windows}.yml`
- Helm ADR-0003 "OS update and restart compliance" (`docs/adr/0003-os-update-and-restart-compliance.md`)
- Existing app version-update interactive prompt implementations: `scripts/macos/adorsys-update.sh`, `scripts/linux/adorsys-update.sh`, `scripts/windows/adorsys-update.ps1`
- ADR-0006 "Unify SCA Compliance Views"
- Issue [ADORSYS-GIS/wazuh-agent-status#347](https://github.com/ADORSYS-GIS/wazuh-agent-status/issues/347): Improve System Restart Notifications and Dashboard Integration
- PR [ADORSYS-GIS/wazuh-agent-status#369](https://github.com/ADORSYS-GIS/wazuh-agent-status/pull/369): feat(reminders): self-contained OS update & restart reminders (ADR-0009, Linux/macOS)
- [ADR template](https://github.com/ADORSYS-GIS/wazuh/blob/main/docs/adr/template.md)
- [ADR writing guide](https://github.com/ADORSYS-GIS/wazuh/blob/main/docs/adr/GUIDE.md)

## Solution implementation

| Kind | Tracking | Status | What it covers |
| :--- | :--- | :--- | :------------- |
| Issue | [ADORSYS-GIS/wazuh-agent-status#347](https://github.com/ADORSYS-GIS/wazuh-agent-status/issues/347) | In review (open) | Fix unstable restart notifications and dashboard integration |
| PR | [ADORSYS-GIS/wazuh-agent-status#369](https://github.com/ADORSYS-GIS/wazuh-agent-status/pull/369) | Open (in review) | Server-side OS update/restart detection and native reminders on Linux and macOS (closes #347) |
| ADR | `2b3384f`, `3f20fb1` | 2026-12-02 | Initial design and reminder copy |
| Server + Client (Phase 1) | `1b3e5e3` | 2026-12-03 | Local `os_check.rs`, `AgentState.os_checks`, Compliance tab `OsReminderBanner` + deep-link |
| ADR revision | Working tree | 2026-12-04 | Moves native prompt scheduling & delivery to the background server (Linux & macOS) with interactive dual-button notifications and action workflows |
