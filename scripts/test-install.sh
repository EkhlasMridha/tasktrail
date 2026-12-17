#!/usr/bin/env bash
# Tests install.sh's versioning (plan 29.1) in a scratch repo: a plain install counts
# commits since the last bump, `minor` commits and tags only the version, a dirty
# Cargo.toml stops a bump, and --from refuses one. Nothing is built or installed.
#   bash scripts/test-install.sh
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SCRATCH="$(mktemp -d)"
trap 'rm -rf "$SCRATCH"' EXIT
fails=0
check() { if [ "$2" = "$3" ]; then echo "ok   $1"; else echo "FAIL $1: expected [$3], got [$2]"; fails=$((fails + 1)); fi; }

repo="$SCRATCH/repo"
mkdir -p "$repo/a/src" "$SCRATCH/home" "$SCRATCH/prebuilt"
cd "$repo"
git init -q
git config user.email test@example.com
git config user.name test
git config commit.gpgsign false
git config tag.gpgsign false
cat > Cargo.toml <<'TOML'
[workspace]
resolver = "2"
members = ["a"]

[workspace.package]
version = "0.1.0"
edition = "2021"
TOML
printf '[package]\nname = "a"\nversion.workspace = true\nedition.workspace = true\n' > a/Cargo.toml
: > a/src/lib.rs
cargo generate-lockfile --offline -q
cp "$HERE/install.sh" .
git add -A
git commit -q -m init
for i in 1 2 3; do echo "$i" > "f$i"; git add "f$i"; git commit -q -m "c$i"; done

# Run the installer here; keep its last line (the version) and its exit code.
export HOME="$SCRATCH/home" TASKTRAIL_INSTALL_DIR="$SCRATCH/home/tt" TASKTRAIL_BIN_DIR="$SCRATCH/home/bin"
run() { out="$(bash ./install.sh "$@" 2>&1)" && code=0 || code=$?; last="$(printf '%s\n' "$out" | tail -n1)"; }

run --print-version
check "no argument builds 0.1.<commits since the version line>" "$last" "0.1.3"
run patch --print-version
check "patch is the same as no argument" "$last" "0.1.3"
check "a plain install makes no tag" "$(git tag)" ""

head_before="$(git rev-parse HEAD)"
echo untracked-change >> f1
run minor --print-version
check "minor builds 0.2.0" "$last" "0.2.0"
check "minor makes one commit" "$(git rev-list --count "$head_before..HEAD")" "1"
check "the commit holds only Cargo.toml and Cargo.lock" "$(git show --name-only --format= HEAD | sort | tr '\n' ' ')" "Cargo.lock Cargo.toml "
check "the commit message" "$(git log -1 --format=%s)" "chore: version 0.2.0"
check "the tag is made, annotated, on the bump" "$(git for-each-ref --format='%(objecttype) %(*objectname)' refs/tags/v0.2.0)" "tag $(git rev-parse HEAD)"
check "Cargo.lock matches" "$(grep -A1 '^name = "a"' Cargo.lock | tail -n1)" 'version = "0.2.0"'
check "other changes stay uncommitted" "$(git status --porcelain)" " M f1"
check "nothing is pushed (no remote)" "$(git remote)" ""
case "$out" in *"Committed and tagged v0.2.0 here. Push it when you're ready."*) check "says it's not pushed" yes yes ;; *) check "says it's not pushed" no yes ;; esac
git checkout -q f1

echo 4 > f4; git add f4; git commit -q -m c4
run --print-version
check "the patch counts from the bump" "$last" "0.2.1"

echo '# local' >> Cargo.toml
run minor --print-version
check "a dirty Cargo.toml stops minor" "$code" "1"
check "and says why" "$last" "Cargo.toml or Cargo.lock has uncommitted changes: commit or undo them first (the version bump commits only the version)"
git checkout -q Cargo.toml

git tag -a v0.3.0 -m x
run minor --print-version
check "an existing tag stops minor" "$last" "tag v0.3.0 already exists: pick another bump or remove the tag"
check "and nothing was written" "$(git status --porcelain)" ""
git tag -d v0.3.0 >/dev/null

run major --from "$SCRATCH/prebuilt"
check "--from refuses major" "$code" "1"
case "$last" in "the version is set when building from source"*) check "and says why" yes yes ;; *) check "and says why: $last" no yes ;; esac

run major --print-version
check "major builds 1.0.0" "$last" "1.0.0"

clone="$SCRATCH/shallow"
git clone -q --depth 1 "file://$repo" "$clone"
cp "$repo/install.sh" "$clone/"
( cd "$clone" && bash ./install.sh minor --print-version 2>&1 | tail -n1 ) > "$SCRATCH/shallow.out" || true
check "a shallow clone stops minor" "$(cat "$SCRATCH/shallow.out")" 'this is a shallow clone: run `git fetch --unshallow` first'

[ "$fails" = 0 ] && echo "all install.sh checks passed" || { echo "$fails install.sh check(s) failed"; exit 1; }
