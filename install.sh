#!/usr/bin/env bash
# Installs TaskTrail (tasktrail and its daemon tasktraild) on Linux/macOS.
#
# Where the programs come from, first match wins:
#   --from <folder>   tasktrail and tasktraild in that folder
#   prebuilt          both next to this script
#   from source       run inside the project folder (where Cargo.toml is)
#
# They go to ~/.local/share/tasktrail (data/ lives there and is kept on updates),
# with symlinks in ~/.local/bin.
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
INSTALL_DIR="${TASKTRAIL_INSTALL_DIR:-${XDG_DATA_HOME:-$HOME/.local/share}/tasktrail}"
BIN_DIR="${TASKTRAIL_BIN_DIR:-$HOME/.local/bin}"
PROGRAMS=(tasktrail tasktraild)
FROM="" FROM_SOURCE=0 UNINSTALL=0 DELETE_DATA=0 YES=0

usage() {
  cat <<USAGE
Usage: ./install.sh [options]
  --install-dir <path>  where the programs go (default: $INSTALL_DIR)
  --bin-dir <path>      where the symlinks go (default: $BIN_DIR)
  --from <folder>       install the programs found in that folder
  --from-source         build from source even if prebuilt programs are present
  --uninstall           remove the programs and symlinks (asks before deleting data/)
  --delete-data         with --uninstall: delete data/ without asking
  -y, --yes             never ask: data/ is kept unless --delete-data is given
USAGE
}

while [ $# -gt 0 ]; do
  case "$1" in
    --install-dir) INSTALL_DIR="$2"; shift 2 ;;
    --bin-dir) BIN_DIR="$2"; shift 2 ;;
    --from) FROM="$2"; shift 2 ;;
    --from-source) FROM_SOURCE=1; shift ;;
    --uninstall) UNINSTALL=1; shift ;;
    --delete-data) DELETE_DATA=1; shift ;;
    -y|--yes) YES=1; shift ;;
    -h|--help) usage; exit 0 ;;
    *) echo "Unknown option: $1" >&2; usage >&2; exit 2 ;;
  esac
done

step() { printf '\033[36m==> %s\033[0m\n' "$1"; }
ok()   { printf '\033[32m    %s\033[0m\n' "$1"; }
note() { printf '\033[90m    %s\033[0m\n' "$1"; }
warn() { printf '\033[33m    %s\033[0m\n' "$1"; }
have() { command -v "$1" >/dev/null 2>&1; }
has_all() { for p in "${PROGRAMS[@]}"; do [ -x "$1/$p" ] || return 1; done; }

stop_daemon() {
  [ -x "$INSTALL_DIR/tasktrail" ] || return 0
  pgrep -f "$INSTALL_DIR/tasktraild" >/dev/null 2>&1 || return 0
  note 'stopping the running TaskTrail daemon (agents stop; they resume later)...'
  "$INSTALL_DIR/tasktrail" daemon stop >/dev/null 2>&1 || true
  for _ in $(seq 1 75); do
    pgrep -f "$INSTALL_DIR/tasktraild" >/dev/null 2>&1 || { ok 'daemon stopped'; return 0; }
    sleep 0.2
  done
  echo "The TaskTrail daemon didn't stop. Run 'tasktrail daemon stop', then this script again." >&2
  exit 1
}

# ------------------------------------------------------------ uninstall
if [ "$UNINSTALL" = 1 ]; then
  step "Uninstalling TaskTrail from $INSTALL_DIR"
  stop_daemon
  for p in "${PROGRAMS[@]}"; do
    link="$BIN_DIR/$p"
    if [ -L "$link" ] && [ "$(readlink "$link")" = "$INSTALL_DIR/$p" ]; then rm -f "$link"; ok "removed $link"; fi
    if [ -f "$INSTALL_DIR/$p" ]; then rm -f "$INSTALL_DIR/$p"; ok "deleted $p"; fi
  done
  rm -f "${XDG_DATA_HOME:-$HOME/.local/share}/applications/tasktrail-url.desktop"
  data="$INSTALL_DIR/data"
  if [ -d "$data" ]; then
    del=0
    if [ "$DELETE_DATA" = 1 ]; then del=1
    elif [ "$YES" = 0 ]; then
      read -r -p "    Delete $data (your projects, cards and settings)? [y/N] " a || a=""
      case "$a" in [Yy]*) del=1 ;; esac
    fi
    if [ "$del" = 1 ]; then rm -rf "$data"; ok "deleted $data"; else note "kept $data"; fi
  fi
  rmdir "$INSTALL_DIR" 2>/dev/null || true
  note 'Git worktrees, branches and port blocks TaskTrail made stay where they are.'
  exit 0
fi

echo
echo " TaskTrail installer"
echo

