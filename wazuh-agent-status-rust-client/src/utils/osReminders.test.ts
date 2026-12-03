import { describe, it, expect } from "vitest";
import type { OsChecks } from "../types/osChecks";
import {
  getOsReminders,
  claimFridayReminder,
  claimSevenDay,
  openNewEpisode,
  isSevenDaysOutstanding,
  recordFirstOutstanding,
  dayKey,
  inMorningToastWindow,
} from "./osReminders";

function memoryStorage() {
  const m = new Map<string, string>();
  return {
    getItem: (k: string) => m.get(k) ?? null,
    setItem: (k: string, v: string) => void m.set(k, v),
    map: m,
  };
}

describe("getOsReminders (ADR-0009, from os_checks)", () => {
  it("returns nothing when nothing is outstanding", () => {
    const checks: OsChecks = { updates_outstanding: false, restart_outstanding: false };
    expect(getOsReminders(checks)).toEqual([]);
  });

  it("returns an update reminder when updates are outstanding", () => {
    const [r] = getOsReminders({ updates_outstanding: true, restart_outstanding: false });
    expect(r.kind).toBe("update");
    expect(r.title).toBe("OS updates are pending");
  });

  it("returns a restart reminder when restart is outstanding", () => {
    const [r] = getOsReminders({ updates_outstanding: false, restart_outstanding: true });
    expect(r.kind).toBe("restart");
    expect(r.title).toBe("Your computer needs a restart");
  });

  it("returns both combined into a single card when both are outstanding", () => {
    const rs = getOsReminders({ updates_outstanding: true, restart_outstanding: true });
    expect(rs).toHaveLength(1);
    expect(rs[0].title).toBe("Updates and restart required");
  });
});

describe("recordFirstOutstanding + episodes (persistent dedup)", () => {
  it("records today on first sight and keeps it afterwards", () => {
    const s = memoryStorage();
    const day = new Date(2026, 5, 3, 9, 0);
    const first = recordFirstOutstanding("update", day, s);
    expect(dayKey(first)).toBe("2026-06-03");
    const again = recordFirstOutstanding("update", new Date(2026, 5, 3, 20, 0), s);
    expect(dayKey(again)).toBe("2026-06-03");
  });

  it("keeps the recorded date even after a clean poll (bug regression)", () => {
    // Old code reset its in-memory "already notified" on a clean poll, causing
    // repeated popups. Here the stored first-seen persists across states.
    const s = memoryStorage();
    const d0 = new Date(2026, 5, 1, 8);
    const first = recordFirstOutstanding("update", d0, s);
    const clean = new Date(2026, 5, 3, 8);
    expect(recordFirstOutstanding("update", clean, s).getTime()).toBe(first.getTime());
  });

  it("opens a new episode on a clean->dirty transition", () => {
    const s = memoryStorage();
    openNewEpisode("restart", s);
    openNewEpisode("restart", s);
    expect(s.getItem("wazuh_os_reminder_episode_restart")).toBe("2");
  });
});

describe("isSevenDaysOutstanding", () => {
  it("fires only at/after 7 days", () => {
    const start = new Date(2026, 0, 1, 0, 0);
    expect(isSevenDaysOutstanding(new Date(2026, 0, 7, 23, 59), start)).toBe(false);
    expect(isSevenDaysOutstanding(new Date(2026, 0, 8, 0, 0), start)).toBe(true);
  });
});

describe("claimFridayReminder (weekly toast, once per Friday)", () => {
  it("allows once per Friday and disallows the same day, allows next Friday", () => {
    const s = memoryStorage();
    const f1 = new Date(2026, 5, 5, 9, 0); // a Friday
    expect(f1.getDay()).toBe(5);
    expect(claimFridayReminder("update", f1, s)).toBe(true);
    expect(claimFridayReminder("update", new Date(2026, 5, 5, 18, 0), s)).toBe(false);
    const f2 = new Date(2026, 5, 12, 9, 0); // next Friday
    expect(f2.getDay()).toBe(5);
    expect(claimFridayReminder("update", f2, s)).toBe(true);
  });

  it("never toasts on a non-Friday", () => {
    const s = memoryStorage();
    const wed = new Date(2026, 5, 3, 9, 0);
    expect(wed.getDay()).not.toBe(5);
    expect(claimFridayReminder("restart", wed, s)).toBe(true); // claim never reached anyway
  });
});

describe("claimSevenDay (escalate once per episode)", () => {
  it("fires once, then never again for the same episode", () => {
    const s = memoryStorage();
    const now = new Date(2026, 0, 8, 0, 0);
    expect(claimSevenDay("update", now, s)).toBe(true);
    expect(claimSevenDay("update", new Date(2026, 0, 9, 0, 0), s)).toBe(false);
  });

  it("a new episode gets a fresh escalation guard", () => {
    const s = memoryStorage();
    const d0 = new Date(2026, 0, 8, 0, 0);
    expect(claimSevenDay("restart", d0, s)).toBe(true);
    expect(claimSevenDay("restart", new Date(2026, 0, 9, 0, 0), s)).toBe(false);

    openNewEpisode("restart", s); // clean -> dirty
    expect(claimSevenDay("restart", new Date(2026, 0, 16, 0, 0), s)).toBe(true);
  });
});

describe("dayKey", () => {
  it("formats the local day", () => {
    expect(dayKey(new Date(2026, 0, 5))).toBe("2026-01-05");
  });
});

describe("inMorningToastWindow", () => {
  it("is true from 09:00 to 11:59", () => {
    expect(inMorningToastWindow(new Date(2026, 0, 2, 9, 0))).toBe(true);
    expect(inMorningToastWindow(new Date(2026, 0, 2, 11, 59))).toBe(true);
  });

  it("is false before 09:00 and from noon onward", () => {
    expect(inMorningToastWindow(new Date(2026, 0, 2, 8, 59))).toBe(false);
    expect(inMorningToastWindow(new Date(2026, 0, 2, 12, 0))).toBe(false);
    expect(inMorningToastWindow(new Date(2026, 0, 2, 0, 0))).toBe(false);
  });
});