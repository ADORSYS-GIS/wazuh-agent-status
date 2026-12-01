import type { ComplianceReport, ComplianceCheckResult } from "../types/agent";

// ─── OS update / restart reminders (ADR-0003) ─────────────────────────────────
//
// The gateway reports two company checks per OS: "no OS updates pending" and
// "restarted recently". Both live in the same "Operating system and updates"
// category and point at the same goal (get the OS current), so the client
// collapses them into a single aggregated reminder: one in-app card and one
// desktop toast per day that lists only the actions still outstanding.
//
// Users are asked to update / restart at least once a week, so we only start
// reminding during the final countdown — once the grace window has shrunk to
// NOTIFY_GRACE_THRESHOLD_DAYS (or once it has fully elapsed) — instead of
// nagging for the whole grace period. The reminder keeps re-appearing (banner
// each poll, toast once a day) until the user updates or restarts.

export type OsReminderKind = "update" | "restart" | "both";

export interface OsReminder {
  kind: OsReminderKind;
  title: string;
  body: string;
  remediation: string;
  /** Compliance category the failing check lives in (the "how to fix" target). */
  category: string;
  /**
   * Days left before the device turns non-compliant (the earliest of the
   * failing checks). `undefined` once the grace window has fully elapsed.
   */
  graceRemainingDays?: number;
  /** True once the grace deadline has passed — the device is non-compliant. */
  overdue: boolean;
}

// Matched by title, which is stable across OSes (check IDs differ per OS).
const CHECK_TITLES: Record<"update" | "restart", string> = {
  update: "Ensure no OS updates are pending",
  restart: "Ensure the system has been restarted recently",
};

/**
 * Only remind during the final countdown: once there are this many days (or
 * fewer) of grace remaining. Set to 3 so the popup appears at "3, 2, 1 day
 * left" and once overdue.
 */
export const NOTIFY_GRACE_THRESHOLD_DAYS = 3;

function normalize(text: string): string {
  return text.replace(/[^a-z0-9]/gi, "").toLowerCase();
}

function graceText(days: number | undefined): string {
  if (days === undefined) return "Your device is now non-compliant until this is done.";
  if (days === 1) return "1 day left before your device becomes non-compliant.";
  return `${days} days left before your device becomes non-compliant.`;
}

/**
 * Normalizes the gateway's `grace_remaining_days` into a clean `number | undefined`.
 * The gateway may omit the field (grace expired / OpenSearch fail-open) or send an
 * arbitrary non-number; all of those are treated as "no grace left" so the reminder
 * renders consistently as overdue instead of producing `NaN`/`0` counts.
 */
function graceDays(value: number | null | undefined): number | undefined {
  if (value === null || value === undefined) return undefined;
  const n = Number(value);
  return Number.isFinite(n) ? n : undefined;
}

function findFailingCheck(
  report: ComplianceReport,
  kind: "update" | "restart",
): { check: ComplianceCheckResult; category: string } | null {
  for (const cat of report.categories) {
    const check = cat.checks.find(
      (c) =>
        normalize(c.title) === normalize(CHECK_TITLES[kind]) &&
        normalize(c.status) === "failed",
    );
    if (check) return { check, category: cat.name };
  }
  return null;
}

/**
 * Dev-only: builds a synthetic compliance report so the reminder card can be
 * previewed without a live gateway or a genuinely-failing check. Selectable via
 * `localStorage.setItem("dev_os_reminder", <kind>)` where `<kind>` is one of
 * `"update"` | `"restart"` | `"both"` | `"overdue"`. Never used in prod builds.
 */
export function devSyntheticReport(kind: string): ComplianceReport {
  const checks: ComplianceCheckResult[] = [];
  const add = (
    title: string,
    status: ComplianceCheckResult["status"],
    grace?: number,
  ) => {
    checks.push({
      check_id: checks.length + 1,
      title,
      status,
      mandatory: true,
      remediation: "System Settings → Software Update",
      ...(grace !== undefined ? { grace_remaining_days: grace } : {}),
    });
  };
  switch (kind) {
    case "restart":
      add(CHECK_TITLES.restart, "Failed", 2);
      break;
    case "overdue":
      add(CHECK_TITLES.update, "Failed"); // no grace left → overdue
      add(CHECK_TITLES.restart, "Failed"); // no grace left → overdue
      break;
    case "both":
      add(CHECK_TITLES.update, "Failed", 2);
      add(CHECK_TITLES.restart, "Failed", 1);
      break;
    default: // "update"
      add(CHECK_TITLES.update, "Failed", 2);
  }
  return {
    agent_id: "dev-preview",
    agent_name: "dev",
    os: "linux",
    score: 70,
    compliance_status: "non-compliant",
    total_passed_count: 0,
    total_failed_count: checks.length,
    total_untested_count: 0,
    categories: [
      {
        name: "Operating system and updates",
        status: "Failed",
        passed_count: 0,
        failed_count: checks.length,
        untested_count: 0,
        checks,
      },
    ],
  };
}