# ------------------------------------------------------------ tools it uses
step 'Checking the tools TaskTrail runs'
if have git; then ok "$(git --version)"; else warn 'Git is not on PATH: TaskTrail needs it.'; fi
if have claude; then ok 'Claude Code found'; else warn 'Claude Code (claude) is not on PATH: the agents need it.'; fi

# ------------------------------------------------------------ get the programs
if [ -n "$FROM" ]; then
  has_all "$FROM" || { echo "$FROM must hold ${PROGRAMS[*]}." >&2; exit 1; }
  step "Using the programs in $FROM"
  SOURCE_DIR="$(cd "$FROM" && pwd)"
elif has_all "$HERE" && [ "$FROM_SOURCE" = 0 ]; then
  step 'Using the prebuilt programs next to this script'
  SOURCE_DIR="$HERE"
elif [ -f "$HERE/Cargo.toml" ]; then
  step 'Building from source'
  if ! have cargo; then
    echo 'Rust is not installed: get it from https://rustup.rs, open a new terminal, and run this script again.' >&2
    exit 1
  fi
  if ! have cc && ! have gcc && ! have clang; then
    echo 'No C compiler/linker found: install one (e.g. build-essential, or gcc via your package manager).' >&2
    exit 1
  fi
  BUILD="build"; NUMBER=""
  if have git && git -C "$HERE" rev-parse HEAD >/dev/null 2>&1; then
    commit="$(git -C "$HERE" rev-parse --short HEAD)"
    local_changes=""
    [ -n "$(git -C "$HERE" status --porcelain --untracked-files=no)" ] && local_changes=" + local changes"
    BUILD="build $commit$local_changes, $(date '+%Y-%m-%d %H:%M')"
    count="$(git -C "$HERE" rev-list --count HEAD)"
    mm="$(sed -n 's/^version *= *"\([0-9]*\)\.\([0-9]*\)\..*/\1.\2/p' "$HERE/Cargo.toml" | head -n1)"
    [ -n "$mm" ] && NUMBER="$mm.$count"
  else
    BUILD="built $(date '+%Y-%m-%d %H:%M')"
  fi
  note "compiling ${NUMBER:+$NUMBER, }$BUILD (the first build takes a few minutes)..."
  (
    cd "$HERE"
    export TASKTRAIL_BUILD="$BUILD"
    [ -n "$NUMBER" ] && export TASKTRAIL_VERSION="$NUMBER"
    cargo build --release --locked -p tasktrail-tui -p tasktrail-daemon
  )
  SOURCE_DIR="$HERE/target/release"
  has_all "$SOURCE_DIR" || { echo "The build finished but $SOURCE_DIR lacks ${PROGRAMS[*]}." >&2; exit 1; }
  ok 'build finished'
else
  echo 'Nothing to install: use --from <folder>, put the programs next to this script, or run it in the TaskTrail source folder.' >&2
  exit 1
fi

# ------------------------------------------------------------ install
step "Installing to $INSTALL_DIR"
mkdir -p "$INSTALL_DIR" "$BIN_DIR"
stop_daemon
for p in "${PROGRAMS[@]}"; do
  # Replace via rename so a running binary isn't overwritten in place.
  install -m 755 "$SOURCE_DIR/$p" "$INSTALL_DIR/$p.new"
  mv -f "$INSTALL_DIR/$p.new" "$INSTALL_DIR/$p"
  ln -sfn "$INSTALL_DIR/$p" "$BIN_DIR/$p"
  ok "installed $p"
done

# tasktrail:// links (Linux desktops with xdg-utils)
if [ "$(uname -s)" = Linux ] && have xdg-mime; then
  apps="${XDG_DATA_HOME:-$HOME/.local/share}/applications"
  mkdir -p "$apps"
  cat > "$apps/tasktrail-url.desktop" <<DESKTOP
[Desktop Entry]
Type=Application
Name=TaskTrail
Exec=$INSTALL_DIR/tasktrail open %u
Terminal=true
NoDisplay=true
MimeType=x-scheme-handler/tasktrail;
DESKTOP
  xdg-mime default tasktrail-url.desktop x-scheme-handler/tasktrail >/dev/null 2>&1 || true
  ok 'tasktrail:// links open TaskTrail'
fi

case ":$PATH:" in
  *":$BIN_DIR:"*) ;;
  *) warn "$BIN_DIR is not on your PATH. Add this to your shell profile:  export PATH=\"$BIN_DIR:\$PATH\"" ;;
esac
ok "$("$INSTALL_DIR/tasktrail" --version) installed (data/ kept)"

echo
echo ' Done!'
echo '  1. cd into a git repo and run:  tasktrail init   (then just: tasktrail)'
echo '  2. Press ? inside the app to see all keys.'
