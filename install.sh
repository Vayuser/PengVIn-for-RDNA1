#!/bin/bash
set -euo pipefail

repo=https://github.com/bit-twins/PengVIn-for-RDNA1.git
branch=main
source_ref=refs/pengvin/github-main
check_timeout=20
export GIT_TERMINAL_PROMPT=0
export GIT_OPTIONAL_LOCKS=0

stop() {
  printf '%s\n' "$1" >&2
  exit "${2:-12}"
}

step() {
  printf '\n==> %s\n' "$1"
}

build_child=

stop_build() {
  local i
  if [[ -n ${build_child:-} ]] && kill -0 "$build_child" 2>/dev/null; then
    kill -TERM -- "-$build_child" 2>/dev/null || kill -TERM "$build_child" 2>/dev/null || true
    for i in {1..30}; do
      kill -0 "$build_child" 2>/dev/null || break
      sleep 0.1
    done
    kill -KILL -- "-$build_child" 2>/dev/null || kill -KILL "$build_child" 2>/dev/null || true
    wait "$build_child" 2>/dev/null || true
  fi
  build_child=
}

on_signal() {
  local code=$1
  stop_build
  trap - EXIT TERM INT HUP
  exit "$code"
}

# One read-only lookup of the branch head. Nothing else is printed to stdout.
latest_release() {
  local row commit
  if ! row=$(timeout -k 2 "$check_timeout" git ls-remote --exit-code --refs "$repo" "refs/heads/$branch" 2>/dev/null); then
    stop "Could not read $branch from $repo." 20
  fi
  commit=${row%%$'\t'*}
  [[ $row == "$commit"$'\t'"refs/heads/$branch" && $commit =~ ^[0-9a-f]{40}$ ]] ||
    stop "Invalid GitHub release ID." 20
  printf '%s\n' "$commit"
}

require_build_tools() {
  if ! command -v cc >/dev/null; then
    local id
    for id in $(. /etc/os-release && echo "${ID:-} ${ID_LIKE:-}"); do
      case $id in
        arch | cachyos | manjaro | endeavouros) stop "Install GCC first: sudo pacman -S --needed gcc" ;;
        fedora | nobara | rhel | centos) stop "Install GCC first: sudo dnf install gcc" ;;
        debian | ubuntu | linuxmint | pop) stop "Install GCC first: sudo apt install gcc" ;;
      esac
    done
    stop "Install a C compiler first."
  fi
  if [[ -f $build/crates/pengvin-gpu/build.rs ]] && ! command -v glslangValidator >/dev/null; then
    local id
    for id in $(. /etc/os-release && echo "${ID:-} ${ID_LIKE:-}"); do
      case $id in
        arch | cachyos | manjaro | endeavouros) stop "Install glslang: sudo pacman -S --needed glslang" ;;
        fedora | nobara | rhel | centos) stop "Install glslang: sudo dnf install glslang" ;;
        debian | ubuntu | linuxmint | pop) stop "Install glslang: sudo apt install glslang-tools" ;;
      esac
    done
    stop "Install glslangValidator to compile the shaders."
  fi
  if ! command -v rustup >/dev/null || ! command -v cargo >/dev/null; then
    stop "Install Rustup first: https://rustup.rs"
  fi
}

repository() {
  [[ $(git -C "$1" rev-parse --is-inside-work-tree --show-prefix 2>/dev/null) == true ]]
}

cargo_build() {
  local rc=0
  # Own process group so TERM/INT/HUP takes cargo, rustc and their children down together.
  set -m
  (cd "$build" && CARGO_TARGET_DIR="$data/target" exec cargo build --release "$@") &
  build_child=$!
  wait "$build_child" || rc=$?
  build_child=
  set +m
  return "$rc"
}

build_kerosene() {
  local cxx=${CXX:-c++}
  if ! command -v "${cxx%% *}" >/dev/null; then
    printf 'No C++ compiler found, so Kerosene is not installed.\n' >&2
    return 1
  fi
  step "Building Kerosene"
  if cargo_build -p kerosene; then
    return 0
  fi
  printf 'Kerosene did not build, so it is not installed.\n' >&2
  return 1
}

check_out() {
  if repository "$build" && git -C "$build" checkout -q -f --detach "$release" 2>/dev/null; then
    git -C "$build" clean -qfdx
    return 0
  fi
  rm -rf "$build"
  git clone -q --shared --no-checkout "$src" "$build" &&
    git -C "$build" checkout -q -f --detach "$release"
}

