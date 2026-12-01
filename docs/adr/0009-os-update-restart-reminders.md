# ADR-0009: OS Update & Restart Reminders in the Desktop Client

> We remind the user when the OS-update / restart compliance checks are failing, via a single aggregated card and at most one desktop toast per day, only during the final grace countdown.

## Metadata

| Field             | Value                                                                                          |
| :---------------- | :--------------------------------------------------------------------------------------------- |
| **Document ID**   | ADR-0009                                                                                       |
| **Status**        | `Proposed`                                                                                     |
| **Date**          | 2026-12-01                                                                                     |
| **Deciders**      | Wazuh maintainers                                                                              |
| **Governs**       | `wazuh-agent-status-rust-client/src/utils/osReminders.ts`, `.../OsReminderBanner.tsx`, `.../App.tsx`, `.../commands/mod.rs` |
| **Amends**        | N/A                                                                                            |
| **Amended by**    | N/A                                                                                            |
| **Supersedes**    | N/A                                                                                            |
| **Superseded by** | N/A                                                                                            |

## Context

The Agent Status desktop client reminds users when two corporate compliance checks fail: *"Ensure no OS updates are pending"* and *"Ensure the system has been restarted recently"* (ADR-0006 / [Compliance Read Model Design](../compliance-read-model-design.md)). The **wazuh-gateway** evaluates these checks and computes a per-check grace window exposed as `grace_remaining_days`; the client is a pure consumer of that value.

The feature was reported as unstable (duplicate/missing notifications, and inconsistent dashboard rendering). Investigation found several distinct defects and ambiguities in the client implementation:

- **Missing notifications**: the failure check matched status with an exact, case-sensitive `"Failed"` string; a gateway reporting `failed` / `FAILED` was silently treated as passing.
- **Missing notifications**: the once-per-day quota was consumed (`claimDailyReminder` stamped the day) even when the toast did not actually deliver (transient platform error, or macOS), so a failed toast never retried that day.
- **Inconsistent rendering**: `graceRemainingDays === undefined` was used to mean "grace expired / non-compliant", but it also occurs when the gateway simply didn't populate the field (fail-open on OpenSearch outage, or not yet scanned). Missing/null/`NaN` values could also produce a bogus "0 days" / "NaN days" count.
- **Two reminders vs one**: update and restart produced two separate cards/dialogs even though they are the same category and same goal.
- **macOS**: `notify_os_reminder` was hardcoded to return `false` because app-posted notifications require a Developer ID-signed bundle (unsigned today, `ADORSYS-GIS/wazuh#2282`); update toasts worked only because the *update scripts* post via the system `osascript`, not the app.

The deciding forces: notify reliably without false alarm or nagging, keep one coherent card/toast, avoid consuming the daily slot on undelivered toasts, work on macOS without a signed bundle, and keep the client a thin consumer of gateway-computed grace data.

## Decision

The client surfaces **one aggregated reminder** (card + at most one toast per day) derived fresh from the gateway report on each poll, and only during the **final countdown** (≤ 3 days of grace) or once **overdue**. Concretely:

