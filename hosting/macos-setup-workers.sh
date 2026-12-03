#!/bin/bash
# Runs from the app's Resources directory using macOS Bash and Docker.
set -euo pipefail

usage() {
    printf '%s\n' \
        'Usage: setup-workers [--claude] [--browser] [--full]' \
        'Builds and installs Control worker and build-tool images with the bundled Nix container.' \
        'Reuses a Docker volume for the Nix store. No host Nix or Git checkout is needed.'
}
profile=lite
provider=codex
browser=false
for arg in "$@"; do
    case "$arg" in
        --claude) provider=claude ;;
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
if ! command -v docker >/dev/null || ! docker info >/dev/null 2>&1; then
    printf '%s\n' 'Start Docker and make its docker command available in this terminal.' >&2
    exit 1
fi
here=$(cd -- "$(dirname -- "$0")" && pwd -P)
source "$here/macos-nix-builder.conf"
source "$here/setup-image-pins.sh"
control="$here/../MacOS/control"
system=linux/arm64
if [[ "$(docker image inspect --format '{{.Id}} {{.Os}}/{{.Architecture}}' "$builder_id" 2>/dev/null || :)" != "$builder_id $system" ]]; then
    docker load -i "$here/builder.tar.gz"
    test "$(docker image inspect --format '{{.Id}} {{.Os}}/{{.Architecture}}' "$builder_id")" = "$builder_id $system"
fi

images=(worker build)
if [[ "$provider" == claude ]]; then images+=(claude); fi
if "$browser"; then images+=(browser); fi
outputs=()
tags=()
for image in "${images[@]}"; do
    if [[ "$profile" == full && ( "$image" == worker || "$image" == claude ) ]]; then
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
container=$(docker create --platform "$system" --network "$network" \
    --cap-drop ALL --security-opt no-new-privileges --user 0:0 \
    --mount type=volume,src=control-nix-builder-arm64,dst=/nix \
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
printf 'Control images are ready. Check this node with:\n  "%s" doctor\n' "$control"
