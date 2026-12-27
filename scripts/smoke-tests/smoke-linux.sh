#!/usr/bin/env bash
# smoke-linux.sh — Linux .deb smoke test for HifiMule
# Runs from the directory containing the .deb installer artifact.
# Requires: dpkg, Xvfb, curl, dbus-run-session, dbus-update-activation-environment
#
# Steps:
#   1. Silent .deb install via dpkg
#   2. Launch application via Xvfb (headless display)
#   3. Poll daemon health endpoint (30s timeout)
#   4. Uninstall via dpkg -r
#
# With HIFIMULE_SMOKE_UPGRADE_FROM=<folder with an older .deb>, that version is
# installed and used first, and the package is then installed over it.
#
# Exit code 0 = PASS, non-zero = FAIL with diagnostic output.

set -euo pipefail

# A desktop session inherited from the CI runner does not belong to our Xvfb.
# Keep one private bus alive across all UI launches and daemon recovery.
if [[ "${HIFIMULE_SMOKE_DBUS_SESSION:-}" != 1 ]]; then
    exec dbus-run-session -- env HIFIMULE_SMOKE_DBUS_SESSION=1 bash "$0" "$@"
fi

PLATFORM="linux"
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
source "${SCRIPT_DIR}/smoke-common.sh"

XVFB_PID=""
APP_PID=""
SECOND_UI_PID=""
DAEMON_PID=""
OLD_PROGRAM=""

cleanup() {
    [[ -n "$APP_PID" ]] && kill "$APP_PID" 2>/dev/null || true
    [[ -n "$SECOND_UI_PID" ]] && kill "$SECOND_UI_PID" 2>/dev/null || true
    [[ -n "$DAEMON_PID" ]] && kill "$DAEMON_PID" 2>/dev/null || true
    [[ -n "$XVFB_PID" ]] && kill "$XVFB_PID" 2>/dev/null || true
}
trap cleanup EXIT

start_xvfb() {
    if Xvfb -help 2>&1 | grep -q -- "-displayfd"; then
        local display_file
        display_file=$(mktemp)
        Xvfb -displayfd 1 -screen 0 1024x768x24 >"$display_file" 2>/tmp/hifimule-xvfb.log &
        XVFB_PID=$!
        for _ in {1..50}; do
            if [[ -s "$display_file" ]]; then
                DISPLAY=":$(cat "$display_file")"
                export DISPLAY
                rm -f "$display_file"
                return 0
            fi
            sleep 0.1
        done
        rm -f "$display_file"
        return 1
    fi

    for display_number in 99 100; do
        if Xvfb ":${display_number}" -screen 0 1024x768x24 >/tmp/hifimule-xvfb.log 2>&1 & then
            XVFB_PID=$!
            sleep 1
            if kill -0 "$XVFB_PID" 2>/dev/null; then
                DISPLAY=":${display_number}"
                export DISPLAY
                return 0
            fi
        fi
    done
    return 1
}

fail() {
    local step="$1"
    local message="$2"
    echo ""
    echo "FAIL [platform=${PLATFORM}] [step=${step}]: ${message}"
    exit 1
}

ui_diagnostics() {
    local stage="$1" pid exit_code signal_name
    echo "DIAGNOSTIC [ui] stage=$stage smokeId=${UI_SMOKE_ID:-unset}"
    for pid in "$APP_PID" "$SECOND_UI_PID"; do
        [[ -n "$pid" ]] || continue
        if kill -0 "$pid" 2>/dev/null; then
            echo "UI_PROCESS_EVIDENCE stage=$stage pid=$pid state=running"
            # comm deliberately excludes arguments, which may contain private data.
            ps -p "$pid" -o pid=,ppid=,stat=,etime=,comm= || true
        else
            # Reap only a recorded child that has already exited: never block here.
            exit_code=0
            wait "$pid" 2>/dev/null || exit_code=$?
            echo "UI_PROCESS_EVIDENCE stage=$stage pid=$pid state=exited exitCode=$exit_code"
            if (( exit_code > 128 )); then
                signal_name=$(kill -l "$((exit_code - 128))" 2>/dev/null || true)
                echo "UI_PROCESS_EVIDENCE stage=$stage pid=$pid possibleSignal=$signal_name"
            fi
        fi
    done
}

