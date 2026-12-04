#!/bin/bash
# Linux upgrade script from ADORSYS.
# Copyright (C) 2025, ADORSYS GmbH & CO KG.

# Check if we're running in bash; if not, adjust behavior
if [[ -n "$BASH_VERSION" ]]; then
    set -euo pipefail
else
    set -eu
fi

readonly WAZUH_AGENT_STATUS_REPO_REF="main"
readonly WAZUH_AGENT_STATUS_REPO_URL="https://raw.githubusercontent.com/ADORSYS-GIS/wazuh-agent-status/$WAZUH_AGENT_STATUS_REPO_REF"
readonly WAZUH_AGENT_REPO_REF="${WAZUH_AGENT_REPO_REF:-main}"
readonly AWK_PRINT_FIRST_COL='{print $1}'

# Bootstrap: validate URL before downloading utils.sh
case "$WAZUH_AGENT_STATUS_REPO_URL" in https://*) ;; *) echo "[ERROR] WAZUH_AGENT_STATUS_REPO_URL must use HTTPS" >&2; exit 1 ;; esac

# Source shared utilities
TMP_DIR=$(mktemp -d)
export CHECKSUMS_FILE="$TMP_DIR/checksums.sha256"
if ! curl -fsSL "${WAZUH_AGENT_STATUS_REPO_URL}/scripts/shared/utils.sh" -o "$TMP_DIR/utils.sh"; then
    echo "Failed to download utils.sh"
    exit 1
fi

# Function to calculate SHA256 (cross-platform bootstrap)
calculate_sha256_bootstrap() {
    local file="$1"
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$file" | awk "$AWK_PRINT_FIRST_COL"
    else
        shasum -a 256 "$file" | awk "$AWK_PRINT_FIRST_COL"
    fi
    return 0
}

# Download checksums and verify utils.sh integrity BEFORE sourcing it
if ! curl -fsSL "${WAZUH_AGENT_STATUS_REPO_URL}/checksums.sha256" -o "$CHECKSUMS_FILE"; then
    echo "Failed to download checksums.sha256"
    exit 1
fi

EXPECTED_HASH=$(grep "scripts/shared/utils.sh" "$CHECKSUMS_FILE" | awk "$AWK_PRINT_FIRST_COL")
ACTUAL_HASH=$(calculate_sha256_bootstrap "$TMP_DIR/utils.sh")

if [[ -z "$EXPECTED_HASH" ]] || [[ "$EXPECTED_HASH" != "$ACTUAL_HASH" ]]; then
    echo "Error: Checksum verification failed for utils.sh" >&2
    echo "Expected hash: $EXPECTED_HASH" >&2
    echo "Actual hash: $ACTUAL_HASH" >&2
    exit 1
fi

. "$TMP_DIR/utils.sh"
enforce_https_url "$WAZUH_AGENT_STATUS_REPO_URL" "WAZUH_AGENT_STATUS_REPO_URL"
ensure_os "Linux"

trap cleanup EXIT

# Enforce amd64 on Linux
ARCH=$(detect_architecture)
if [[ "$ARCH" != "amd64" ]]; then
    error_exit "Unsupported architecture: $ARCH. Only amd64 is supported on Linux."
fi

# Environment Variables with Defaults
CURRENT_MANAGER=""
if [[ -f "/var/ossec/etc/ossec.conf" ]]; then
    CURRENT_MANAGER=$(grep -m 1 '<address>' /var/ossec/etc/ossec.conf | sed 's/.*<address>\(.*\)<\/address>.*/\1/')
fi

if [[ -n "$CURRENT_MANAGER" ]]; then
    WAZUH_MANAGER=${WAZUH_MANAGER:-"$CURRENT_MANAGER"}
else
    WAZUH_MANAGER=${WAZUH_MANAGER:-"wazuh.example.com"}
fi
readonly WAZUH_AGENT_REPO_URL="https://raw.githubusercontent.com/ADORSYS-GIS/wazuh-agent/$WAZUH_AGENT_REPO_REF"

# Linux-specific constants
ICON_PATH='/usr/share/pixmaps/adorsys-logo.png'
LOG_FILE='/var/ossec/logs/active-responses.log'
UPGRADE_SCRIPT_PATH='/var/ossec/active-response/bin/adorsys-update.sh'
BIN_FOLDER='/usr/bin'

# Logging override
log() {
    local level="$1"
    shift
    local message="$*"
    local timestamp
    timestamp=$(date +"%Y-%m-%d %H:%M:%S")
    echo -e "${timestamp} ${level} ${message}" >> "${LOG_FILE}"
    return 0
}

