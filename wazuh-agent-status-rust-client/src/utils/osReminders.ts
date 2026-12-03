import type { OsChecks } from "../types/osChecks";

export type OsReminderKind = "update" | "restart" | "sevenDay";

export interface OsReminder {
  kind: OsReminderKind;
  title: string;
  body: string;
  /** SCA check title to deep-link to in the Compliance tab (ADR-0009). */
  checkTitle?: string;
  // Lighter-weight "how to fix" signal; the Compliance tab still renders the
  // full remediation from the gateway report.
  remediationHint?: string;
}

// ── ADR-0009 copy (docs/adr/0009-...md) ──────────────────────────────────────
//
// The reminders are now derived from the LOCAL `os_checks` signal streamed by
// the privileged server (no gateway, no compliance rescan, no countdown).

export function getOsReminders(checks: OsChecks): OsReminder[] {
  const updates = checks.updates_outstanding;
  const restart = checks.restart_outstanding;
  if (!updates && !restart) return [];

  // Render a single card regardless of how many checks fail, per the ADR copy
  // (docs/adr/0009-...md "Message copy"): updates-only, restart-only, or both.
  if (updates && restart) {
    return [
      {
        kind: "update",
        title: "Updates and restart required",
        body: "Your computer has pending operating system updates and needs a restart. Install the updates and restart your computer to keep it secure and up to date.",
        checkTitle: OS_UPDATE_CHECKS[0],
      },
    ];
  }
  if (updates) {
    return [
      {
        kind: "update",
        title: "OS updates are pending",
        body: "Your computer has pending operating system updates. Install them to ensure your device has the latest security fixes and improvements.",
        checkTitle: OS_UPDATE_CHECKS[0],
      },
    ];
  }
  return [
    {
      kind: "restart",
      title: "Your computer needs a restart",
      body: "Your computer has not been restarted recently. Restart it to keep it running properly and ensure any changes take effect.",
      checkTitle: OS_UPDATE_CHECKS[1],
    },
  ];
}

/** SCA check titles for OS updates / restart, which the Compliance tab deep-links to. */
export const OS_UPDATE_CHECKS = [
  "Ensure no OS updates are pending",
  "Ensure the system has been restarted recently",
];

// ── Persistent schedule state (localStorage) ─────────────────────────────────

/** Day key, e.g. "2026-12-03". */
export function dayKey(d: Date): string {
  const y = d.getFullYear();
  const m = String(d.getMonth() + 1).padStart(2, "0");
  const day = String(d.getDate()).padStart(2, "0");
  return `${y}-${m}-${day}`;
}

const SEVEN_DAYS_MS = 7 * 24 * 60 * 60 * 1000;

// The weekly toast is delivered on Friday morning. It only fires once the
// local clock reaches 09:00 (and no later than 12:00) so the user is not
// nudged in the middle of the night or late in the day.
const TOAST_START_HOUR = 9;
const TOAST_END_HOUR = 12;

/** True when `now` falls inside the morning toast window (09:00–11:59). */
export function inMorningToastWindow(now: Date): boolean {
  const h = now.getHours();
  return h >= TOAST_START_HOUR && h < TOAST_END_HOUR;
}

/** True once a kind started in `firstSeen` is >= 7 days old as of `now`. */
export function isSevenDaysOutstanding(now: Date, firstSeen: Date): boolean {
  return now.getTime() - firstSeen.getTime() >= SEVEN_DAYS_MS;
}

// ── Per-kind "first seen outstanding" snapshot ────────────────────────────────
//
// Stored as JSON: { update?: "YYYY-MM-DD", restart?: "YYYY-MM-DD" }.
// KEY DESIGN (fixes the repeated-popup bug): we KEEP the recorded date even
// when the check turns clean, so the 7-day escalation can still fire once for
// the episode. A clean->dirty transition opens a NEW episode (see
// `openNewEpisode`), keying a fresh 7-day timer and a fresh escalation guard.

const FIRST_KEY = "wazuh_os_reminder_first_outstanding";
const EPISODE_KEY = "wazuh_os_reminder_episode_";
const FRIDAY_KEY = "wazuh_os_reminder_friday_";
const SEVENDAY_KEY = "wazuh_os_reminder_7day_";

type StorageLike = Pick<Storage, "getItem" | "setItem">;

function getMap(key: string, storage: StorageLike): Record<string, string> {
  const raw = storage.getItem(key);
  if (!raw) return {};
  try {
    return JSON.parse(raw) as Record<string, string>;
  } catch {
    return {};
  }
}
function setMap(key: string, m: Record<string, string>, storage: StorageLike) {
  storage.setItem(key, JSON.stringify(m));
}

/** Returns the recorded first-outstanding date for a kind (records today if absent). */
export function recordFirstOutstanding(
  kind: "update" | "restart",
  now: Date,
  storage: StorageLike = localStorage,
): Date {
  const m = getMap(FIRST_KEY, storage);
  if (!m[kind]) {
    m[kind] = dayKey(now);
    setMap(FIRST_KEY, m, storage);
  }
  return new Date(m[kind] + "T00:00:00");
}

/** Increment the episode counter for a kind (a fresh escalation window). */
export function openNewEpisode(
  kind: "update" | "restart",
  storage: StorageLike = localStorage,
): void {
  const key = EPISODE_KEY + kind;
  const cur = storage.getItem(key);
  storage.setItem(key, String((cur ? Number(cur) : 0) + 1));
}

/** Returns TRUE only the first time a 7-day escalation fires for the current episode. */
export function claimSevenDay(
  kind: "update" | "restart",
  now: Date,
  storage: StorageLike = localStorage,
): boolean {
  const key = SEVENDAY_KEY + kind + "_" + currentEpisode(kind, storage);
  if (storage.getItem(key)) return false;
  storage.setItem(key, dayKey(now));
  return true;
}

function currentEpisode(kind: "update" | "restart", storage: StorageLike): string {
  return storage.getItem(EPISODE_KEY + kind) ?? "0";
}

/** Once per calendar Friday for a kind. */
export function claimFridayReminder(
  kind: "update" | "restart",
  now: Date,
  storage: StorageLike = localStorage,
): boolean {
  const key = FRIDAY_KEY + kind;
  if (storage.getItem(key) === dayKey(now)) return false;
  storage.setItem(key, dayKey(now));
  return true;
}