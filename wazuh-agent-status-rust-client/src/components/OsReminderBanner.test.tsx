import { describe, it, expect, vi } from "vitest";
import { render, screen, fireEvent } from "@testing-library/react";
import { OsReminderBanner } from "./OsReminderBanner";
import type { OsReminder } from "../utils/osReminders";

const update: OsReminder = {
  kind: "update",
  title: "Updates are available",
  body: "Install the pending system updates. Your device is now non-compliant until this is done.",
  remediation: "System Settings -> Software Update",
};

describe("OsReminderBanner", () => {
  it("renders nothing without reminders", () => {
    const { container } = render(<OsReminderBanner reminders={[]} onOpenCompliance={() => {}} />);
    expect(container.firstChild).toBeNull();
  });

  it("shows the reminder and opens the compliance view", () => {
    const onOpen = vi.fn();
    render(<OsReminderBanner reminders={[update]} onOpenCompliance={onOpen} />);
    expect(screen.getByText("Updates are available")).toBeTruthy();
    fireEvent.click(screen.getByText("How to fix"));
    expect(onOpen).toHaveBeenCalledOnce();
  });

  it("can be dismissed", () => {
    render(<OsReminderBanner reminders={[update]} onOpenCompliance={() => {}} />);
    fireEvent.click(screen.getByLabelText("Dismiss"));
    expect(screen.queryByText("Updates are available")).toBeNull();
  });
});
