#!/bin/bash
set -euo pipefail

repo=https://github.com/bobcatchris/PengVIn-for-RDNA1.git
branch=main
export GIT_TERMINAL_PROMPT=0

stop() {
  printf '%s\n' "$1" >&2
  exit "${2:-12}"
}

step() {
  printf '\n==> %s\n' "$1"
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

build_kerosene() {
  local cxx=${CXX:-c++}
  if ! command -v "${cxx%% *}" >/dev/null; then
    printf 'No C++ compiler found, so Kerosene is not installed.\n' >&2
    return 1
  fi
  step "Building Kerosene"
  (cd "$build" && CARGO_TARGET_DIR=$data/target cargo build --release --locked -p kerosene) && return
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
  if ! (cd "$build" && CARGO_TARGET_DIR=$data/target cargo build --release --locked -p pengvin); then
    printf 'The lockfile did not fit this tree; building without --locked.\n' >&2
    (cd "$build" && CARGO_TARGET_DIR=$data/target cargo build --release -p pengvin) || stop "Build failed." 40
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
  case ${1:-} in
    install | --check | --update) mode=$1; shift ;;
  esac
  [[ $# == 0 ]] || stop "Unknown option: $1"
  for tool in git timeout flock awk; do
    command -v "$tool" >/dev/null || stop "Install $tool first."
  done
  if [[ $mode != --check ]]; then
    mkdir -p "$data"
    exec 9>>"$data/update.lock"
    flock -n 9 || stop "Another update is running." 14
    if [[ -d $src/target && ! -L $src/target && ! -e $data/target ]]; then
      mv -T "$src/target" "$data/target" 2>/dev/null || :
    fi
  fi
  if [[ ! -d $src/.git ]]; then
    git init -q "$src" || stop "Cannot create $src" 30
    git -C "$src" remote add origin "$repo"
  fi
  git -C "$src" remote get-url origin >/dev/null 2>&1 || git -C "$src" remote add origin "$repo"
  git -C "$src" fetch -q --no-tags origin "$branch" || stop "Could not fetch from $repo." 20
  release=$(git -C "$src" rev-parse "origin/$branch") || stop "There is no $branch branch."
  if [[ $mode == --check ]]; then
    echo "$release"
    return
  fi
  if installed; then
    printf 'PengVIn is already at %s.\n' "${release:0:12}"
  else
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

main "$@"
