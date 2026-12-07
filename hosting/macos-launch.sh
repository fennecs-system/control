#!/bin/bash
# Finder entry point for the Apple Silicon preview.
set -euo pipefail
umask 077
here=$(cd -- "$(dirname -- "$0")" && pwd -P)
resources="$here/../Resources"
source "$resources/node-env.sh"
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

setup_dialog() {
    /usr/bin/osascript - "$resources/Control.icns" "$1" <<'APPLESCRIPT'
on run argv
    set controlIcon to (POSIX file (item 1 of argv)) as alias
    if item 2 of argv is "engine" then
        return button returned of (display dialog "Install and start a Docker-compatible engine, then reopen Control." with title "Control needs Docker" buttons {"Cancel", "Get Docker Desktop", "Get OrbStack"} default button "Get OrbStack" cancel button "Cancel" with icon controlIcon)
    end if
    return button returned of (display dialog "Control will prepare its worker images in Docker. Set Up + CLI also installs the control command in ~/.local/bin and adds it to your login-shell PATH." with title "Set up Control" buttons {"Cancel", "Set Up", "Set Up + CLI"} default button "Set Up" cancel button "Cancel" with icon controlIcon)
end run
APPLESCRIPT
}

installed_engine() {
    local context directory name
    context=$(docker context show 2>/dev/null || :)
    local apps=(OrbStack Docker)
    if [[ "$context" == desktop-linux ]]; then apps=(Docker OrbStack); fi
    for name in "${apps[@]}"; do
        for directory in /Applications "$HOME/Applications"; do
            if [[ -d "$directory/$name.app" ]]; then printf '%s\n' "$directory/$name.app"; return; fi
        done
    done
    return 1
}

offer_engines() {
    local choice
    choice=$(setup_dialog engine) || return 0
    case "$choice" in
        "Get OrbStack") /usr/bin/open 'https://orbstack.dev/download' ;;
        "Get Docker Desktop") /usr/bin/open 'https://www.docker.com/products/docker-desktop/' ;;
    esac
}

running() {
    /usr/bin/curl -fsS --max-time 2 "http://$CONTROL_ADDR/health/build" >/dev/null
}

images_ready() {
    local image pin
    command -v docker >/dev/null && docker info >/dev/null 2>&1 || return 1
    for image in worker build claude; do
        pin=$(cat "$CONTROL_CONFIG_DIR/$image-image-id" 2>/dev/null) || return 1
        [[ "$pin" =~ ^sha256:[0-9a-f]{64}$ ]] || return 1
        docker image inspect "$pin" >/dev/null 2>&1 || return 1
    done
}

prepare() {
    local engine
    if ! docker info >/dev/null 2>&1 && engine=$(installed_engine); then
        printf 'Starting %s…\n' "${engine##*/}"
        /usr/bin/open -g -a "$engine"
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
lock_owned() {
    [[ -f "$lock/pid" && "$(cat "$lock/pid" 2>/dev/null || :)" == "$$" ]]
}
acquire_lock() {
    if mkdir "$lock" 2>/dev/null; then
        printf '%s\n' "$$" > "$lock/pid"
        return 0
    fi
    local owner=''
    if [[ ! -f "$lock/pid" ]]; then
        # Brief grace window in case a concurrent launcher just created $lock.
        sleep 0.2
    fi
    if [[ -f "$lock/pid" ]]; then
        owner=$(cat "$lock/pid" 2>/dev/null || :)
    fi
    local alive=false
    if [[ "$owner" =~ ^[0-9]+$ ]] && kill -0 "$owner" 2>/dev/null; then
        local cmd
        cmd=$(ps -p "$owner" -o command= 2>/dev/null || :)
        if [[ "$cmd" == *launch-control* || "$cmd" == *macos-launch* ]]; then
            alive=true
        fi
    fi
    if ! "$alive"; then
        local stale="$lock.stale.$$"
        if mv "$lock" "$stale" 2>/dev/null; then
            rm -rf -- "$stale"
        fi
        if mkdir "$lock" 2>/dev/null; then
            printf '%s\n' "$$" > "$lock/pid"
            return 0
        fi
    fi
    return 1
}
if ! acquire_lock; then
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
    if lock_owned; then
        if [[ -e "$lock/status" ]]; then rm -f -- "$lock/status"; fi
        if [[ -e "$lock/pid" ]]; then rm -f -- "$lock/pid"; fi
        rmdir "$lock" 2>/dev/null || :
    fi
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
        if engine=$(installed_engine); then
            alert "Open ${engine##*/} and finish its setup so the Docker command is available. Then reopen Control."
        else
            offer_engines
        fi
        exit 0
    fi
    if ! docker info >/dev/null 2>&1 && ! installed_engine >/dev/null; then
        offer_engines
        exit 0
    fi
    if ! setup_choice=$(setup_dialog install); then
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
    if [[ "$setup_choice" == "Set Up + CLI" ]] && ! "$resources/install-cli" --with-path >>"$log" 2>&1; then
        alert "Control is ready. CLI installation could not finish. See $log for details."
    fi
else
    write_status ready
    start_server
    "$control" open
fi
