#!/bin/bash
# Export the same Linux arm64 Nix image for local builds and GitHub Actions.
set -euo pipefail
here=$(cd -- "$(dirname -- "$0")" && pwd -P)
source "$here/macos-nix-builder.conf"
if [[ $# != 1 || -e "$1" || -L "$1" ]]; then
    printf '%s\n' 'Usage: bash hosting/macos-builder-image.sh NEW_BUILDER_ARCHIVE.tar.gz' >&2
    exit 2
fi
archive=$1
partial=$(mktemp "$archive.XXXXXXXX")
trap 'rm -f -- "$partial"' EXIT
docker pull --platform linux/arm64 "$builder_ref"
test "$(docker image inspect --format '{{.Id}} {{.Os}}/{{.Architecture}}' "$builder_ref")" = "$builder_id linux/arm64"
docker image tag "$builder_id" "$builder_tag"
docker image save "$builder_tag" | gzip -n > "$partial"
chmod 644 "$partial"
ln "$partial" "$archive"
