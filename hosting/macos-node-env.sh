# Shared defaults for the Finder app and its installed CLI.
export PATH="${PATH:-/usr/bin:/bin:/usr/sbin:/sbin}:/opt/homebrew/bin:/usr/local/bin:$HOME/.docker/bin:$HOME/.orbstack/bin:/Applications/Docker.app/Contents/Resources/bin"
export PATH="$PATH:$HOME/Applications/Docker.app/Contents/Resources/bin"
preview="$HOME/Library/Application Support/Control Preview"
export CONTROL_CONFIG_DIR="${CONTROL_CONFIG_DIR:-$preview/config}"
export CONTROL_STATE_DIR="${CONTROL_STATE_DIR:-$preview/state}"
export CONTROL_ADDR="${CONTROL_ADDR:-127.0.0.1:18080}"
