import { describe, it, expect } from "vitest";
import type { ComplianceReport, ComplianceCheckResult } from "../types/agent";
import {
  getOsReminders,
  claimDailyReminder,
  isReminderDueToday,
  isReminderActionable,
  NOTIFY_GRACE_THRESHOLD_DAYS,
  dayKey,
} from "./osReminders";

function report(checks: Partial<ComplianceCheckResult>[]): ComplianceReport {
  return {
    agent_id: "038",
    agent_name: "laptop",
    os: "macOS",
    score: 90,
    compliance_status: "compliant",
    total_passed_count: 0,
    total_failed_count: 0,
    total_untested_count: 0,
    categories: [
      {
        name: "Operating system and updates",
        status: "Failed",
        passed_count: 0,
        failed_count: 0,
        untested_count: 0,
        checks: checks.map((c, i) => ({
          check_id: i,
          title: "",
          status: "Passed",
          mandatory: true,
          remediation: "do it",
          ...c,
        })),
      },
    ],
  };
}

const UPDATE_TITLE = "Ensure no OS updates are pending";
const RESTART_TITLE = "Ensure the system has been restarted recently";

describe("getOsReminders", () => {
  it("returns nothing for a missing report or passing checks", () => {
    expect(getOsReminders(null)).toEqual([]);
    expect(
      getOsReminders(
        report([
          { title: UPDATE_TITLE, status: "Passed" },
          { title: RESTART_TITLE, status: "Passed" },
        ]),
      ),
    ).toEqual([]);
  });

  it("returns nothing when no known check is failing", () => {
    expect(
      getOsReminders(report([{ title: "Ensure something unrelated", status: "Failed" }])),
    ).toEqual([]);
  });

  it("aggregates a single update reminder with the remaining grace days", () => {
    const [r] = getOsReminders(
      report([{ title: UPDATE_TITLE, status: "Failed", grace_remaining_days: 5 }]),
    );
    expect(r.kind).toBe("update");
    expect(r.title).toBe("Updates are available");
    expect(r.graceRemainingDays).toBe(5);
    expect(r.overdue).toBe(false);
    expect(r.body).toContain("5 days left");
    expect(r.remediation).toBe("do it");
  });

  it("aggregates a single restart reminder and flags it overdue once grace is gone", () => {
    const [r] = getOsReminders(
      report([{ title: RESTART_TITLE, status: "Failed" }]),
    );
    expect(r.kind).toBe("restart");
    expect(r.title).toBe("Please restart your laptop");
    expect(r.graceRemainingDays).toBeUndefined();
    expect(r.overdue).toBe(true);
    expect(r.body).toContain("now non-compliant");
  });

  it("combines update + restart into ONE reminder for the same category", () => {
    const [r] = getOsReminders(
      report([
        { title: UPDATE_TITLE, status: "Failed", grace_remaining_days: 7 },
        { title: RESTART_TITLE, status: "Failed", grace_remaining_days: 3 },
      ]),
    );
    expect(getOsReminders(
      report([
        { title: UPDATE_TITLE, status: "Failed", grace_remaining_days: 7 },
        { title: RESTART_TITLE, status: "Failed", grace_remaining_days: 3 },
      ]),
    )).toHaveLength(1);
    expect(r.kind).toBe("both");
    expect(r.title).toBe("Updates and restart needed");
    expect(r.body).toContain("Install the pending system updates and restart");
    // Earliest deadline wins = 3 days
    expect(r.graceRemainingDays).toBe(3);
    expect(r.overdue).toBe(false);
    // "How to fix" target: the category the failing checks live in.
    expect(r.category).toBe("Operating system and updates");
  });

  it("flags the combined reminder overdue when any failing check has no grace left", () => {
    const [r] = getOsReminders(
      report([
        { title: UPDATE_TITLE, status: "Failed", grace_remaining_days: 2 },
        { title: RESTART_TITLE, status: "Failed" },
      ]),
    );
    expect(r.kind).toBe("both");
    expect(r.graceRemainingDays).toBeUndefined();
    expect(r.overdue).toBe(true);
  });

  it.each([null, undefined, NaN, "n/a"])(
    "treats missing/null/NaN grace as overdue, never a NaN count (%s)",
    (badGrace) => {
      const [r] = getOsReminders(
        report([
          { title: UPDATE_TITLE, status: "Failed", grace_remaining_days: badGrace as never },
        ]),
      );
      expect(r.overdue).toBe(true);
      expect(r.graceRemainingDays).toBeUndefined();
      expect(r.body).toContain("now non-compliant");
      // Must never render "NaN days" or an inconsistent count.
      expect(r.body).not.toContain("NaN");
    },
  );

  it.each(["failed", "FAILED", "Failed"])(
    "treats a failing check case-insensitively (%s)",
    (status) => {
      const [r] = getOsReminders(
        report([{ title: UPDATE_TITLE, status, grace_remaining_days: 2 }]),
      );
      expect(r?.kind).toBe("update");
      expect(r?.graceRemainingDays).toBe(2);
    },
  );

  it("uses singular for one day and ignores untested checks", () => {
    const [r] = getOsReminders(
      report([
        { title: UPDATE_TITLE, status: "Failed", grace_remaining_days: 1 },
        { title: RESTART_TITLE, status: "Untested" },
      ]),
    );
    expect(r?.kind).toBe("update");
    expect(r?.body).toContain("1 day left");
  });
});

