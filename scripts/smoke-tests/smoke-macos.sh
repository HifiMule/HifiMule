#!/usr/bin/env bash
# smoke-macos.sh — macOS DMG smoke test for HifiMule
# Runs from the directory containing the .dmg installer artifact.
# Requires: hdiutil, xattr, open, curl
#
# Steps:
#   1. Mount DMG and copy .app to /Applications
#      without its quarantine attribute (required for unsigned builds on CI)
#   2. Launch application
#   3. Poll daemon health endpoint (30s timeout)
#   4. Kill app and remove .app from /Applications
#
# With HIFIMULE_SMOKE_UPGRADE_FROM=<folder with an older .dmg>, that version is
# installed and used first, and the application is then replaced.
#
# Exit code 0 = PASS, non-zero = FAIL with diagnostic output.

set -euo pipefail

PLATFORM="macos"
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
source "${SCRIPT_DIR}/smoke-common.sh"
MOUNT_POINT="/Volumes/HifiMule"
APP_NAME=""
APP_PATH=""
DAEMON_PID=""
INSTALL_ROOT="${HIFIMULE_SMOKE_INSTALL_ROOT:-/Applications}"

fail() {
    local step="$1"
    local message="$2"
    echo ""
    echo "FAIL [platform=${PLATFORM}] [step=${step}]: ${message}"
    exit 1
}

# Match the executable literally: pgrep -f would treat the app path as a regex
# and could match unrelated command lines. comm excludes potentially secret args.
installed_ui_pids() {
    local pid executable
    ps -axww -o pid=,comm= | while read -r pid executable; do
        if [[ "$executable" == "$APP_PATH/Contents/MacOS/hifimule-ui" ]]; then
            printf '%s\n' "$pid"
        fi
    done
}

ui_diagnostics() {
    local stage="$1" pid
    echo "DIAGNOSTIC [ui] stage=$stage smokeId=${UI_SMOKE_ID:-unset}"
    for pid in $(installed_ui_pids); do
        ps -p "$pid" -o pid=,ppid=,stat=,etime=,comm= || true
    done
}

close_installed_ui() {
    local stage="$1" pid remaining
    local deadline=$((SECONDS + 10))
    for pid in $(installed_ui_pids); do
        kill "$pid" 2>/dev/null || true
    done
    while true; do
        remaining=$(installed_ui_pids)
        [[ -z "$remaining" ]] && return 0
        if (( SECONDS >= deadline )); then
            ui_diagnostics "$stage"
            fail "$stage" "Installed UI did not terminate within 10s"
        fi
        sleep 0.25
    done
}

launch_installed_ui() {
    local stage="$1"
    new_ui_smoke_id
    open -n "$APP_PATH" --args --smoke-id "$UI_SMOKE_ID" || {
        ui_diagnostics "$stage"
        fail "$stage" "Could not launch a fresh installed UI"
    }
}

require_ui_ready() {
    local stage="$1"
    poll_ui_ready 30 || {
        ui_diagnostics "$stage"
        fail "ui-hydration" "Installed UI failed to confirm attachment at $stage"
    }
}

require_second_ui_exit() {
    local launcher_pid state exit_code=0
    new_ui_smoke_id
    # -n forces a second app process; -W waits for that launched app to exit.
    # Waiting for open itself avoids a pre-launch PID snapshot passing early.
    open -W -n "$APP_PATH" --args --smoke-id "$UI_SMOKE_ID" &
    launcher_pid=$!
    for _ in {1..60}; do
        state=$(ps -p "$launcher_pid" -o stat= 2>/dev/null || true)
        [[ -z "$state" || "$state" == Z* ]] && break
        sleep 0.25
    done
    state=$(ps -p "$launcher_pid" -o stat= 2>/dev/null || true)
    if [[ -n "$state" && "$state" != Z* ]]; then
        kill "$launcher_pid" 2>/dev/null || true
        fail "concurrent-launch" "Second app launch did not finish within 15s"
    fi
    wait "$launcher_pid" || exit_code=$?
    [[ "$exit_code" == 0 ]] || fail "concurrent-launch" "Second app launch exited with code $exit_code"
}