/** Dev-only: returns the `dev_os_reminder` preview kind, if any. */
export function devReminderPreview(storage: Pick<Storage, "getItem"> = localStorage): string | null {
  const value = storage.getItem("dev_os_reminder");
  return value && value.length > 0 ? value : null;
}

/**
 * Builds the single aggregated OS reminder for a report, or an empty list when
 * neither the update nor the restart check is failing.
 */
export function getOsReminders(report: ComplianceReport | null | undefined): OsReminder[] {
  if (!report) return [];
  const updateCheck = findFailingCheck(report, "update");
  const restartCheck = findFailingCheck(report, "restart");
  if (!updateCheck && !restartCheck) return [];

  const failing: Array<{ kind: "update" | "restart"; check: ComplianceCheckResult }> = [];
  if (updateCheck) failing.push({ kind: "update", check: updateCheck.check });
  if (restartCheck) failing.push({ kind: "restart", check: restartCheck.check });

  const kind: OsReminderKind = failing.length === 2 ? "both" : failing[0].kind;

  // Earliest deadline wins; if any failing check has no remaining grace yet,
  // the device is overdue. Normalized so missing/null/NaN grace renders overdue.
  const overdue = failing.some((f) => graceDays(f.check.grace_remaining_days) === undefined);
  const daysList = failing
    .map((f) => graceDays(f.check.grace_remaining_days))
    .filter((d): d is number => d !== undefined);
  const graceRemainingDays = overdue ? undefined : Math.min(...daysList);

  const title =
    kind === "both"
      ? "Updates and restart needed"
      : kind === "update"
        ? "Updates are available"
        : "Please restart your laptop";

  const body =
    (kind === "both"
      ? "Install the pending system updates and restart your laptop. "
      : kind === "update"
        ? "Install the pending system updates to keep your laptop secure. "
        : "Restart your laptop so installed updates take effect. ") + graceText(graceRemainingDays);

  const remediation = [...new Set(failing.map((f) => f.check.remediation))].join("\n");

  return [
    {
      kind,
      title,
      body,
      remediation,
      // Both OS checks share one category; prefer the update check's category.
      category: updateCheck ? updateCheck.category : restartCheck!.category,
      graceRemainingDays,
      overdue,
    },
  ];
}

/**
 * Whether a reminder should actually surface right now: always once overdue,
 * otherwise only during the final countdown (grace window down to
 * `NOTIFY_GRACE_THRESHOLD_DAYS`). It keeps surfacing until the user updates or
 * restarts.
 */
export function isReminderActionable(r: OsReminder): boolean {
  if (r.overdue) return true;
  return (
    r.graceRemainingDays !== undefined && r.graceRemainingDays <= NOTIFY_GRACE_THRESHOLD_DAYS
  );
}

/** Local calendar day as YYYY-MM-DD, used to send each reminder once a day. */
export function dayKey(date: Date): string {
  const y = date.getFullYear();
  const m = String(date.getMonth() + 1).padStart(2, "0");
  const d = String(date.getDate()).padStart(2, "0");
  return `${y}-${m}-${d}`;
}

const STORAGE_PREFIX = "wazuh_os_reminder_";

/**
 * Returns true (and records today) if the reminder of this kind has not been
 * sent yet today.
 */
export function claimDailyReminder(
  kind: OsReminderKind,
  now: Date,
  storage: Pick<Storage, "getItem" | "setItem"> = localStorage,
): boolean {
  const key = STORAGE_PREFIX + kind;
  const today = dayKey(now);
  if (storage.getItem(key) === today) return false;
  storage.setItem(key, today);
  return true;
}

/**
 * Read-only gate: is this reminder kind still due today (i.e. not yet claimed)?
 * Unlike {@link claimDailyReminder} this does not mutate storage, so the caller
 * can decide whether delivery actually happened before recording the claim —
 * preventing the daily quota being consumed when no notification was shown.
 */
export function isReminderDueToday(
  kind: OsReminderKind,
  now: Date,
  storage: Pick<Storage, "getItem"> = localStorage,
): boolean {
  return storage.getItem(STORAGE_PREFIX + kind) !== dayKey(now);
}