build_release() {
  check_out || stop "Cannot check out the source." 30
  require_build_tools
  step "Building PengVIn"
  if ! cargo_build --locked -p pengvin; then
    printf 'The lockfile did not fit this tree; building without --locked.\n' >&2
    cargo_build -p pengvin || stop "Build failed." 40
  fi
  "$data/target/release/pengvin" --version >/dev/null || stop "The new build does not start." 40
  local kerosene=()
  if [[ -f $build/mods/kerosene/Cargo.toml ]] && build_kerosene; then
    kerosene=(--kerosene "$build/mods/kerosene")
  fi
  step "Installing PengVIn"
  "$data/target/release/pengvin" install ${kerosene[@]+"${kerosene[@]}"} || stop "Installation failed." 40
}

installed() {
  local current
  current=$(readlink -f "$data/current") || return 1
  [[ -x $pengvin && ${current##*/} == "${release:0:12}-"* ]]
}

main() {
  [[ $(uname -sm) == 'Linux x86_64' ]] || stop "PengVIn runs on x86-64 Linux, and this is $(uname -sm)"
  [[ $(id -u) != 0 ]] || stop "Run this as your own user, not as root."
  local data=${XDG_DATA_HOME:-}
  [[ $data == /* ]] || data=$HOME/.local/share
  data=$data/PengVIn
  local src=$data/src build=$data/build pengvin=$data/current/pengvin mode=install release
  local sources=false progress=false
  case ${1:-} in
    install | --check | --update) mode=$1; shift ;;
  esac
  case ${1:-} in
    --unstable | --history)
      stop "The GitHub installer does not support $1." 12
      ;;
    --restore | --restore=*)
      stop "Restoring an older build is not supported by the GitHub installer." 12
      ;;
    --clean-builds)
      stop "Clean builds are not supported by the GitHub installer." 12
      ;;
  esac
  if [[ $mode == --check ]]; then
    if [[ ${1:-} == --sources ]]; then
      sources=true
      shift
    fi
    if [[ ${1:-} == --refresh ]]; then
      shift
    fi
    [[ $# == 0 ]] || stop "Unknown option: $1"
    if [[ $sources == true ]]; then
      # Remote experiment discovery is disabled on this release channel; local Git checkouts are separate.
      return 0
    fi
    command -v git >/dev/null || stop "Install git first." 12
    command -v timeout >/dev/null || stop "Install timeout first." 12
    latest_release
    return
  fi
  if [[ $mode == --update && ${1:-} == --progress ]]; then
    progress=true
    shift
  fi
  [[ $# == 0 ]] || stop "Unknown option: $1"
  for tool in git timeout flock; do
    command -v "$tool" >/dev/null || stop "Install $tool first." 12
  done
  mkdir -p "$data"
  exec 9>>"$data/update.lock"
  flock -n 9 || stop "Another update is running." 14
  if [[ $mode != --check && ! -d $src/.git ]]; then
    git init -q "$src" || stop "Cannot create $src" 30
  fi
  # Always fetch from the canonical repository, regardless of a cached origin remote or ref.
  timeout -k 2 120 git -C "$src" fetch -q --no-tags "$repo" "+refs/heads/$branch:$source_ref" ||
    stop "Could not fetch $branch from $repo." 20
  release=$(git -C "$src" rev-parse --verify "$source_ref^{commit}") ||
    stop "Could not resolve the fetched GitHub release." 20
  [[ $release =~ ^[0-9a-f]{40}$ ]] || stop "Invalid GitHub release ID." 20
  if installed; then
    printf 'PengVIn is already at %s.\n' "${release:0:12}"
  else
    if [[ $mode == --update && $progress == true ]]; then
      export CARGO_TERM_PROGRESS_WHEN=always
      export CARGO_TERM_PROGRESS_WIDTH=120
      export CARGO_TERM_COLOR=never
    fi
    if [[ -d $src/target && ! -L $src/target && ! -e $data/target ]]; then
      mv -T "$src/target" "$data/target" 2>/dev/null || :
    fi
    build_release
    installed || stop "The installed version does not match the fetched release." 40
  fi
  mkdir -p "$(readlink -f "$data/current")"
  printf '%s %s\n' "$branch" "$release" >"$(readlink -f "$data/current")/.channel" &&
    mv -f "$(readlink -f "$data/current")/.channel" "$(readlink -f "$data/current")/channel" || :
  [[ $mode == install ]] || return 0
  exec 9>&-
  if [[ -n ${WAYLAND_DISPLAY:-}${DISPLAY:-} ]]; then
    setsid -f "$pengvin" gui </dev/null >/dev/null 2>&1
    step "PengVIn is open, and it is in your application menu from now on"
  else
    step "PengVIn is in your application menu"
  fi
}

trap 'on_signal 143' TERM
trap 'on_signal 130' INT
trap 'on_signal 129' HUP
trap 'stop_build' EXIT
main "$@"
