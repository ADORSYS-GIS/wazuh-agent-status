import { describe, it, expect, vi, beforeEach } from "vitest";
import { render, screen, waitFor } from "@testing-library/react";
import { ComplianceView } from "./ComplianceView";
import type { AgentStatus, ComplianceReport } from "../types/agent";

// ComplianceView talks to the Tauri runtime via invoke; stub it here.
vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
import { invoke } from "@tauri-apps/api/core";
const invokeMock = vi.mocked(invoke);

const agentStatus: AgentStatus = {
  status: "Active",
  connection: "Connected",
  version: "4.8.0",
  tray_version: "1.2.0",
  groups: [],
  self_healing_enabled: true,
  agent_id: "007",
  agent_name: "bond",
};

const report: ComplianceReport = {
  agent_id: "007",
  agent_name: "bond",
  os: "macOS",
  score: 70,
  compliance_status: "non-compliant",
  total_passed_count: 0,
  total_failed_count: 2,
  total_untested_count: 0,
  categories: [
    {
      name: "Operating system and updates",
      status: "Failed",
      passed_count: 0,
      failed_count: 2,
      untested_count: 0,
      checks: [
        {
          check_id: 1,
          title: "Ensure no OS updates are pending",
          status: "Failed",
          mandatory: true,
          remediation: "Update the system",
        },
        {
          check_id: 2,
          title: "Ensure the system has been restarted recently",
          status: "Failed",
          mandatory: true,
          remediation: "Restart the laptop",
        },
      ],
    },
    {
      name: "Filesystem",
      status: "Passed",
      passed_count: 3,
      failed_count: 0,
      untested_count: 0,
      checks: [
        {
          check_id: 3,
          title: "Ensure a hard disk is installed",
          status: "Passed",
          mandatory: true,
          remediation: "",
        },
      ],
    },
  ],
};

beforeEach(() => {
  invokeMock.mockReset();
  invokeMock.mockImplementation((cmd: string) => {
    if (cmd === "get_ai_status") return Promise.resolve({ configured: false, provider: null });
    if (cmd === "fetch_compliance") return Promise.resolve(report);
    return Promise.resolve(null);
  });
  if (typeof Element.prototype.scrollIntoView !== "function") {
    Element.prototype.scrollIntoView = vi.fn();
  }
  (Element.prototype.scrollIntoView as ReturnType<typeof vi.fn>).mockClear();
});

describe("ComplianceView focus drill (from an OS reminder)", () => {
  it("expands the target category and filters to failed checks when a focus is requested", async () => {
    render(
      <ComplianceView
        agentStatus={agentStatus}
        focusCategory="Operating system and updates"
        focusNonce={1}
      />,
    );

    // Wait for the category to expand so its (failed) checks become visible.
    await waitFor(() => {
      expect(screen.getByText("Ensure no OS updates are pending")).toBeTruthy();
    });
    // The failed filter hides the passed "Filesystem" checks.
    expect(screen.queryByText("Ensure a hard disk is installed")).toBeNull();
  });

  it("scrolls the focused category into view", async () => {
    render(
      <ComplianceView
        agentStatus={agentStatus}
        focusCategory="Operating system and updates"
        focusNonce={1}
      />,
    );
    // The drill schedules a smooth scroll on a 80ms timer once the report is loaded.
    await waitFor(() => {
      expect(Element.prototype.scrollIntoView).toHaveBeenCalled();
    });
  });
});