close_installed_ui() {
    local stage="$1" pid
    local deadline=$((SECONDS + 10))
    for pid in "$APP_PID" "$SECOND_UI_PID"; do
        [[ -n "$pid" ]] && kill "$pid" 2>/dev/null || true
    done
    for pid in "$APP_PID" "$SECOND_UI_PID"; do
        [[ -n "$pid" ]] || continue
        while kill -0 "$pid" 2>/dev/null; do
            if (( SECONDS >= deadline )); then
                ui_diagnostics "$stage"
                # Terminate only our recorded UI children; keep the test failed.
                for pid in "$APP_PID" "$SECOND_UI_PID"; do
                    [[ -n "$pid" ]] && kill -KILL "$pid" 2>/dev/null || true
                done
                fail "$stage" "Installed UI did not terminate within 10s"
            fi
            sleep 0.25
        done
        wait "$pid" 2>/dev/null || true
    done
    APP_PID=""
    SECOND_UI_PID=""
}

require_ui_ready() {
    local stage="$1"
    local expected_pid="${2:-$APP_PID}"
    poll_ui_ready 30 "$expected_pid" || {
        ui_diagnostics "$stage"
        fail "ui-hydration" "Installed UI failed to confirm attachment at $stage"
    }
}

require_second_ui_exit() {
    local exit_code=0 state
    for _ in {1..40}; do
        state=$(ps -p "$SECOND_UI_PID" -o stat= 2>/dev/null || true)
        [[ -z "$state" || "$state" == Z* ]] && break
        sleep 0.25
    done
    state=$(ps -p "$SECOND_UI_PID" -o stat= 2>/dev/null || true)
    [[ -z "$state" || "$state" == Z* ]] || fail "concurrent-launch" "Second UI did not exit within 10s"
    wait "$SECOND_UI_PID" || exit_code=$?
    [[ "$exit_code" == 0 ]] || fail "concurrent-launch" "Second UI exited with code $exit_code"
    echo "UI_PROCESS_EVIDENCE stage=concurrent-launch pid=$SECOND_UI_PID state=exited exitCode=$exit_code"
    SECOND_UI_PID=""
}

# The version to upgrade, used as its owner would: started, set up, closed. Its
# daemon stays, as it does on a desktop where only the window was closed.
install_baseline() {
    local baseline
    baseline=$(ls "$HIFIMULE_SMOKE_UPGRADE_FROM"/*.deb 2>/dev/null | head -1 || true)
    [[ -n "$baseline" ]] || fail "upgrade" "No .deb to upgrade in $HIFIMULE_SMOKE_UPGRADE_FROM"
    echo "  Upgrading from: ${baseline##*/}"
    install_deb "$baseline" || fail "upgrade" "The older package did not install"
    OLD_PROGRAM=$(program_hash "$(command -v "$APP_BIN")")
    new_ui_smoke_id
    # Its web view cannot draw on Xvfb with compositing.
    WEBKIT_DISABLE_COMPOSITING_MODE=1 "$APP_BIN" --smoke-id "$UI_SMOKE_ID" &
    APP_PID=$!
    poll_health 30 || fail "upgrade" "The older daemon did not respond"
    DAEMON_PID=$(lifecycle_identity | cut -f1)
    require_ui_ready "upgrade-baseline"
    create_user_data || fail "upgrade" "Could not create user data with the older version"
    close_installed_ui "upgrade-close-ui"
}

