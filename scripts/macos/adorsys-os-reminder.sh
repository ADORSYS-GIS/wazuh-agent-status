#!/usr/bin/env bash
# Wazuh Agent Status — OS update/restart reminder helper for macOS (ADR-0009).
# Copyright (C) 2026, ADORSYS GmbH & CO KG.
#
# Invoked by the privileged background server (wazuh-agent-status-rust-server):
#   adorsys-os-reminder.sh --state <updates|restart|both|overdue> \
#       --updates <true|false> --restart <true|false> \
#       --title <..> --body <..> --primary-label <..> --secondary-label <..>
#
# It runs as root (the daemon is a LaunchDaemon). Jobs:
#   1. Show a native dual-button dialog in the logged-in console user's Aqua
#      session via `osascript display dialog` (launchctl asuser / sudo -u).
#   2. On the primary action, run the confirmed OS update / restart workflow
#      (Option A). No system change or reboot occurs without explicit consent.
#
# Exit codes (must match src/os_reminder.rs EXIT_* constants):
#   0  = primary action ran and completed (or rebooted)
#   10 = user chose "Remind me later" / dismissed
#   11 = user cancelled the final confirmation (no system change)
#   20 = no active GUI session could be reached (do not claim the slot)

if [[ -n "$BASH_VERSION" ]]; then
    set -euo pipefail
else
    set -eu
fi

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

if [[ -f "$SCRIPT_DIR/../shared/utils.sh" ]]; then
    . "$SCRIPT_DIR/../shared/utils.sh"
fi

ICON_PATH='/Library/Application Support/Ossec/adorsys-logo.png'
LOG_FILE='/Library/Ossec/logs/active-responses.log'

log() {
    local level="$1"; shift
    local message="$*"
    local timestamp
    timestamp=$(date +"%Y-%m-%d %H:%M:%S")
    printf '%s %s %s\n' "${timestamp}" "${level}" "${message}" >> "${LOG_FILE}"
    return 0
}

echoerr() { printf '%s\n' "$*" >&2; }

# Parse CLI args passed by the server.
STATE=""
UPDATES=""
RESTART=""
TITLE="Wazuh Agent Status"
BODY=""
PRIMARY_LABEL="Update now"
SECONDARY_LABEL="Remind me later"

while (($#)); do
    case "$1" in
        --state) STATE="${2:-}"; shift 2 ;;
        --updates) UPDATES="${2:-}"; shift 2 ;;
        --restart) RESTART="${2:-}"; shift 2 ;;
        --title) TITLE="${2:-}"; shift 2 ;;
        --body) BODY="${2:-}"; shift 2 ;;
        --primary-label) PRIMARY_LABEL="${2:-}"; shift 2 ;;
        --secondary-label) SECONDARY_LABEL="${2:-}"; shift 2 ;;
        *) echoerr "Unknown option: $1"; exit 1 ;;
    esac
done

if [[ -z "$STATE" ]] || [[ -z "$PRIMARY_LABEL" ]] || [[ -z "$SECONDARY_LABEL" ]]; then
    echoerr "os-reminder: missing required arguments"
    exit 1
fi

# ── Resolve the logged-in console user (the owner of the GUI session) ─────────
REAL_USER="${REAL_USER:-}"
if [[ -z "$REAL_USER" ]] || [[ "$REAL_USER" == "root" ]]; then
    if command -v get_real_user >/dev/null 2>&1; then
        REAL_USER="$(get_real_user)"
    else
        REAL_USER="$(stat -f '%Su' /dev/console 2>/dev/null || true)"
    fi
fi

if [[ -z "$REAL_USER" ]] || [[ "$REAL_USER" == "root" ]] || [[ "$REAL_USER" == "loginwindow" ]]; then
    log "WARN" "os-reminder: no non-root console user (${REAL_USER:-none}); deferring."
    exit 20
fi

AS_USER=()
if [[ "$(id -u)" -eq 0 ]] && [[ "$REAL_USER" != "$(id -un)" ]]; then
    # Run osascript as the logged-in GUI user so the dialog shows on their screen.
    AS_USER=(sudo -u "$REAL_USER")
fi

ICON_ARG=""
[[ -f "$ICON_PATH" ]] && ICON_ARG="with icon POSIX file \"$ICON_PATH\""

