#!/bin/bash
# Finder action on the DMG. The app must already be in Applications.
set -euo pipefail
umask 077

with_path=false
case "${1:-}" in
    '') ;;
    --with-path) with_path=true ;;
    *) printf '%s\n' 'Usage: Install Control CLI.command [--with-path]' >&2; exit 2 ;;
esac

app=/Applications/Control.app/Contents
bin="$HOME/.local/bin"
destination="$bin/control"

if [[ ! -x "$app/MacOS/control" || ! -f "$app/Resources/node-env.sh" ]]; then
    printf '%s\n' 'Drag Control.app into Applications before installing the CLI.' >&2
    exit 1
fi
if existing=$(command -v control) && [[ "$existing" != "$destination" ]]; then
    printf 'A control command is already available at %s.\n' "$existing" >&2
    exit 1
fi
mkdir -p -- "$bin"
staged=$(mktemp "$bin/.control.XXXXXXXX")
trap 'rm -f -- "$staged"' EXIT
cat > "$staged" <<'CONTROL'
#!/bin/bash
set -euo pipefail
app=/Applications/Control.app/Contents
source "$app/Resources/node-env.sh"
exec "$app/MacOS/control" "$@"
CONTROL
chmod 755 "$staged"
if [[ -e "$destination" || -L "$destination" ]]; then
    if [[ -L "$destination" || ! -f "$destination" ]] || ! cmp -s "$staged" "$destination"; then
        printf 'A different file already exists at %s.\n' "$destination" >&2
        exit 1
    fi
else
    ln -- "$staged" "$destination"
fi

case ":$PATH:" in
    *":$bin:"*) printf '%s\n' 'Control CLI is ready. Try control --version.'; exit 0 ;;
esac

profile=
shell=${SHELL:-/bin/zsh}
case "${shell##*/}" in
    zsh) profile="${ZDOTDIR:-$HOME}/.zprofile" ;;
    bash)
        profile="$HOME/.bash_profile"
        for file in .bash_profile .bash_login .profile; do
            if [[ -e "$HOME/$file" || -L "$HOME/$file" ]]; then
                profile="$HOME/$file"
                break
            fi
        done
        ;;
esac
if [[ "$profile" == /* && ! -L "$profile" && ( ! -e "$profile" || -f "$profile" ) ]]; then
    setting='export PATH="$HOME/.local/bin:$PATH" # Control CLI'
    if grep -qxF -- "$setting" "$profile" 2>/dev/null; then
        printf '%s\n' 'Open a new Terminal window and try control --version.'
        exit 0
    else
        if "$with_path"; then
            answer=yes
        else
            printf 'Add %s to PATH in %s for new terminals? [Y/n] ' "$bin" "$profile"
            read -r answer || answer=no
        fi
        case "$answer" in
            ''|[Yy]|[Yy][Ee][Ss])
                printf '\n%s\n' "$setting" >> "$profile"
                printf '%s\n' 'Open a new Terminal window and try control --version.'
                exit 0
                ;;
        esac
    fi
fi
printf 'Installed %s. Add %s to your shell PATH to use the control command.\n' "$destination" "$bin"