require_single_package() {
    local installed expected
    expected="hifi-mule $(dpkg-deb -f "$1" Version)"
    installed=$(dpkg-query -W -f='${Package} ${Version}\n' '*hifi*mule*' 2>/dev/null || true)
    [[ "$installed" == "$expected" ]] || fail "upgrade" "Expected only '$expected' installed, found '$installed'"
    [[ -z "${OLD_PROGRAM:-}" || "$(program_hash "$(command -v "$APP_BIN")")" != "$OLD_PROGRAM" ]] ||
        fail "upgrade" "The installed interface is still the older one"
}

require_user_data() {
    user_data_kept || fail "upgrade" "User data of the older version was lost"
    echo "  User data of the older version was kept"
}

install_deb() {
    sudo dpkg -i "$1" || sudo apt-get install -f -y
}

APP_BIN="hifimule-ui"

# --- Display ---
start_xvfb || fail "launch" "Unable to start Xvfb on an available display"
echo "  DISPLAY: $DISPLAY"

# Use X11 software rendering for this Xvfb smoke run.
# Export once so every UI launch below inherits the same headless configuration.
export GDK_BACKEND=x11
export LIBGL_ALWAYS_SOFTWARE=1
echo "  GDK_BACKEND: $GDK_BACKEND"
echo "  LIBGL_ALWAYS_SOFTWARE: $LIBGL_ALWAYS_SOFTWARE"

# Bus-activated desktop services must see the same display as the interface.
dbus-update-activation-environment DISPLAY GDK_BACKEND LIBGL_ALWAYS_SOFTWARE ||
    fail "launch" "Unable to configure the private D-Bus activation environment"

# --- STEP 1: Install ---
echo ""
echo "==> STEP 1: Installing .deb package ..."
DEB=$(ls *.deb 2>/dev/null | head -1 || true)
if [[ -z "$DEB" ]]; then
    fail "install" "No .deb file found in working directory: $(pwd)"
fi
echo "  Package: $DEB"
echo "  SHA256: $(sha256sum "$DEB" | awk '{print $1}')"
DEB_DEPENDS=$(dpkg-deb -f "$DEB" Depends || true)
DEB_PACKAGE=$(dpkg-deb -f "$DEB" Package || true)
echo "  Depends: $DEB_DEPENDS"
if [[ "$DEB_DEPENDS" != *libmtp* ]]; then
    fail "install" "Package Depends does not include libmtp runtime dependency"
fi
if [[ -z "$DEB_PACKAGE" ]]; then
    fail "install" "Package metadata does not declare a package name"
fi
if [[ -n "${HIFIMULE_SMOKE_UPGRADE_FROM:-}" ]]; then
    install_baseline
fi
install_deb "$DEB" || fail "install" "dpkg -i and dependency fix both failed"
require_single_package "$DEB"
echo "  Install OK"

# --- STEP 2: Launch ---
echo ""
echo "==> STEP 2: Launching HifiMule via Xvfb ..."
if ! command -v "$APP_BIN" &>/dev/null; then
    # Fallback search in common install locations
    APP_BIN=$(find /usr/bin /usr/local/bin /opt -name "hifimule-ui" 2>/dev/null | head -1 || true)
    if [[ -z "$APP_BIN" ]]; then
        kill "$XVFB_PID" 2>/dev/null || true
        fail "launch" "Installed binary 'hifimule-ui' not found — check package manifest"
    fi
fi
echo "  Binary: $APP_BIN"
new_ui_smoke_id
"$APP_BIN" --smoke-id "$UI_SMOKE_ID" &
APP_PID=$!
sleep 1
if ! kill -0 "$APP_PID" 2>/dev/null; then
    ui_diagnostics "initial-launch"
    fail "launch" "Application exited immediately after launch"
fi

# --- STEP 3: Daemon health poll ---
echo ""
echo "==> STEP 3: Polling daemon health (30s timeout) ..."
# shellcheck source=smoke-common.sh
source "${SCRIPT_DIR}/smoke-common.sh"
if ! poll_health 30; then
    kill "$APP_PID" "$XVFB_PID" 2>/dev/null || true
    fail "daemon-health" "Daemon did not respond with status=ok after 30s"
