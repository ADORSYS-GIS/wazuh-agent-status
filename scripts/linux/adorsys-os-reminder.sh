#!/usr/bin/env bash
# Wazuh Agent Status — OS update/restart reminder helper for Linux (ADR-0009).
# Copyright (C) 2026, ADORSYS GmbH & CO KG.
#
# Invoked by the privileged background server (wazuh-agent-status-rust-server):
#   adorsys-os-reminder.sh --state <updates|restart|both|overdue> \
#       --updates <true|false> --restart <true|false> \
#       --title <..> --body <..> --primary-label <..> --secondary-label <..>
#
# It runs as root (either the daemon runs as root, or via a scoped NOPASSWD
# sudoers entry). Its jobs:
#   1. Show a native dual-button prompt in the logged-in GUI user's session
#      (notify-send -A with zenity/kdialog fallback).
#   2. On the primary action, run the confirmed OS update / restart workflow
#      (Option A). No OS modification or reboot happens without explicit user
#      interaction.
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

# Resolve shared utils if present locally, otherwise fall back to self-contained
# helpers (the script can be run straight from the active-response dir).
if [[ -f "$SCRIPT_DIR/../shared/utils.sh" ]]; then
    . "$SCRIPT_DIR/../shared/utils.sh"
fi

ICON_PATH='/usr/share/pixmaps/adorsys-logo.png'
LOG_FILE='/var/ossec/logs/active-responses.log'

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

# ── Locate the logged-in GUI user and their graphical session ─────────────────
REAL_USER="${REAL_USER:-}"
if [[ -z "$REAL_USER" ]] || [[ "$REAL_USER" == "root" ]]; then
    if command -v get_real_user >/dev/null 2>&1; then
        REAL_USER="$(get_real_user)"
    else
        # Minimal local fallback (no utils.sh): assume the session owner.
        REAL_USER="$(ls -ld /run/user/* 2>/dev/null | head -n1 | awk '{print $3}' || true)"
        [[ -n "$REAL_USER" ]] || REAL_USER="$(who 2>/dev/null | awk '{print $1}' | head -n1 || true)"
    fi
fi

if [[ -z "$REAL_USER" ]] || [[ "$REAL_USER" == "root" ]] || [[ "$REAL_USER" == "gdm" ]]; then
    log "WARN" "os-reminder: cannot resolve a non-root GUI user (${REAL_USER:-none}); deferring."
    exit 20
fi

USER_UID="$(id -u "$REAL_USER" 2>/dev/null || true)"
[[ -n "$USER_UID" ]] || { log "WARN" "os-reminder: no UID for user $REAL_USER"; exit 20; }

DBUS_PATH="/run/user/$USER_UID/bus"
DISPLAY_VAR="${DISPLAY:-:0}"
WAYLAND_DISPLAY_VAR="${WAYLAND_DISPLAY:-}"

# Only run when the target user actually owns a graphical session.
if [[ ! -S "$DBUS_PATH" ]] && [[ -z "$WAYLAND_DISPLAY_VAR" ]]; then
    log "WARN" "os-reminder: no active graphical session (no D-Bus at $DBUS_PATH); deferring."
    exit 20
fi

# Run a command in the target user's session. ROOT_SESSION_PREFIX is a no-op when
# the script is already running as the target user.
if [[ "$(id -u)" -eq 0 ]] && [[ "$REAL_USER" != "$(id -un)" ]]; then
    AS_USER=(sudo -u "$REAL_USER" env DISPLAY="$DISPLAY_VAR" DBUS_SESSION_BUS_ADDRESS="unix:path=$DBUS_PATH")
    [[ -z "$WAYLAND_DISPLAY_VAR" ]] || AS_USER=(sudo -u "$REAL_USER" env DISPLAY="$DISPLAY_VAR" WAYLAND_DISPLAY="$WAYLAND_DISPLAY_VAR" DBUS_SESSION_BUS_ADDRESS="unix:path=$DBUS_PATH")
else
    AS_USER=(env DISPLAY="$DISPLAY_VAR" DBUS_SESSION_BUS_ADDRESS="unix:path=$DBUS_PATH")
fi

# ── Notification helpers ───────────────────────────────────────────────────────

notify_passive() {
    local args=()
    [[ -f "$ICON_PATH" ]] && args=(-i "$ICON_PATH")
    "${AS_USER[@]}" notify-send --app-name=Wazuh -u critical "${args[@]}" "${1:-$TITLE}" "${2:-$BODY}" >/dev/null 2>&1 || true
}