describe("isReminderActionable (3-2-1 final countdown)", () => {
  const base = { category: "Operating system and updates" };
  it("is actionable at or below the threshold", () => {
    expect(
      isReminderActionable({ ...base, kind: "update" as const, title: "", body: "", remediation: "", graceRemainingDays: NOTIFY_GRACE_THRESHOLD_DAYS, overdue: false }),
    ).toBe(true);
    expect(
      isReminderActionable({ ...base, kind: "restart" as const, title: "", body: "", remediation: "", graceRemainingDays: 2, overdue: false }),
    ).toBe(true);
    expect(
      isReminderActionable({ ...base, kind: "restart" as const, title: "", body: "", remediation: "", graceRemainingDays: 1, overdue: false }),
    ).toBe(true);
  });

  it("is not actionable during a long grace window", () => {
    expect(
      isReminderActionable({ ...base, kind: "update" as const, title: "", body: "", remediation: "", graceRemainingDays: NOTIFY_GRACE_THRESHOLD_DAYS + 1, overdue: false }),
    ).toBe(false);
  });

  it("is always actionable once overdue", () => {
    expect(
      isReminderActionable({ ...base, kind: "both" as const, title: "", body: "", remediation: "", graceRemainingDays: undefined, overdue: true }),
    ).toBe(true);
  });
});

describe("claimDailyReminder", () => {
  function memoryStorage() {
    const m = new Map<string, string>();
    return { getItem: (k: string) => m.get(k) ?? null, setItem: (k: string, v: string) => void m.set(k, v) };
  }

  it("allows one reminder per kind per day", () => {
    const s = memoryStorage();
    const day1 = new Date(2026, 10, 1, 9, 0);
    expect(claimDailyReminder("update", day1, s)).toBe(true);
    expect(claimDailyReminder("update", new Date(2026, 10, 1, 18, 0), s)).toBe(false);
    expect(claimDailyReminder("restart", day1, s)).toBe(true);
    expect(claimDailyReminder("update", new Date(2026, 10, 2, 9, 0), s)).toBe(true);
  });

  it("formats the local day", () => {
    expect(dayKey(new Date(2026, 0, 5))).toBe("2026-01-05");
  });
});

describe("isReminderDueToday", () => {
  function memoryStorage() {
    const m = new Map<string, string>();
    return {
      getItem: (k: string) => m.get(k) ?? null,
      setItem: (k: string, v: string) => void m.set(k, v),
    };
  }

  it("is due until the reminder is claimed today, then not due", () => {
    const s = memoryStorage();
    const day1 = new Date(2026, 10, 1, 9, 0);
    expect(isReminderDueToday("update", day1, s)).toBe(true);
    claimDailyReminder("update", day1, s);
    expect(isReminderDueToday("update", day1, s)).toBe(false);
  });

  it("does not mutate storage, so a failed delivery stays due for retry", () => {
    const s = memoryStorage();
    const day1 = new Date(2026, 10, 1, 9, 0);
    expect(isReminderDueToday("update", day1, s)).toBe(true); // gate is read-only
    expect(s.getItem("wazuh_os_reminder_update")).toBeNull(); // nothing stamped yet
    // ...callers then claim only after a successful delivery:
    claimDailyReminder("update", day1, s);
    expect(s.getItem("wazuh_os_reminder_update")).toBe("2026-11-01");
  });
});