fi
INITIAL_IDENTITY=$(lifecycle_identity)
DAEMON_PID=${INITIAL_IDENTITY%%$'\t'*}
require_ui_ready "initial-launch"
echo "  Daemon responded OK"
assert_unauthenticated_access_rejected || fail "local-access" "Unauthenticated health request was not rejected"

echo "==> STEP 3a: Concurrent launch and UI close/reopen ..."
new_ui_smoke_id
"$APP_BIN" --smoke-id "$UI_SMOKE_ID" &
SECOND_UI_PID=$!
poll_health 15 || fail "concurrent-launch" "Concurrent UI lost the daemon"
require_second_ui_exit
kill -0 "$APP_PID" 2>/dev/null || fail "concurrent-launch" "Original UI did not survive"
[[ "$(lifecycle_identity)" == "$INITIAL_IDENTITY" ]] || fail "concurrent-launch" "Daemon identity changed"
close_installed_ui "close-ui"
kill -0 "$DAEMON_PID" 2>/dev/null || fail "close-ui" "Closing the UI stopped the daemon"
new_ui_smoke_id
"$APP_BIN" --smoke-id "$UI_SMOKE_ID" &
APP_PID=$!
poll_health 15 || fail "reopen-ui" "Reopened UI did not attach"
require_ui_ready "reopen-ui"
[[ "$(lifecycle_identity)" == "$INITIAL_IDENTITY" ]] || fail "reopen-ui" "Reopen created a competing daemon"
echo "  Concurrent launch and close/reopen preserved PID and instance"

echo "==> STEP 3b: Crash recovery from stale discovery ..."
kill -9 "$DAEMON_PID" 2>/dev/null || fail "crash-recovery" "Unable to terminate the test-owned daemon"
for _ in {1..50}; do
    kill -0 "$DAEMON_PID" 2>/dev/null || break
    sleep 0.1
done
kill -0 "$DAEMON_PID" 2>/dev/null && fail "crash-recovery" "Test-owned daemon did not terminate"
close_installed_ui "crash-recovery-close-ui"
new_ui_smoke_id
"$APP_BIN" --smoke-id "$UI_SMOKE_ID" &
APP_PID=$!
poll_health 15 || fail "crash-recovery" "Replacement owner did not become ready"
require_ui_ready "crash-recovery"
RECOVERED_IDENTITY=$(lifecycle_identity)
[[ "$RECOVERED_IDENTITY" != "$INITIAL_IDENTITY" ]] || fail "crash-recovery" "Replacement reused the stale PID and instance identity"
DAEMON_PID=${RECOVERED_IDENTITY%%$'\t'*}
echo "  Crash recovery replaced the stale owner identity"
if [[ -n "${HIFIMULE_SMOKE_UPGRADE_FROM:-}" ]]; then
    require_user_data
fi

# --- STEP 4: Uninstall ---
echo ""
echo "==> STEP 4: Uninstalling ..."
close_installed_ui "uninstall-close-ui"
kill "$DAEMON_PID" 2>/dev/null || true
kill "$XVFB_PID" 2>/dev/null || true
APP_PID=""
DAEMON_PID=""
XVFB_PID=""
sudo dpkg -r "$DEB_PACKAGE" || fail "uninstall" "dpkg -r failed with exit code $?"
if dpkg-query -W -f='${db:Status-Status}' "$DEB_PACKAGE" 2>/dev/null | grep -qx installed; then
    fail "uninstall" "Package $DEB_PACKAGE remains installed after dpkg -r"
fi
echo "  Uninstall OK"

echo ""
record_unverified_real_device_shutdown
echo "PASS: Linux smoke test complete (real-device active Quit remains UNVERIFIED)"
