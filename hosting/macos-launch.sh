#!/bin/bash
# Finder entry point for the Apple Silicon preview.
set -euo pipefail
umask 077
export PATH="${PATH:-/usr/bin:/bin:/usr/sbin:/sbin}:/opt/homebrew/bin:/usr/local/bin:$HOME/.docker/bin:$HOME/.orbstack/bin:/Applications/Docker.app/Contents/Resources/bin"
preview="$HOME/Library/Application Support/Control Preview"
export CONTROL_CONFIG_DIR="${CONTROL_CONFIG_DIR:-$preview/config}"
export CONTROL_STATE_DIR="${CONTROL_STATE_DIR:-$preview/state}"
export CONTROL_ADDR="${CONTROL_ADDR:-127.0.0.1:18080}"
here=$(cd -- "$(dirname -- "$0")" && pwd -P)
resources="$here/../Resources"
control="$here/control"
mkdir -p "$CONTROL_STATE_DIR"
log="$CONTROL_STATE_DIR/launcher.log"
status="$CONTROL_STATE_DIR/desktop-setup-status"

alert() {
    /usr/bin/osascript - "$1" <<'APPLESCRIPT'
on run argv
    display alert "Control" message (item 1 of argv)
end run
APPLESCRIPT
}

running() {
    /usr/bin/curl -fsS --max-time 2 "http://$CONTROL_ADDR/health/build" >/dev/null
}

images_ready() {
    local image pin
    command -v docker >/dev/null && docker info >/dev/null 2>&1 || return 1
    for image in worker build; do
        pin=$(cat "$CONTROL_CONFIG_DIR/$image-image-id" 2>/dev/null) || return 1
        [[ "$pin" =~ ^sha256:[0-9a-f]{64}$ ]] || return 1
        docker image inspect "$pin" >/dev/null 2>&1 || return 1
    done
}

prepare() {
    if ! docker info >/dev/null 2>&1 && [[ -d /Applications/Docker.app ]]; then
        printf '%s\n' 'Starting Docker Desktop…'
        /usr/bin/open -g -a Docker
        for attempt in {1..45}; do
            if docker info >/dev/null 2>&1; then break; fi
            sleep 2
        done
    fi
    if ! images_ready; then
        write_status building
        "$resources/setup-workers"
    fi
}

lock="$CONTROL_STATE_DIR/.launcher-lock"
if ! mkdir "$lock" 2>/dev/null; then
    if running 2>/dev/null; then
        "$control" open --desktop-setup
    else
        alert 'Control is already starting.'
    fi
    exit 0
fi
installing=false
write_status() {
    printf '%s\n' "$1" > "$lock/status"
    mv -f -- "$lock/status" "$status"
}
cleanup() {
    if "$installing"; then write_status failed; fi
    if [[ -e "$lock/status" ]]; then rm -f -- "$lock/status"; fi
    rmdir "$lock"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

start_server() {
    if running 2>/dev/null; then return; fi
    /usr/bin/nohup "$control" serve </dev/null >>"$log" 2>&1 &
    local server=$!
    for attempt in {1..40}; do
        if running 2>/dev/null; then return; fi
        kill -0 "$server" 2>/dev/null || break
        sleep 1
    done
    alert "Control could not start. Open $log for the error."
    return 1
}

if ! images_ready; then
    if ! command -v docker >/dev/null; then
        alert 'Install and start Docker Desktop or another Docker-compatible engine, then reopen Control.'
        exit 1
    fi
    if ! /usr/bin/osascript -e 'display dialog "Control needs to build its worker images in Docker. The first build needs an internet connection and can take a while." with title "Set Up Control" buttons {"Cancel", "Set Up"} default button "Set Up" cancel button "Cancel"' >/dev/null; then
        exit 0
    fi
    installing=true
    write_status starting-docker
    start_server
    "$control" open --desktop-setup
    if ! prepare >>"$log" 2>&1; then
        exit 1
    fi
    write_status ready
    installing=false
else
    write_status ready
    start_server
    "$control" open
fi
