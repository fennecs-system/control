# Shared by the Nix and packaged Docker setup commands.
read_image_id() {
    local id
    id=$(docker image inspect --format '{{.Id}}' "$1") || return
    if [[ ! "$id" =~ ^sha256:[0-9a-f]{64}$ ]]; then
        printf '%s\n' 'Docker did not return an immutable image ID. Existing pins were preserved.' >&2
        return 1
    fi
    printf '%s\n' "$id"
}

check_image_pin() {
    if [[ -L "$1" || ( -e "$1" && ! -f "$1" ) ]]; then
        printf 'Refusing an unsafe image pin at %s\n' "$1" >&2
        return 1
    fi
}

write_image_pin() (
    umask 077
    check_image_pin "$1" || exit 1
    temporary=$(mktemp "$1.XXXXXXXX") || exit 1
    trap 'rm -f -- "$temporary"' EXIT
    printf '%s\n' "$2" > "$temporary" || exit 1
    mv -f -- "$temporary" "$1"
)