- **Aggregate**: update + restart collapse into a single `OsReminder` (`kind: "update" | "restart" | "both"`); it uses the **earliest** deadline and joins the remediations.
- **Threshold**: `NOTIFY_GRACE_THRESHOLD_DAYS = 3`. `isReminderActionable()` surfaces only when `grace_remaining_days <= 3` or `overdue`; it keeps reminding daily until the user updates/restarts.
- **Failure matching**: status is matched case-insensitively (title matching remains normalized, since check IDs differ per OS).
- **Once-per-day, only on delivery**: `isReminderDueToday()` is a read-only gate; the day is claimed (`claimDailyReminder`) only when `notify_os_reminder` confirms the toast delivered → a failed toast retries on the next poll instead of eating the day.
- **Grace normalisation**: missing/`null`/`NaN`/non-finite `grace_remaining_days` is treated as overdue → a consistent red "non-compliant" state, never `NaN`/`0` counts.
- **Render state explicit**: `OsReminder.overdue` (boolean) + `data-overdue` on the card; accent is `--error` when overdue else `--warning`.
- **Dashboard placement + drill-down**: the banner lives on the **Compliance** tab; "How to fix" expands the owning category, applies the `Failed` filter, and smooth-scrolls to it.
- **Toast click navigation (Linux)**: `notify_os_reminder` shows the toast via **`notify-rust`** with a clickable action; on click it focuses the window and emits `os-reminder-focus` (carrying the category), which the frontend listens for to navigate to the Compliance check. Windows OS-reminder toasts are out of scope; the in-app banner is the fallback there.
- **macOS**: `notify_os_reminder` posts via **`osascript`** (`display notification`), mirroring the update scripts, so toasts appear without a signed bundle. Click-to-navigate on macOS is out of scope until the app is signed (#2282).
- **Dev preview**: a `localStorage["dev_os_reminder"]` switch (`update | restart | both | overdue`) injects a synthetic report in `tauri dev` builds (`import.meta.env.DEV`) so the card/toast states can be previewed without a live gateway.

The countdown arithmetic itself is **not** recomputed in the client; the client trusts `grace_remaining_days` from the gateway.

## Options considered

| Option                                                                  | Verdict  | Why (one line)                                                                 |
| :---------------------------------------------------------------------- | :------- | :----------------------------------------------------------------------------- |
| Keep two separate cards/toasts (update and restart)                     | Rejected | Same category and goal; duplicate noise.                                       |
| Notify for the whole grace window                                        | Rejected | Nags users for potentially weeks; "restart at least once a week" → final countdown only. |
| Consume the daily quota even when delivery fails                         | Rejected | Causes missing prompts on transient/native failures.                           |
| Rely on the app-bundle notification API on macOS                         | Rejected | Unsigned today; macOS drops app-posted notifications (#2282).                  |
| Single aggregated reminder, ≤3-day threshold, claim-on-delivery, `osascript` on macOS | Adopted | Reliable, low-noise, consistent, works unsigned on macOS.                      |

## Consequences

**Not part of this decision:** changing how the gateway computes `grace_days`/`grace_remaining_days`, real-time notification delivery, web dashboard equivalents, Windows OS-reminder toasts (out of scope), and macOS toast-click navigation (requires signing, #2282).

### Impact

**Benefits**

- One coherent card/toast; no duplicates within the same kind/day (dedup) and no cross-check duplication.
- Fewer false alerts: case-insensitive failure detection and normalized grace states reduce both missing and spurious prompts.
- Daily slot is not wasted on undelivered toasts.
- macOS shows toasts today, without a signed bundle.
- Toast clicks drive the user straight to the offending compliance category.

**Costs**

- The notification path diverges from `tauri-plugin-notification` for the OS reminder (uses `notify-rust` directly) to capture click events; the update-available toast still uses the plugin.
- Additional dependency: `notify-rust = "4.18"`.

**Risks**

- If the gateway report is stale (SCA rescans ~ every 12h), the client can still notify for an already-remediated check until the gateway reconciles. This is accepted and deliberately **not** mitigated client-side at this time (a "resolved cooldown" was considered and deferred). The gateway data freshness is tracked outside this ADR.
- `osascript`-posted macOS toasts are **not clickable**; the in-app banner remains the interactive path on macOS until signing.
- Notifications require a running desktop notification daemon (Linux) / Notification Center (macOS).

### Accepted limits

- The client does not track elapsed non-compliance ("non-compliant for N days"); it only reflects `grace_remaining_days`.
- Once-per-day cadence is per-kind and date-based, not throttled per-resolution event.

### Done when

- [x] Update + restart aggregate into one `OsReminder` with the earliest deadline.
- [x] Reminder surfaces only within the 3-day countdown or when overdue.
- [x] Failure status is matched case-insensitively.
- [x] Daily quota is claimed only on confirmed toast delivery.
- [x] Missing/null/`NaN` grace renders overdue consistently (red).
- [x] Banner renders on the Compliance tab; "How to fix" drills into the category (expand + Failed filter + scroll).
- [x] Linux toast click focuses the app and navigates to the check.
- [x] macOS toast posts via `osascript` (unsigned-friendly).
- [x] Unit + integration tests cover the pure logic, banner state, and drill-down.

### Revisit when

- The app becomes Developer ID-signed (then enable real macOS toast-click navigation, #2282).
- Gateway provides a scan-freshness timestamp (then the client can defer notifications until data reflects reality).
- A "resolved cooldown" to suppress stale post-remediation toasts is desired.

## Rollback

**Easily reversible.** The feature is gated by `config.features.os_updates_check`. Disabling that flag restores prior behaviour; removing `notify-rust` and the `osascript` path returns to the previous notification setup without further changes.

## Evidence

| Claim                                                                      | Where                                                                                                       |
| :------------------------------------------------------------------------- | :---------------------------------------------------------------------------------------------------------- |
| Reminder aggregation, threshold, dedup, grace normalisation, dev preview   | [osReminders.ts](../../wazuh-agent-status-rust-client/src/utils/osReminders.ts)                              |
| Card rendering + `data-overdue`                                            | [OsReminderBanner.tsx](../../wazuh-agent-status-rust-client/src/components/OsReminderBanner.tsx)             |
| Poll → filter → notify → claim orchestration and `os-reminder-focus` listener | [App.tsx](../../wazuh-agent-status-rust-client/src/App.tsx)                                                |
| Compliance tab drill-down (expand + filter + scroll)                       | [ComplianceView.tsx](../../wazuh-agent-status-rust-client/src/components/ComplianceView.tsx)                |
| Desktop toast (Linux `notify-rust`; macOS `osascript`) + Linux click navigation | [commands/mod.rs](../../wazuh-agent-status-rust-client/src-tauri/src/commands/mod.rs) |
| `notify-rust` dependency                                                   | [Cargo.toml](../../wazuh-agent-status-rust-client/src-tauri/Cargo.toml)                                     |
| Tests                                                                      | [osReminders.test.ts](../../wazuh-agent-status-rust-client/src/utils/osReminders.test.ts), [ComplianceView.focus.test.tsx](../../wazuh-agent-status-rust-client/src/components/ComplianceView.focus.test.tsx) |

## References

- [ADR-0006: Unify SCA Compliance Views](0006-unify-sca-compliance-views.md)
- [Compliance Read Model Design](../compliance-read-model-design.md)
- [ADORORSYS-GIS/wazuh#2282](https://github.com/ADORSYS-GIS/wazuh/issues/2282) (macOS signing)
- [notify-rust](https://crates.io/crates/notify-rust)
- [ADR template](https://github.com/ADORSYS-GIS/wazuh/blob/main/docs/adr/template.md)
- [ADR writing guide](https://github.com/ADORSYS-GIS/wazuh/blob/main/docs/adr/GUIDE.md)

## Solution implementation

| Kind   | Tracking                                                                                                                  | Status     | What it covers                                     |
| :----- | :------------------------------------------------------------------------------------------------------------------------ | :--------- | :------------------------------------------------- |
| Commit | [3c6b50e](https://github.com/ADORSYS-GIS/wazuh-agent-status/commit/3c6b50edb3a47095beaa0c4abb52164377846202)               | 2026-12-01 | Implements the feature this ADR documents          |
| Commit | [dce16cf](https://github.com/ADORSYS-GIS/wazuh-agent-status/commit/dce16cfd85fc4b619d6cbcb388fa22147df6bcfc)               | 2026-12-01 | Adds ADR-0009                                       |