# --- Start of Centralized User Detection ---

# Get the currently logged-in user
get_logged_in_user() {
    who | awk "$AWK_PRINT_FIRST_COL" | head -n 1
    return 0
}

# Find the user logged into the primary graphical display (:0)
USER=$(get_logged_in_user)
if [[ -n "$USER" ]]; then
    USER_UID=$(id -u "$USER")
    if [[ -n "$USER_UID" ]]; then
        DBUS_PATH="/run/user/$USER_UID/bus"
    fi
fi
# --- End of Centralized User Detection ---

if [[ -f "$ICON_PATH" ]]; then
    ICON_ARG="-i $ICON_PATH"
else
    warn_message "Icon file not found at '$ICON_PATH'. Sending notification without icon."
fi

send_notification() {
    local message="$1"
    local title="Adorsys wazuh setup update"

    sudo -u "$USER" DISPLAY=:0 DBUS_SESSION_BUS_ADDRESS="unix:path=$DBUS_PATH" \
            notify-send --app-name=Wazuh -u critical "$title" "$message" $ICON_ARG
    info_message "Notification sent: $message"
    return 0
}

# === Notify User with Action Dialog ===
PREPARE_MSG="new version of adorsys wazuh setup is available. would you like to upgrade?"
ACTION=""

if notify-send --help 2>&1 | grep -q -- '--action'; then
    NOTIFY_COMMAND=(sudo -u "$USER" DISPLAY=:0 DBUS_SESSION_BUS_ADDRESS="unix:path=$DBUS_PATH" notify-send --app-name=Wazuh -u critical)
    NOTIFY_COMMAND+=( $ICON_ARG )

    NOTIFY_COMMAND+=( -A "Remind Me Later=Remind Me Later" -A "Upgrade Now=Upgrade Now" )
    NOTIFY_COMMAND+=( "Adorsys wazuh setup update" "$PREPARE_MSG" )
    # Execute notify-send and capture its output (the action ID)
    ACTION=$("${NOTIFY_COMMAND[@]}" 2>/dev/null)
else
    # Fallback to notify-send, cannot capture user response
    sudo -u "$USER" DISPLAY=:0 DBUS_SESSION_BUS_ADDRESS="unix:path=$DBUS_PATH" \
        notify-send --app-name=Wazuh -u critical $ICON_ARG \
        "Adorsys wazuh setup update" "$PREPARE_MSG"
    warn_message "notify-send does not support actions"
    ACTION="Remind Me Later"
fi

# --- Main Logic ---

info_message "Wazuh agent upgrade script started."

# Prompt the user for an action (Remind Me Later, Upgrade Now)
USER_ACTION="$ACTION"

run_upgrade() {
    info_message "Starting Wazuh agent upgrade..."
    info_message "Adding bin directory: $BIN_FOLDER to PATH environment"
    export PATH="$BIN_FOLDER:$PATH"
    info_message "Current PATH: $PATH"
    info_message "Starting setup. Using temporary directory: $TMP_DIR"

    # Check for required dependencies
    if ! command -v curl >/dev/null 2>&1; then
        send_notification "Update failed: curl is missing."
        error_exit "curl is required but not installed."
    fi
    if ! command -v bash >/dev/null 2>&1; then
        send_notification "Update failed: bash is missing."
        error_exit "bash is required but not installed."
    fi

    info_message "Downloading setup script..."
    if ! download_and_verify_file "${WAZUH_AGENT_REPO_URL}/scripts/linux/setup-agent.sh" "$TMP_DIR/setup-agent.sh" "scripts/linux/setup-agent.sh" "setup-agent.sh" "$WAZUH_AGENT_REPO_URL/checksums.sha256"; then
        send_notification "Update failed: For more details go to file $LOG_FILE"
        error_exit "Failed to download setup-agent.sh"
    fi

    maybe_sudo chmod +x "$TMP_DIR/setup-agent.sh"

    if ! maybe_sudo env WAZUH_MANAGER="$WAZUH_MANAGER" bash "$TMP_DIR/setup-agent.sh" >> "$LOG_FILE"; then
        send_notification "Update failed: For more details go to file $LOG_FILE"
        error_exit "Failed to setup wazuh agent"
    fi

    send_notification "Update completed successfully! Please save your work and restart your device to complete the update."
    return 0
}

case "$USER_ACTION" in
    "Remind Me Later")
        info_message "Update postponed. Exiting."
        exit 0
        ;;
    "Upgrade Now")
        info_message "User chose to update now."
        run_upgrade
        exit 0
        ;;
    *)
        info_message "Update postponed. Exiting."
        exit 0
        ;;
esac
