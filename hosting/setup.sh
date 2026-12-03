# Executed by the pinned tools in `nix run .#setup`, from the checkout root.
images=(worker)
provider=codex
profile=lite
while [ "$#" -ne 0 ]; do
  case "$1" in
    --claude) images+=(claude); provider=claude ;;
    --grok) images+=(grok) ;;
    --antigravity) images+=(antigravity) ;;
    --browser) images+=(browser) ;;
    --build-environment) images+=(build) ;;
    --solver) images+=(solver) ;;
    --full) profile=full ;;
    --help|-h)
      printf '%s\n' 'Usage: nix run .#setup [-- --claude] [--grok] [--antigravity] [--full] [--browser] [--build-environment] [--solver]' \
        'Build the Nix package and Codex worker, load images and save immutable pins; optionally add Claude Code, Grok Build, the Antigravity CLI, browser capture, offline Rust/WASM build environments and optimisation/constraint solvers (HiGHS, Z3, OR-Tools CP-SAT).' \
        '--full adds private single-user Nix, Node/npm, JDK, Python and curl to worker images; lite remains the default.' \
        'Requires a running Docker-compatible engine; macOS also needs a Linux Nix builder.' \
        'Preserves private configuration and state. Does not sign in or start services.'
      exit 0 ;;
    *) printf '%s\n' "Unknown setup option: $1; use --help." >&2; exit 2 ;;
  esac
  shift
done
if [ ! -f Cargo.toml ] || [ ! -f web/Trunk.toml ] || [ ! -f flake.lock ]; then
  printf '%s\n' 'Run nix run .#setup from the Control checkout root.' >&2
  exit 1
fi
if ! command -v docker >/dev/null || ! docker info >/dev/null 2>&1; then
  printf '%s\n' 'Start a Docker-compatible Linux engine and make its docker command available.' >&2
  exit 1
fi

# Build every requested image first: a missing Linux builder fails before the long UI build,
# and no configured image pin changes until all of them build and load.
data_dir="${XDG_DATA_HOME:-$HOME/.local/share}/control"
mkdir -p "$data_dir"
printf '%s\n' "Building Nix ${CONTROL_SETUP_LINUX_SYSTEM} images: ${images[*]}…"
declare -A image_path image_id
for image in "${images[@]}"; do
  image_output=$image
  if [ "$profile" = full ] && [[ "$image" = worker || "$image" = claude || "$image" = grok || "$image" = antigravity ]]; then image_output="${image}-full"; fi
  if ! image_path[$image]=$(nix build ".#packages.${CONTROL_SETUP_LINUX_SYSTEM}.${image_output}-image" --out-link "$data_dir/${image_output}-image" --print-out-paths); then
    printf '%s\n' "Could not build the ${CONTROL_SETUP_LINUX_SYSTEM} ${image} image. On macOS this needs a Linux Nix builder;" \
      'see "Linux builder on macOS" in docs/setup.md.' >&2
    exit 1
  fi
done

printf '%s\n' 'Building the Nix package with its embedded Rust/WASM UI…'
# The data-directory link roots the package for services; ./result is the checkout's
# own link, the same one `nix build` makes.
package_path=$(nix build .#control --out-link "$data_dir/package" --print-out-paths)
nix build .#control
# Keep a checkout that predates ./result on its old command path; fresh clones get no target/.
if [ -e target/release/control ]; then install -m 755 "$package_path/bin/control" target/release/control; fi
control=$package_path/bin/control
"$control" config init
config_dir=$("$control" config path)

for image in "${images[@]}"; do
  check_image_pin "$config_dir/$image-image-id"
  docker load -i "${image_path[$image]}"
  image_tag=nix
  if [ "$profile" = full ] && [[ "$image" = worker || "$image" = claude || "$image" = grok || "$image" = antigravity ]]; then image_tag=nix-full; fi
  image_id[$image]=$(read_image_id "control-${image}:${image_tag}")
done

for image in "${images[@]}"; do write_image_pin "$config_dir/$image-image-id" "${image_id[$image]}"; done
"$control" config init --provider "$provider" --source-root "$(pwd -P)"

printf '%s\n' 'Setup complete. Checking prerequisites (no model call or credential contents read)…' \
  'Before you sign in, a provider credential failure below is expected.'
if ! "$control" doctor; then
  printf '%s\n' 'Build and image setup succeeded; sign in, then follow any remaining doctor advice.'
fi
printf '%s\n' 'Next: sign in to your chosen provider, then run ./result/bin/control serve.' \
  'Open another terminal and run ./result/bin/control open.'
