#!/bin/bash
set -euo pipefail

rid=z2K8fticzSEZb5PF9YDFk2GHY3V3b
delegate=z6MkkqggdCL9gzKmDcrEYVjT4NW5TbB8E6jmkrnW34sj9oih
stable_base=23376d0b1deb0dfa6a8473d3ac7fa60f442c3153
unstable_base=a0d914e0ac6ba6685e6edf4eb7a87b34dfa75f8b
export GIT_TERMINAL_PROMPT=0 GIT_NO_REPLACE_OBJECTS=1
unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_OBJECT_DIRECTORY GIT_ALTERNATE_OBJECT_DIRECTORIES GIT_COMMON_DIR GIT_NAMESPACE

stop() {
  printf '%s\n' "$1" >&2
  exit "${2:-12}"
}

step() {
  printf '\n==> %s\n' "$1"
}

progress() {
  if [[ $mode == --update && $report == --progress ]]; then
    printf '::pengvin::%s\n' "$*"
  fi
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

sync_release() {
  rad node status --only nid >/dev/null 2>&1 || stop "Start Radicle with 'rad node start'."
  progress sync
  if [[ ! -d $store ]]; then
    rad seed --no-fetch --scope followed "rad:$rid" >&2 || stop "Could not add PengVIn to Radicle." 20
  fi
  timeout -k 3 120 rad sync --fetch --replicas 1 --timeout 90s --signed-refs-feature-level parent "rad:$rid" >&2 ||
    stop "Could not sync PengVIn. Check your connections with 'rad node status'." 20
}

revision() {
  local commit base=$stable_base
  if [[ $1 == unstable ]]; then base=$unstable_base; fi
  commit=$(git -C "$store" cat-file blob "$signed:refs" | awk -v ref="refs/heads/$1" '$2 == ref { print $1 }') &&
    [[ $commit =~ ^[a-f0-9]{40}$ ]] || stop "The $1 branch is unavailable on Radicle." 20
  git -C "$store" merge-base --is-ancestor "$base" "$commit" 2>/dev/null ||
    stop "Your Radicle copy of $1 is out of date. Check for updates again." 20
  echo "$commit"
}

repository() {
  [[ $(git -C "$1" rev-parse --is-inside-work-tree --show-prefix 2>/dev/null) == true ]]
}

prepare_source() {
  local kept
  if [[ -e $src || -L $src ]] && ! { repository "$src" && git -C "$src" fsck --full --no-dangling --no-progress >/dev/null 2>&1; }; then
    kept=$src.$(date +%Y%m%d-%H%M%S)
    mv -T "$src" "$kept" || stop "Cannot move $src out of the way." 30
    printf 'The damaged checkout was moved to %s.\n' "$kept" >&2
  fi
  if [[ ! -e $src ]]; then
    git init -q "$src" || stop "Cannot create $src" 30
  fi
}

fetch_commit() {
  git -C "$src" cat-file -e "$1^{commit}" 2>/dev/null && return 0
  git -C "$src" -c fetch.fsckObjects=true fetch -q --no-tags --no-write-fetch-head --no-recurse-submodules \
    "rad://$rid/$delegate" "$1" || stop "Could not read the signed source from Radicle." 20
}

fetch_source() {
  local target=${restore:-$release}
  progress verify "${target:0:12}"
  fetch_commit "$release"
  local head other channel=main
  head=$(installed_commit) || return 0
  if [[ $head == "$previous" ]] || git -C "$src" merge-base --is-ancestor "$head" "$release"; then
    return
  fi
  if [[ $branch == main ]]; then channel=unstable; fi
  if ! other=$(git -C "$src" rev-parse --verify -q "refs/pengvin/$channel"); then
    other=$(revision "$channel")
    git -C "$store" merge-base --is-ancestor "$head" "$other" || stop "The installed build is not in the $channel history." 30
    git -C "$src" update-ref "refs/pengvin/$channel" "$head" || stop "Cannot save the $channel revision." 30
    other=$head
  fi
  if [[ $head != "$other" ]]; then
    local restored
    restored=$(git -C "$src" rev-parse --verify -q refs/pengvin/restored) || restored=
    [[ $head == "$restored" && -n $other ]] && git -C "$src" merge-base --is-ancestor "$head" "$other" ||
      stop "The release does not follow the installed build." 30
  fi
  git -C "$src" merge-base "$head" "$release" >/dev/null || stop "The channels have no shared history." 30
}

save_revision() {
  local action="delete refs/pengvin/restored"
  if [[ -n $restore ]]; then action="update refs/pengvin/restored $restore"; fi
  git -C "$src" update-ref --stdin <<EOF || stop "Cannot save the $branch revision." 30
update refs/pengvin/$branch $tip
$action
EOF
}

check_out() {
  repository "$build" && git -C "$build" checkout -q -f --detach "$release" 2>/dev/null &&
    git -C "$build" clean -qfdx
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

build_release() {
  if ! check_out; then
    rm -rf "$build"
    git clone -q --shared --no-checkout "$src" "$build" && check_out || stop "Cannot check out the signed source." 30
  fi
  require_build_tools
  save_revision
  progress build
  step "Building PengVIn"
  (cd "$build" && CARGO_TARGET_DIR=$data/target cargo build --release --locked -p pengvin) || stop "Build failed." 40
  "$data/target/release/pengvin" --version >/dev/null || stop "The new build does not start." 40
  local kerosene=()
  if [[ -f $build/mods/kerosene/Cargo.toml ]] && build_kerosene; then
    kerosene=(--kerosene "$build/mods/kerosene")
  fi
  progress install
  "$data/target/release/pengvin" install ${kerosene[@]+"${kerosene[@]}"} || stop "Installation failed." 40
}

installed_commit() {
  local current
  current=$(readlink -f "$data/current") || return 1
  current=${current##*/}
  current=${current%%-*}
  [[ $current =~ ^[a-f0-9]{12}$ ]] && git -C "$src" rev-parse --verify -q "$current^{commit}"
}

record_channel() {
  local folder
  folder=$(readlink -f "$data/current") || return 0
  printf '%s %s\n' "$branch" "$release" >"$folder/.channel" && mv -f "$folder/.channel" "$folder/channel" || :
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
  local src=$data/src build=$data/build pengvin=$data/current/pengvin mode=install report= tool release
  local branch=main option tip restore= history=false refresh=false store signed previous
  case ${1:-} in
    install | --check | --update) mode=$1; shift ;;
  esac
  for option; do
    case $option in
      --unstable) branch=unstable ;;
      --progress) report=--progress ;;
      --refresh) [[ $mode == --check ]] || stop "Refresh requires an update check."; refresh=true ;;
      --history) [[ $mode == --check ]] || stop "History requires an update check."; history=true ;;
      --restore=*)
        restore=${option#*=}
        [[ $mode == --update && $restore =~ ^[a-f0-9]{40}$ ]] || stop "Invalid build ID." 30
        ;;
      *) stop "Unknown update option: $option" ;;
    esac
  done
  PATH=${RAD_HOME:-$HOME/.radicle}/bin:${CARGO_HOME:-$HOME/.cargo}/bin:$PATH
  for tool in git timeout flock awk; do
    command -v "$tool" >/dev/null || stop "Install $tool first."
  done
  command -v rad >/dev/null || stop "Install Radicle to get PengVIn updates."
  store=$(rad self --home 2>/dev/null)/storage/$rid || stop "Set up Radicle with 'rad auth'."
  if [[ $mode != --check ]]; then
    mkdir -p "$data"
    exec 9>>"$data/update.lock"
    flock -n 9 || stop "Another update is running." 14
    if [[ -d $src/target && ! -L $src/target && ! -e $data/target ]]; then
      mv -T "$src/target" "$data/target" 2>/dev/null || :
    fi
  fi
  [[ $mode != install ]] || step "Looking for the latest signed release"
  if [[ $refresh == true || $mode == --update && -z $restore || $mode == install && ! -d $store ]]; then
    sync_release
  fi
  [[ -d $store ]] || stop "Check for updates to download PengVIn with Radicle." 20
  signed=$(rad inspect --sigrefs "rad:$rid" | awk -v key="$delegate" '$1 == key && $3 == "parent" { print $2 }') &&
    [[ $signed =~ ^[a-f0-9]{40}$ ]] || stop "Radicle could not verify the release signature." 20
  release=$(revision "$branch")
  if previous=$(git -C "$src" rev-parse --verify -q "refs/pengvin/$branch" 2>/dev/null); then
    git -C "$store" merge-base --is-ancestor "$previous" "$release" || stop "The release would roll back or replace your $branch history." 30
  fi
  if [[ $mode == --check ]]; then
    echo "$release"
    if [[ $history == true ]]; then
      git -C "$store" log --first-parent --skip=1 --no-show-signature --format='%H%x09%cs%x09%s' "$release" -- ||
        stop "Cannot read the $branch history." 30
    fi
    return
  fi
  prepare_source
  fetch_source
  tip=$release
  if [[ -n $restore ]]; then
    git -C "$src" rev-list --first-parent --skip=1 "$tip" -- | grep -Fx "$restore" >/dev/null ||
      stop "That build is not in the $branch history." 30
    release=$restore
  fi
  if installed; then
    save_revision
  else
    build_release
    progress confirm
    installed || stop "The installed version does not match the signed release." 40
  fi
  record_channel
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
