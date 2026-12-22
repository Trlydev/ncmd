#!/usr/bin/env bash
# Release a version: scripts/release.sh 1.0.5
# Sets the version everywhere, updates the lock file, commits, tags and pushes; GitHub builds the
# rest. Checks first, so a wrong tag, a stale Cargo.lock or a personal git identity can't get out.
set -euo pipefail
cd "$(dirname "$0")/.."
die() { echo "release: $*" >&2; exit 1; }

v=${1:-}
v=${v#v}
[[ $v =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "give a version like 1.0.5 (plain numbers: updates compare them)"
cur=$(grep -m1 '^version' Cargo.toml | cut -d'"' -f2)

[[ $(git config user.email) == *@users.noreply.github.com ]] ||
    die "your git email is public in every commit. Set the GitHub one first:
  git config user.name <handle> && git config user.email <id>+<handle>@users.noreply.github.com"
[[ $(git branch --show-current) == main ]] || die "switch to main first"
[[ -z $(git status --porcelain) ]] || die "commit (or stash) your changes first"
git fetch -q --tags origin
[[ $(git rev-list --count HEAD..origin/main) == 0 ]] || die "GitHub has newer commits: git pull --ff-only"
git rev-parse -q --verify "refs/tags/v$v" >/dev/null && die "v$v already exists"
[[ $(printf '%s\n' "${cur%%-*}" "$v" | sort -V | tail -1) == "$v" ]] || die "$v is older than the current $cur"

sed -i "s/^version = \"$cur\"/version = \"$v\"/" Cargo.toml crates/client/Cargo.toml crates/proto/Cargo.toml
cargo update -q --workspace --offline
cargo metadata --locked --offline --format-version 1 >/dev/null || die "Cargo.lock doesn't match"
[[ $(grep -c "^version = \"$v\"" Cargo.toml crates/client/Cargo.toml crates/proto/Cargo.toml | grep -c ':1$') == 3 ]] || die "a Cargo.toml didn't get version $v"

git add Cargo.toml Cargo.lock crates/client/Cargo.toml crates/proto/Cargo.toml
git diff --cached --quiet || git commit -q -m "v$v"
git tag "v$v"
[[ -n ${DRY_RUN:-} ]] && { echo "dry run: v$v committed and tagged here, nothing pushed"; exit 0; }
git push -q --atomic origin main "v$v"
echo "v$v pushed — GitHub builds it: gh run watch"
