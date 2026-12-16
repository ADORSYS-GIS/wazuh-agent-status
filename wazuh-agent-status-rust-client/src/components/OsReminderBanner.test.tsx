import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";
import { render, screen, fireEvent, cleanup } from "@testing-library/react";
import { OsReminderBanner } from "./OsReminderBanner";
import type { OsReminder } from "../utils/osReminders";

const update: OsReminder = {
  kind: "update",
  title: "OS updates are pending",
  body: "Your computer has pending operating system updates.",
};

describe("OsReminderBanner", () => {
  const day = (y: number, m: number, d: number) => new Date(y, m - 1, d, 9, 0);

  beforeEach(() => {
    localStorage.clear();
    vi.useFakeTimers();
  });
  afterEach(() => {
    cleanup();
    vi.useRealTimers();
  });

  it("renders nothing without reminders", () => {
    vi.setSystemTime(day(2026, 12, 3));
    const { container } = render(<OsReminderBanner reminders={[]} onOpenCompliance={() => {}} />);
    expect(container.firstChild).toBeNull();
  });

  it("shows the reminder and opens the compliance view", () => {
    vi.setSystemTime(day(2026, 12, 3));
    const onOpen = vi.fn();
    render(<OsReminderBanner reminders={[update]} onOpenCompliance={onOpen} />);
    expect(screen.getByText("OS updates are pending")).toBeTruthy();
    fireEvent.click(screen.getByText("How to fix"));
    expect(onOpen).toHaveBeenCalledOnce();
  });

  it("can be dismissed, and stays dismissed across a remount that same day", () => {
    vi.setSystemTime(day(2026, 12, 3));
    render(<OsReminderBanner reminders={[update]} onOpenCompliance={() => {}} />);
    fireEvent.click(screen.getByLabelText("Dismiss"));
    expect(screen.queryByText("OS updates are pending")).toBeNull();

    // A fresh mount (e.g. after navigating) does not bring it back today.
    cleanup();
    render(<OsReminderBanner reminders={[update]} onOpenCompliance={() => {}} />);
    expect(screen.queryByText("OS updates are pending")).toBeNull();
  });

  it("reappears the next calendar day while still outstanding", () => {
    vi.setSystemTime(day(2026, 12, 3));
    render(<OsReminderBanner reminders={[update]} onOpenCompliance={() => {}} />);
    fireEvent.click(screen.getByLabelText("Dismiss"));
    expect(screen.queryByText("OS updates are pending")).toBeNull();

    cleanup();
    vi.setSystemTime(day(2026, 12, 4));
    render(<OsReminderBanner reminders={[update]} onOpenCompliance={() => {}} />);
    expect(screen.getByText("OS updates are pending")).toBeTruthy();
  });

  it("hides when the underlying check passes, even without dismissing", () => {
    // Visibility is driven by the reminders prop: when os_checks clears,
    // getOsReminders returns [] and the card disappears without any click.
    vi.setSystemTime(day(2026, 12, 3));
    const { rerender } = render(<OsReminderBanner reminders={[update]} onOpenCompliance={() => {}} />);
    expect(screen.getByText("OS updates are pending")).toBeTruthy();
    rerender(<OsReminderBanner reminders={[]} onOpenCompliance={() => {}} />);
    expect(screen.queryByText("OS updates are pending")).toBeNull();
  });
});
