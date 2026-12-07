#!/bin/bash
# Runs from the app's Resources directory using macOS Bash and Docker.
set -euo pipefail

usage() {
    printf '%s\n' \
        'Usage: setup-workers [--claude] [--grok] [--antigravity] [--browser] [--full]' \
        'Builds the Codex, Claude Code, and build-tool images with the bundled Nix container.' \
        '--claude selects Claude Code as the initial provider for a new node.' \
        'Reuses a Docker volume for the Nix store. No host Nix or Git checkout is needed.'
}
profile=lite
provider=codex
browser=false
grok=false
antigravity=false
for arg in "$@"; do
    case "$arg" in
        --claude) provider=claude ;;
        --grok) grok=true ;;
        --antigravity) antigravity=true ;;
        --browser) browser=true ;;
        --full) profile=full ;;
        --help|-h) usage; exit 0 ;;
        *) usage >&2; exit 2 ;;
    esac
done
if [[ "$(uname -s)" != Darwin || "$(uname -m)" != arm64 ]]; then
    printf '%s\n' 'This bundle is for Apple Silicon Macs.' >&2
    exit 1
fi
here=$(cd -- "$(dirname -- "$0")" && pwd -P)
source "$here/node-env.sh"
source "$here/setup-image-pins.sh"
if ! command -v docker >/dev/null || ! docker info >/dev/null 2>&1; then
    printf '%s\n' 'Start Docker and make its docker command available in this terminal.' >&2
    exit 1
fi
control="$here/../MacOS/control"
system=linux/arm64
builder_tag=$(cat "$here/builder.tag")
expected=$(cat "$here/builder.sha256")
actual=$(shasum -a 256 "$here/builder.tar.xz")
if [[ ! "$builder_tag" =~ ^control-nix-builder:[0-9]+[.][0-9]+[.][0-9]+-arm64-[0-9a-f]{64}$ ||
      ! "$expected" =~ ^[0-9a-f]{64}$ || "${actual%% *}" != "$expected" ]]; then
    printf '%s\n' 'The bundled builder archive failed verification. Get a fresh copy of the Control DMG.' >&2
    exit 1
fi
# Resolve the immutable ID on this Docker engine after loading the verified
# archive. Docker image IDs can differ between classic and containerd stores.
docker load -i "$here/builder.tar.xz"
builder_id=$(read_image_id "$builder_tag")
test "$(docker image inspect --format '{{.Os}}/{{.Architecture}}' "$builder_id")" = "$system"
store_volume="control-nix-arm64-${builder_id#sha256:}"

images=(worker build claude)
if "$grok"; then images+=(grok); fi
if "$antigravity"; then images+=(antigravity); fi
if "$browser"; then images+=(browser); fi
outputs=()
tags=()
for image in "${images[@]}"; do
    if [[ "$profile" == full && "$image" != build && "$image" != browser ]]; then
        outputs+=("$image-full")
        tags+=("control-$image:nix-full")
    else
        outputs+=("$image")
        tags+=("control-$image:nix")
    fi
done

stage=$(mktemp -d "${TMPDIR:-/tmp}/control-worker-setup.XXXXXXXX")
container=
network=
cleanup() {
    if [[ -n "$container" ]]; then docker rm -f "$container" >/dev/null || :; fi
    if [[ -n "$network" ]]; then docker network rm "$network" >/dev/null || :; fi
    rm -rf -- "$stage"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
network=$(docker network create "${stage##*/}")
# Nix 2.36 needs DAC_OVERRIDE during store imports in this container.
container=$(docker create --platform "$system" --network "$network" \
    --cap-drop ALL --cap-add DAC_OVERRIDE --security-opt no-new-privileges --user 0:0 \
    --mount "type=volume,src=$store_volume,dst=/nix" \
    --env HOME=/tmp/control-home --env NIX_REMOTE=local \
    --entrypoint /bin/sh "$builder_id" -eu -c '
        mkdir -p "$HOME" /tmp/source
        tar -xzf /tmp/control-source.tar.gz -C /tmp/source
        for output; do
            nix --extra-experimental-features "nix-command flakes" \
                --option accept-flake-config false --option sandbox false --option build-users-group "" \
                build --no-write-lock-file --max-jobs 1 --cores 2 \
                --out-link "/tmp/$output" "path:/tmp/source#packages.aarch64-linux.$output-image"
            test -f "/tmp/$output"
        done
    ' control-builder "${outputs[@]}")
docker cp "$here/control-source.tar.gz" "$container:/tmp/control-source.tar.gz"
docker start -a "$container"
test "$(docker inspect --format '{{.State.ExitCode}}' "$container")" = 0

"$control" config init --provider "$provider"
config_dir=$("$control" config path)
ids=()
for i in "${!images[@]}"; do
    check_image_pin "$config_dir/${images[i]}-image-id"
    docker cp -L "$container:/tmp/${outputs[i]}" "$stage/image.tar"
    docker load -i "$stage/image.tar"
    rm -f -- "$stage/image.tar"
    image_id=$(read_image_id "${tags[i]}")
    ids+=("$image_id")
done
for i in "${!images[@]}"; do
    write_image_pin "$config_dir/${images[i]}-image-id" "${ids[i]}"
done
while IFS= read -r old_volume; do
    if [[ "$old_volume" =~ ^control-nix-arm64-[0-9a-f]{64}$ && "$old_volume" != "$store_volume" ]]; then
        docker volume rm "$old_volume" >/dev/null 2>&1 || :
    fi
done < <(docker volume ls -q --filter name=^control-nix-arm64- 2>/dev/null || :)
printf 'Control images are ready. Check this node with:\n  "%s" doctor\n' "$control"
