import { describe, it, expect, vi } from "vitest";
import { render, screen, fireEvent } from "@testing-library/react";
import { OsReminderBanner } from "./OsReminderBanner";
import type { OsReminder } from "../utils/osReminders";

const update: OsReminder = {
  kind: "update",
  title: "Updates are available",
  body: "Install the pending system updates. 5 days left before your device becomes non-compliant.",
  remediation: "System Settings -> Software Update",
  category: "Operating system and updates",
  graceRemainingDays: 5,
  overdue: false,
};

const both: OsReminder = {
  kind: "both",
  title: "Updates and restart needed",
  body: "Install the pending system updates and restart your laptop. Your device is now non-compliant until this is done.",
  remediation: "Update then restart",
  category: "Operating system and updates",
  graceRemainingDays: undefined,
  overdue: true,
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

  it("renders a single combined card for the 'both' kind", () => {
    render(<OsReminderBanner reminders={[both]} onOpenCompliance={() => {}} />);
    expect(screen.getByText("Updates and restart needed")).toBeTruthy();
    // Exactly one card is rendered even though two checks are involved.
    expect(screen.getAllByRole("status")).toHaveLength(1);
  });

  it("marks the card as overdue (red) vs within grace (warning)", () => {
    const { rerender } = render(<OsReminderBanner reminders={[both]} onOpenCompliance={() => {}} />);
    const card = screen.getByText("Updates and restart needed").closest("[data-overdue]") as HTMLElement;
    expect(card.dataset.overdue).toBe("true");

    rerender(<OsReminderBanner reminders={[update]} onOpenCompliance={() => {}} />);
    const within = screen.getByText("Updates are available").closest("[data-overdue]") as HTMLElement;
    expect(within.dataset.overdue).toBe("false");
  });
});