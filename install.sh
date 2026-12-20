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
#
# The version: Cargo.toml holds major.minor; the patch is the number of commits since the
# commit that last changed that `version =` line. `./install.sh minor` or `major` bumps
# Cargo.toml, commits only Cargo.toml and Cargo.lock, tags vX.Y.0 here (never pushed),
# then builds X.Y.0.
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
INSTALL_DIR="${TASKTRAIL_INSTALL_DIR:-${XDG_DATA_HOME:-$HOME/.local/share}/tasktrail}"
BIN_DIR="${TASKTRAIL_BIN_DIR:-$HOME/.local/bin}"
PROGRAMS=(tasktrail tasktraild)
FROM="" FROM_SOURCE=0 UNINSTALL=0 DELETE_DATA=0 YES=0 BUMP="" PRINT_VERSION=0

usage() {
  cat <<USAGE
Usage: ./install.sh [major | minor | patch] [options]
  (none) or patch       build major.minor.<commits since the last version bump>
  minor                 x.1.y -> x.2.0: commit Cargo.toml + Cargo.lock, tag v<x.2.0> here
  major                 1.x.y -> 2.0.0: the same; nothing is ever pushed
  --install-dir <path>  where the programs go (default: $INSTALL_DIR)
  --bin-dir <path>      where the symlinks go (default: $BIN_DIR)
  --from <folder>       install the programs found in that folder
  --from-source         build from source even if prebuilt programs are present
  --uninstall           run `tasktrail uninstall`: remove TaskTrail (asks before deleting its data)
  --delete-data         with --uninstall: delete data/ without asking
  -y, --yes             never ask: data/ is kept unless --delete-data is given
  --print-version       work out the version (and bump it, with major/minor), print it,
                        and stop before building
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
    --print-version) PRINT_VERSION=1; shift ;;
    major|minor|patch)
      [ -z "$BUMP" ] || { echo "Give one of major, minor or patch." >&2; exit 2; }
      BUMP="$1"; shift ;;
    -h|--help) usage; exit 0 ;;
    *) echo "Unknown option: $1" >&2; usage >&2; exit 2 ;;
  esac
done

[ "$BUMP" = patch ] && BUMP=""

step() { printf '\033[36m==> %s\033[0m\n' "$1"; }
ok()   { printf '\033[32m    %s\033[0m\n' "$1"; }
note() { printf '\033[90m    %s\033[0m\n' "$1"; }
warn() { printf '\033[33m    %s\033[0m\n' "$1"; }
have() { command -v "$1" >/dev/null 2>&1; }
has_all() { for p in "${PROGRAMS[@]}"; do [ -x "$1/$p" ] || return 1; done; }
fail() { echo "$1" >&2; exit 1; }

# major.minor.patch from Cargo.toml's first `version =` line (the workspace's).
cargo_version() { sed -n 's/^version *= *"\([0-9]*\.[0-9]*\.[0-9]*\)".*/\1/p' "$HERE/Cargo.toml" | head -n1; }

# The patch: commits since the commit that last changed that line.
patch_count() {
  local base
  base="$(git -C "$HERE" log -1 --format=%H -G '^version *=' -- Cargo.toml 2>/dev/null || true)"
  if [ -n "$base" ]; then git -C "$HERE" rev-list --count "$base..HEAD"; else git -C "$HERE" rev-list --count HEAD; fi
}