# Show the dual-button prompt and print the chosen action id to stdout:
#   "primary" or "remind_later". Returns its exit code in $?
show_prompt() {
    local ICON=()
    [[ -f "$ICON_PATH" ]] && ICON=(-i "$ICON_PATH")

    if command -v notify-send >/dev/null 2>&1 \
        && notify-send --help 2>&1 | grep -q -- '--action'; then
        # notify-send with action buttons: the selected action id is echoed.
        local action
        action=$("${AS_USER[@]}" notify-send --app-name=Wazuh -u critical "${ICON[@]}" \
            -A "primary=${PRIMARY_LABEL}" -A "remind_later=${SECONDARY_LABEL}" \
            "$TITLE" "$BODY" 2>/dev/null) || true
        if [[ "${action}" == "primary" ]]; then
            return 0
        fi
        # Anything else (remind_later, dismissed/timeout, unsupported daemon)
        # is treated as "remind me later" — never make an unconfirmed change.
        return 10
    fi

    # notify-send lacks --action: prefer a native dialog when available.
    if command -v zenity >/dev/null 2>&1; then
        if "${AS_USER[@]}" zenity --question --title="$TITLE" --text="$BODY" \
            --ok-label="${PRIMARY_LABEL}" --cancel-label="${SECONDARY_LABEL}" \
            --width=420 >/dev/null 2>&1; then
            return 0
        else
            return 10   # cancel / close
        fi
    fi
    if command -v kdialog >/dev/null 2>&1; then
        if "${AS_USER[@]}" kdialog --title "$TITLE" --yesno "$BODY" \
            --yes-label "${PRIMARY_LABEL}" --no-label "${SECONDARY_LABEL}" >/dev/null 2>&1; then
            return 0
        else
            return 10
        fi
    fi

    # No interactive UI at all: passive notification only, safe "remind later".
    notify_passive "$TITLE" "$BODY"
    return 10
}

# Ask an explicit final confirmation before a reboot (no unsaved-work loss).
confirm_restart() {
    local ICON=()
    [[ -f "$ICON_PATH" ]] && ICON=(-i "$ICON_PATH")
    local msg="Save your work: the computer will restart now to apply the changes. Restart now?"
    if command -v notify-send >/dev/null 2>&1 \
        && notify-send --help 2>&1 | grep -q -- '--action'; then
        local action
        action=$("${AS_USER[@]}" notify-send --app-name=Wazuh -u critical "${ICON[@]}" \
            -A "restart=Restart now" -A "later=${SECONDARY_LABEL}" \
            "$TITLE" "$msg" 2>/dev/null) || true
        [[ "${action}" == "restart" ]] && return 0
        return 11
    fi
    if command -v zenity >/dev/null 2>&1; then
        "${AS_USER[@]}" zenity --question --title="$TITLE" --text="$msg" \
            --ok-label="Restart now" --cancel-label="${SECONDARY_LABEL}" --width=420 >/dev/null 2>&1 \
            && return 0 || return 11
    fi
    if command -v kdialog >/dev/null 2>&1; then
        "${AS_USER[@]}" kdialog --title "$TITLE" --yesno "$msg" \
            --yes-label "Restart now" --no-label "${SECONDARY_LABEL}" >/dev/null 2>&1 \
            && return 0 || return 11
    fi
    return 11
}

notify_result() {
    local msg="$1"
    "${AS_USER[@]}" notify-send --app-name=Wazuh -u critical "${TITLE}" "$msg" >/dev/null 2>&1 || true
}

# ── OS update / restart workflows (Option A, run as root) ─────────────────────

run_updates() {
    log "INFO" "os-reminder: user chose to update now (state=${STATE})."
    local rc=0
    if command -v apt-get >/dev/null 2>&1; then
        # Wait up to 5 min for the dpkg/apt lock (e.g. unattended-upgrades) so a
        # concurrent refresh doesn't immediately fail the install with rc=100.
        apt-get -o DPkg::Lock::Timeout=300 -y update >/dev/null 2>>"$LOG_FILE" || true
        apt-get -o DPkg::Lock::Timeout=300 -y upgrade >>"$LOG_FILE" 2>&1 || rc=$?
    elif command -v dnf >/dev/null 2>&1; then
        dnf -y upgrade >>"$LOG_FILE" 2>&1 || rc=$?
    elif command -v zypper >/dev/null 2>&1; then
        zypper --non-interactive update >>"$LOG_FILE" 2>&1 || rc=$?
    else
        notify_result "Could not detect a supported package manager."
        log "WARN" "os-reminder: no supported package manager found for update."
        return 1
    fi

    if [[ "$rc" -eq 0 ]]; then
        notify_result "Operating system updates installed successfully."
        log "INFO" "os-reminder: updates installed successfully."
        return 0
    fi
    notify_result "OS update failed. See /var/ossec/logs/active-responses.log for details."
    log "WARN" "os-reminder: update failed with rc=$rc."
    return 1
}

reboot_system() {
    log "INFO" "os-reminder: user confirmed restart; rebooting."
    if command -v systemctl >/dev/null 2>&1; then
        systemctl reboot
    else
        shutdown -r now
    fi
    return 0
}

# Enters the workflow for a primary action, based on the reminder state.
# Returns 0 on completed action, 10 if the user deferred/cancelled, 11 on bad input.
dispatch_primary() {
    case "$STATE" in
        updates)
            run_updates || exit 1
            # Some updates require a reboot; let the user decide deliberately.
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
            # Inspect current flags and route to the matching workflow.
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
if [[ "$CHOSEN" -eq 10 ]]; then
    log "INFO" "os-reminder: user chose 'Remind me later' or dismissed."
    exit 10
fi

# cross-platform final safety: only the primary action reaches here.
log "INFO" "os-reminder: primary action selected for state=${STATE}."
dispatch_primary