# Copies the application of an image to INSTALL_ROOT, in place of an older one.
install_app() {
    local image="$1" app_in_dmg
    # Detach existing mount if stale
    hdiutil detach "$MOUNT_POINT" -quiet 2>/dev/null || true

    hdiutil attach "$image" -mountpoint "$MOUNT_POINT" -nobrowse -quiet ||
        fail "install" "hdiutil attach failed"

    app_in_dmg=$(find "$MOUNT_POINT" -maxdepth 1 -name "*.app" -print -quit)
    if [[ -z "$app_in_dmg" ]]; then
        fail "install" "No .app found at DMG mount point: $MOUNT_POINT"
    fi
    APP_NAME="$(basename "$app_in_dmg" .app)"
    mkdir -p "$INSTALL_ROOT"
    INSTALL_ROOT=$(cd "$INSTALL_ROOT" && pwd -P)
    APP_PATH="${INSTALL_ROOT}/${APP_NAME}.app"

    rm -rf "$APP_PATH"
    cp -R "$app_in_dmg" "$INSTALL_ROOT/" ||
        fail "install" "Failed to copy .app to $INSTALL_ROOT"
    hdiutil detach "$MOUNT_POINT" -quiet || true
    # Quarantine is removed because CI builds are not notarized.
    xattr -d com.apple.quarantine "$APP_PATH" 2>/dev/null || true
}

# The version to upgrade, used as its owner would: started, set up, closed. Its
# daemon stays, as it does when only the window was closed.
install_baseline() {
    local baseline
    baseline=$(ls "$HIFIMULE_SMOKE_UPGRADE_FROM"/*.dmg 2>/dev/null | head -1 || true)
    [[ -n "$baseline" ]] || fail "upgrade" "No .dmg to upgrade in $HIFIMULE_SMOKE_UPGRADE_FROM"
    echo "  Upgrading from: ${baseline##*/}"
    install_app "$baseline"
    OLD_PROGRAM=$(program_hash "$APP_PATH/Contents/MacOS/hifimule-ui")
    launch_installed_ui "upgrade-baseline"
    poll_health 30 || fail "upgrade" "The older daemon did not respond"
    DAEMON_PID=$(lifecycle_identity | cut -f1)
    require_ui_ready "upgrade-baseline"
    create_user_data || fail "upgrade" "Could not create user data with the older version"
    close_installed_ui "upgrade-close-ui"
}

cleanup() {
    echo "  Cleaning up ..."
    local pid
    if [[ -n "$APP_PATH" ]]; then
        for pid in $(installed_ui_pids); do
            kill "$pid" 2>/dev/null || true
        done
    fi
    [[ -n "$DAEMON_PID" ]] && kill "$DAEMON_PID" 2>/dev/null || true
    hdiutil detach "$MOUNT_POINT" -quiet 2>/dev/null || true
    [[ -n "$APP_PATH" ]] && rm -rf "$APP_PATH" 2>/dev/null || true
}
trap cleanup EXIT

# --- STEP 1: Mount DMG and install ---
echo ""
echo "==> STEP 1: Mounting DMG and installing .app ..."
DMG=$(ls *.dmg 2>/dev/null | head -1 || true)
if [[ -z "$DMG" ]]; then
    fail "install" "No .dmg file found in working directory: $(pwd)"
fi
echo "  Installer: $DMG"
echo "  SHA256: $(shasum -a 256 "$DMG" | awk '{print $1}')"

if [[ -n "${HIFIMULE_SMOKE_UPGRADE_FROM:-}" ]]; then
    install_baseline
fi
install_app "$DMG"
[[ -z "${OLD_PROGRAM:-}" || "$(program_hash "$APP_PATH/Contents/MacOS/hifimule-ui")" != "$OLD_PROGRAM" ]] ||
    fail "upgrade" "The installed interface is still the older one"

LOCAL_NETWORK_USAGE=$(plutil -extract NSLocalNetworkUsageDescription raw -o - "$APP_PATH/Contents/Info.plist" 2>/dev/null || true)
[[ -n "$LOCAL_NETWORK_USAGE" ]] ||
    fail "install" "App bundle is missing its local-network usage description"
python3 "$(dirname "$0")/check-macos-daemon-plist.py" "$APP_PATH/Contents/MacOS/hifimule-daemon" ||
    fail "install" "Daemon is missing its embedded local-network usage description"