# `major` / `minor`: Cargo.toml and Cargo.lock get the new version, in one commit of their
# own, tagged here. Anything else uncommitted is left alone.
bump_version() {
  local now major minor new gitdir
  git -C "$HERE" rev-parse HEAD >/dev/null 2>&1 || fail "the version is set when building from source in a git checkout: $HERE isn't one"
  [ "$(git -C "$HERE" rev-parse --is-shallow-repository)" = true ] && fail 'this is a shallow clone: run `git fetch --unshallow` first'
  gitdir="$(git -C "$HERE" rev-parse --absolute-git-dir)"
  if [ -e "$gitdir/MERGE_HEAD" ] || [ -d "$gitdir/rebase-merge" ] || [ -d "$gitdir/rebase-apply" ] || [ -e "$gitdir/CHERRY_PICK_HEAD" ]; then
    fail 'a merge or rebase is in progress: finish it first'
  fi
  [ -z "$(git -C "$HERE" status --porcelain -- Cargo.toml Cargo.lock)" ] || fail 'Cargo.toml or Cargo.lock has uncommitted changes: commit or undo them first (the version bump commits only the version)'
  now="$(cargo_version)"
  [ -n "$now" ] || fail "no version = \"x.y.z\" line in $HERE/Cargo.toml"
  major="${now%%.*}"; minor="${now#*.}"; minor="${minor%%.*}"
  if [ "$BUMP" = major ]; then new="$((major + 1)).0.0"; else new="$major.$((minor + 1)).0"; fi
  git -C "$HERE" rev-parse -q --verify "refs/tags/v$new" >/dev/null && fail "tag v$new already exists: pick another bump or remove the tag"
  step "Version $now -> $new"
  # The first `version =` line only: the workspace's.
  awk -v v="$new" '!done && /^version *=/ { print "version = \"" v "\""; done = 1; next } { print }' "$HERE/Cargo.toml" > "$HERE/Cargo.toml.new"
  mv -f "$HERE/Cargo.toml.new" "$HERE/Cargo.toml"
  if [ -f "$HERE/Cargo.lock" ]; then
    (cd "$HERE" && cargo update -w --offline >/dev/null 2>&1) || { git -C "$HERE" checkout -- Cargo.toml; fail 'cargo update -w --offline failed: Cargo.lock is unchanged, and so is Cargo.toml'; }
  fi
  git -C "$HERE" commit -q -m "chore: version $new" -- Cargo.toml $( [ -f "$HERE/Cargo.lock" ] && echo Cargo.lock ) || fail 'the version commit failed'
  git -C "$HERE" tag -a "v$new" -m "version $new"
  ok "Committed and tagged v$new here. Push it when you're ready."
}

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
  # `tasktrail uninstall` does it all: it asks about the data and the task worktrees too.
  if [ -x "$INSTALL_DIR/tasktrail" ] && "$INSTALL_DIR/tasktrail" uninstall --help >/dev/null 2>&1; then
    set -- uninstall
    if [ "$YES" = 1 ]; then set -- "$@" --yes; fi
    if [ "$DELETE_DATA" = 1 ]; then set -- "$@" --delete-data; fi
    TASKTRAIL_BIN_DIR="$BIN_DIR" exec "$INSTALL_DIR/tasktrail" "$@"
  fi
  # An older install, without that command.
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
if [ -n "$BUMP" ] && { [ -n "$FROM" ] || { has_all "$HERE" && [ "$FROM_SOURCE" = 0 ]; } || [ ! -f "$HERE/Cargo.toml" ]; }; then
  fail "the version is set when building from source: $BUMP needs the source folder (and --from-source if prebuilt programs sit next to this script)"
fi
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
  if [ "$PRINT_VERSION" = 0 ] && ! have cc && ! have gcc && ! have clang; then
    echo 'No C compiler/linker found: install one (e.g. build-essential, or gcc via your package manager).' >&2
    exit 1
  fi
  if [ -n "$BUMP" ]; then
    have git || fail 'the version is set from git: git is not on PATH'
    bump_version
  fi
  BUILD="build"; NUMBER=""
  if have git && git -C "$HERE" rev-parse HEAD >/dev/null 2>&1; then
    commit="$(git -C "$HERE" rev-parse --short HEAD)"
    local_changes=""
    [ -n "$(git -C "$HERE" status --porcelain --untracked-files=no)" ] && local_changes=" + local changes"
    BUILD="build $commit$local_changes, $(date '+%Y-%m-%d %H:%M')"
    if [ "$(git -C "$HERE" rev-parse --is-shallow-repository)" = true ]; then
      warn 'this is a shallow clone: the patch number may be low (git fetch --unshallow fixes it)'
    fi
    mm="$(cargo_version)"; mm="${mm%.*}"
    [ -n "$mm" ] && NUMBER="$mm.$(patch_count)"
  else
    BUILD="built $(date '+%Y-%m-%d %H:%M')"
  fi
  if [ "$PRINT_VERSION" = 1 ]; then
    echo "${NUMBER:-$(cargo_version)}"
    exit 0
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

# TaskTrail for VS Code (PLAN-29, 29.7 C): built from editors/vscode when Node is here.
if [ -f "$HERE/editors/vscode/package.json" ]; then
  step 'TaskTrail for VS Code'
  if have node && have npm; then
    if (cd "$HERE/editors/vscode" && npm ci --no-audit --no-fund >/dev/null 2>&1 && npm run -s compile >/dev/null 2>&1 \
        && npx --no-install vsce package --no-dependencies --skip-license --allow-missing-repository -o "$INSTALL_DIR/tasktrail-vscode.vsix" >/dev/null 2>&1); then
      ok "built $INSTALL_DIR/tasktrail-vscode.vsix"
      if "$INSTALL_DIR/tasktrail" editor install --vsix "$INSTALL_DIR/tasktrail-vscode.vsix"; then
        ok 'installed in your editor'
      else
        warn 'not installed in an editor: run "tasktrail editor install" once VS Code is set as the editor (Settings → Editor).'
      fi
    else
      warn "VS Code extension not built: npm failed in $HERE/editors/vscode. Run 'npm ci && npx vsce package' there to see why."
    fi
  else
    warn "VS Code extension not built: Node and npm weren't found. Install Node, then run the installer again."
  fi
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