# Run an osascript snippet in the user's GUI session; returns its stdout.
osascript_user() {
    local code="$1"
    if ((${#AS_USER[@]})); then
        "${AS_USER[@]}" osascript -e "$code" 2>/dev/null || return $?
    else
        osascript -e "$code" 2>/dev/null || return $?
    fi
}

# Show the dual-button dialog and return the button name.
show_prompt() {
    # AppleScript: escape single quotes and double quotes for the literal.
    local esc_title esc_body esc_primary esc_secondary
    esc_title=$(printf '%s' "$TITLE" | sed 's/\\/\\\\/g; s/"/\\"/g')
    esc_body=$(printf '%s' "$BODY" | sed 's/\\/\\\\/g; s/"/\\"/g')
    esc_primary=$(printf '%s' "$PRIMARY_LABEL" | sed 's/\\/\\\\/g; s/"/\\"/g')
    esc_secondary=$(printf '%s' "$SECONDARY_LABEL" | sed 's/\\/\\\\/g; s/"/\\"/g')

    local code="try
        set userChoice to button returned of (display dialog \"$esc_body\" buttons {\"$esc_secondary\", \"$esc_primary\"} default button \"$esc_primary\" with title \"$esc_title\" $ICON_ARG)
        return userChoice
    on error
        return \"$esc_secondary\"
    end try"

    local choice
    choice=$(osascript_user "$code") || {
        # osascript failed to reach the user session.
        log "WARN" "os-reminder: osascript dialog could not be shown to $REAL_USER."
        return 20
    }
    if [[ "$choice" == "$PRIMARY_LABEL" ]]; then
        return 0
    fi
    return 10
}

# Explicit final confirmation before a reboot.
confirm_restart() {
    local msg="Save your work: the computer will restart now to apply the changes. Restart now?"
    local esc_secondary esc_msg
    esc_secondary=$(printf '%s' "$SECONDARY_LABEL" | sed 's/\\/\\\\/g; s/"/\\"/g')
    esc_msg=$(printf '%s' "$msg" | sed 's/\\/\\\\/g; s/"/\\"/g')

    local code="try
        set userChoice to button returned of (display dialog \"$esc_msg\" buttons {\"$esc_secondary\", \"Restart now\"} default button \"Restart now\" with title \"Wazuh Agent Status\" $ICON_ARG)
        return userChoice
    on error
        return \"$esc_secondary\"
    end try"

    local choice
    choice=$(osascript_user "$code") || return 11
    [[ "$choice" == "Restart now" ]] && return 0
    return 11
}

notify_result() {
    local msg="$1"
    local esc_title esc_msg
    esc_title=$(printf '%s' "$TITLE" | sed 's/\\/\\\\/g; s/"/\\"/g')
    esc_msg=$(printf '%s' "$msg" | sed 's/\\/\\\\/g; s/"/\\"/g')
    local code="try
        display notification \"$esc_msg\" with title \"$esc_title\"
    end try"
    osascript_user "$code" >/dev/null 2>&1 || true
}

# ── OS update / restart workflows (Option A, run as root) ─────────────────────

run_updates() {
    log "INFO" "os-reminder: user chose to update now (state=${STATE})."
    local output rc=0
    output=$(softwareupdate -ia 2>/dev/null) || rc=$?
    if [[ "$rc" -eq 0 ]]; then
        notify_result "Operating system updates installed successfully."
        log "INFO" "os-reminder: updates installed successfully."
        return 0
    fi
    notify_result "OS update failed. Run 'softwareupdate -ia' manually for details."
    log "WARN" "os-reminder: softwareupdate failed with rc=$rc."
    return 1
}

reboot_system() {
    log "INFO" "os-reminder: user confirmed restart; rebooting."
    # Prefer the native macOS graphical restart so unsaved work is handled by
    # the system's own confirmation (falls back to the CLI safe restart).
    osascript -e 'tell application "loginwindow" to «event aevtrrst»' >/dev/null 2>&1 \
        || shutdown -r now
    return 0
}

dispatch_primary() {
    case "$STATE" in
        updates)
            run_updates || exit 1
            if confirm_restart; then
                reboot_system
            fi
            exit 0
            ;;
        restart)
            if confirm_restart; then
                reboot_system
                exit 0
            fi
            exit 11
            ;;
        both)
            # The "Update now" button just runs the update; the user restarts
            # separately after the install completes (see the message copy).
            run_updates || exit 1
            exit 0
            ;;
        overdue)
            if [[ "$UPDATES" == "true" ]]; then
                run_updates || exit 1
                if [[ "$RESTART" == "true" ]] && confirm_restart; then
                    reboot_system
                fi
                exit 0
            elif [[ "$RESTART" == "true" ]]; then
                if confirm_restart; then
                    reboot_system
                    exit 0
                fi
                exit 11
            fi
            notify_result "No outstanding OS updates or restarts were found."
            exit 0
            ;;
        *)
            echoerr "os-reminder: unknown state '$STATE'"
            exit 1
            ;;
    esac
}

# ── Main ──────────────────────────────────────────────────────────────────────
show_prompt
CHOSEN=$?
case "$CHOSEN" in
    20)
        log "WARN" "os-reminder: no active GUI session; deferring."
        exit 20
        ;;
    10)
        log "INFO" "os-reminder: user chose 'Remind me later' or dismissed."
        exit 10
        ;;
esac

log "INFO" "os-reminder: primary action selected for state=${STATE}."
dispatch_primary