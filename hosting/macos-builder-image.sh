#!/bin/bash
# Build the Git-free ARM64 seed from the pinned official Nix runtime.
set -euo pipefail
here=$(cd -- "$(dirname -- "$0")" && pwd -P)
source "$here/macos-nix-builder.conf"
if [[ $# != 1 || -e "$1" || -L "$1" ]]; then
    printf '%s\n' 'Usage: bash hosting/macos-builder-image.sh NEW_BUILDER_ARCHIVE_DIRECTORY' >&2
    exit 2
fi
archive=$1
if ! command -v xz >/dev/null; then
    printf '%s\n' 'The xz command is required to build the builder archive.' >&2
    exit 1
fi
if command -v sha256sum >/dev/null; then
    hash=(sha256sum)
else
    hash=(shasum -a 256)
fi
seed=$(
    {
        printf '%s\n' "$builder_ref"
        "${hash[@]}" "$here/macos-builder.nix" "$here/../flake.lock" | cut -d ' ' -f 1
    } | "${hash[@]}"
)
image_tag="$builder_version-arm64-${seed%% *}"
builder_tag="control-nix-builder:$image_tag"
scratch=$(mktemp -d)
container=
cleanup() {
    if [[ -n "$container" ]]; then docker rm -f "$container" >/dev/null || :; fi
    rm -rf -- "$scratch"
}
trap cleanup EXIT

git -C "$here/.." archive HEAD | gzip -n > "$scratch/source.tar.gz"
docker pull --platform linux/arm64 "$builder_ref"
test "$(docker image inspect --format '{{.Os}}/{{.Architecture}}' "$builder_ref")" = linux/arm64
container=$(docker create --platform linux/arm64 --cap-drop ALL --cap-add CHOWN --cap-add DAC_OVERRIDE \
    --security-opt no-new-privileges --user 0:0 --env HOME=/tmp/control-home --env NIX_REMOTE=local \
    --entrypoint /bin/sh "$builder_ref" -eu -c '
        mkdir -p "$HOME" /tmp/source
        tar --no-same-owner -xzf /tmp/control-source.tar.gz -C /tmp/source
        test "$(nix --version)" = "nix (Nix) $1"
        nix_runtime=$(dirname "$(dirname "$(readlink -f "$(command -v nix)")")")
        nix --extra-experimental-features "nix-command flakes" \
            --option accept-flake-config false --option sandbox false --option build-users-group "" \
            build --impure --max-jobs 1 --cores 2 --out-link /tmp/builder \
            --file /tmp/source/hosting/macos-builder.nix --argstr nixRuntime "$nix_runtime" --argstr imageTag "$2"
    ' control-builder "$builder_version" "$image_tag")
docker cp "$scratch/source.tar.gz" "$container:/tmp/control-source.tar.gz"
docker start -a "$container"
test "$(docker inspect --format '{{.State.ExitCode}}' "$container")" = 0
docker cp -L "$container:/tmp/builder" "$scratch/image.tar"
docker image load -i "$scratch/image.tar"
docker run --rm --network none --platform linux/arm64 --cap-drop ALL --entrypoint /bin/sh "$builder_tag" -eu -c '
    test "$(nix --version)" = "nix (Nix) $1"
    if command -v git >/dev/null; then exit 1; fi
' control-builder "$builder_version"
docker image save "$builder_tag" | xz -6 -T2 > "$scratch/builder.tar.xz"
xz -t "$scratch/builder.tar.xz"
checksum=$("${hash[@]}" "$scratch/builder.tar.xz")
printf '%s\n' "${checksum%% *}" > "$scratch/builder.sha256"
printf '%s\n' "$builder_tag" > "$scratch/builder.tag"
mkdir -- "$archive"
mv -- "$scratch/builder.tar.xz" "$scratch/builder.sha256" "$scratch/builder.tag" "$archive/"