echo "  Install OK"

# --- STEP 2: Launch ---
echo ""
echo "==> STEP 2: Launching ${APP_NAME} ..."
launch_installed_ui "launch"
# Give the interface time to start the daemon
sleep 3
if [[ -z "$(installed_ui_pids)" ]]; then
    ui_diagnostics "launch"
    fail "launch" "Application process not found after launch — may have crashed immediately"
fi
echo "  Launch triggered"

# --- STEP 3: Daemon health poll ---
echo ""
echo "==> STEP 3: Polling daemon health (30s timeout) ..."
# shellcheck source=smoke-common.sh
source "${SCRIPT_DIR}/smoke-common.sh"
if ! poll_health 30; then
    cleanup
    fail "daemon-health" "Daemon did not respond with status=ok after 30s"
fi
require_ui_ready "initial-launch"
echo "  Daemon responded OK"

INITIAL_IDENTITY=$(lifecycle_identity)
DAEMON_PID=${INITIAL_IDENTITY%%$'\t'*}
assert_unauthenticated_access_rejected || fail "local-access" "Unauthenticated health request was not rejected"

echo "==> STEP 3a: Concurrent launch and UI close/reopen ..."
INITIAL_UI_PID=$(installed_ui_pids)
[[ "$INITIAL_UI_PID" =~ ^[0-9]+$ ]] || fail "concurrent-launch" "Expected exactly one original UI process"
require_second_ui_exit
poll_health 15 || fail "concurrent-launch" "Concurrent launch lost the daemon"
[[ "$(installed_ui_pids)" == "$INITIAL_UI_PID" ]] || fail "concurrent-launch" "Second UI stayed alive or replaced the original"
echo "UI_PROCESS_EVIDENCE stage=concurrent-launch survivingPid=$INITIAL_UI_PID"
[[ "$(lifecycle_identity)" == "$INITIAL_IDENTITY" ]] || fail "concurrent-launch" "Daemon identity changed"
close_installed_ui "close-ui"
kill -0 "$DAEMON_PID" 2>/dev/null || fail "close-ui" "Closing the UI stopped the daemon"
launch_installed_ui "reopen-ui"
poll_health 15 || fail "reopen-ui" "Reopened UI did not attach"
require_ui_ready "reopen-ui"
[[ "$(lifecycle_identity)" == "$INITIAL_IDENTITY" ]] || fail "reopen-ui" "Reopen created a competing daemon"
echo "  Concurrent launch and close/reopen preserved PID and instance"

echo "==> STEP 3b: Daemon crash recovery ..."
kill -9 "$DAEMON_PID" || fail "crash-recovery" "Could not terminate the original daemon"
for _ in $(seq 1 20); do
    ! kill -0 "$DAEMON_PID" 2>/dev/null && break
    sleep 0.25
done
kill -0 "$DAEMON_PID" 2>/dev/null && fail "crash-recovery" "Original daemon did not terminate"
close_installed_ui "crash-recovery-close-ui"
launch_installed_ui "crash-recovery"
poll_health 30 || fail "crash-recovery" "UI did not recover a fresh authenticated daemon"
require_ui_ready "crash-recovery"
RECOVERED_IDENTITY=$(lifecycle_identity)
[[ "$RECOVERED_IDENTITY" != "$INITIAL_IDENTITY" ]] || fail "crash-recovery" "Recovered daemon retained stale identity"
DAEMON_PID=${RECOVERED_IDENTITY%%$'\t'*}
echo "  Crash recovery published a new PID and instance"
if [[ -n "${HIFIMULE_SMOKE_UPGRADE_FROM:-}" ]]; then
    user_data_kept || fail "upgrade" "User data of the older version was lost"
    echo "  User data of the older version was kept"
fi

# --- STEP 4: Remove app ---
echo ""
echo "==> STEP 4: Removing installed app ..."
close_installed_ui "uninstall-close-ui"
rm -rf "$APP_PATH" || fail "uninstall" "Failed to remove $APP_PATH"
echo "  Removal OK"

echo ""
record_unverified_real_device_shutdown
echo "PASS: macOS smoke test complete (real-device active Quit remains UNVERIFIED)"
