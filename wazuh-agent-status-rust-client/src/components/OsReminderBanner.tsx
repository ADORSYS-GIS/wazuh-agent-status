import { useMemo, useState } from "react";
import type { OsReminder } from "../utils/osReminders";

const DISMISS_KEY = "wazuh_os_reminder_dismissed";

/** Local calendar day as YYYY-MM-DD. */
function dayKey(d: Date): string {
  const y = d.getFullYear();
  const m = String(d.getMonth() + 1).padStart(2, "0");
  const day = String(d.getDate()).padStart(2, "0");
  return `${y}-${m}-${day}`;
}

/** Per-kind dismissal day stored as JSON: { update?: "YYYY-MM-DD", restart?: "YYYY-MM-DD" }. */
function readDismissed(): Record<string, string> {
  const raw = localStorage.getItem(DISMISS_KEY);
  if (!raw) return {};
  try {
    return JSON.parse(raw) as Record<string, string>;
  } catch {
    return {};
  }
}
function persistDismissed(kind: string, day: string) {
  const m = readDismissed();
  m[kind] = day;
  localStorage.setItem(DISMISS_KEY, JSON.stringify(m));
}

// In-app reminder to update / restart (ADR-0009). Shown on every OS while the
// local `os_checks` signal has updates/restart outstanding. Dismissal is
// persistent per day: the card stays until the user clicks ✕ or "How to fix",
// and (if dismissed) returns the next calendar day.
export function OsReminderBanner({
  reminders,
  onOpenCompliance,
}: Readonly<{
  reminders: OsReminder[];
  onOpenCompliance: (checkTitle?: string) => void;
}>) {
  const [dismissed, setDismissed] = useState<Record<string, string>>(() => readDismissed());
  const today = dayKey(new Date());

  const visible = useMemo(
    () => reminders.filter((r) => dismissed[r.kind] !== today),
    [reminders, dismissed, today],
  );
  if (visible.length === 0) return null;

  const dismiss = (kind: string) => {
    persistDismissed(kind, today);
    setDismissed((d) => ({ ...d, [kind]: today }));
  };

  return (
    <div role="status" aria-live="polite" style={{ display: "flex", flexDirection: "column", gap: "8px", margin: "12px 20px 0" }}>
      {visible.map((r) => {
        const accent = "var(--warning)";
        return (
          <div
            key={r.kind}
            style={{
              display: "flex",
              alignItems: "center",
              gap: "12px",
              padding: "10px 12px",
              background: "var(--card-bg)",
              border: `1px solid ${accent}`,
              borderRadius: "8px",
              fontSize: "0.8rem",
            }}
          >
            <span aria-hidden="true">{r.kind === "update" ? "⬆️" : "🔄"}</span>
            <div style={{ flex: 1 }}>
              <div style={{ fontWeight: 600, color: accent }}>{r.title}</div>
              <div style={{ color: "var(--text-dim)" }}>{r.body}</div>
            </div>
            <button type="button" className="settings-ai-btn settings-ai-btn-outline" onClick={() => onOpenCompliance(r.checkTitle)}>
              How to fix
            </button>
            <button
              type="button"
              aria-label="Dismiss"
              title="Dismiss for the rest of the day"
              onClick={() => dismiss(r.kind)}
              style={{ background: "none", border: "none", color: "var(--text-dim)", cursor: "pointer" }}
            >
              ✕
            </button>
          </div>
        );
      })}
    </div>
  );
}
