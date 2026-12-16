#!/usr/bin/env bash
# Prints `true` when a change cuts a release, else `false`. Reads the change's file list on
# stdin; SUBJECT is a pull request's title or a queue entry's commit message. A cut is
# titled `chore(release): cut X.Y.Z`, or changes Cargo.toml to a version with no GitHub Release.
# Env: SUBJECT, REPO, GH_TOKEN (for the release lookup).
set -euo pipefail

case "${SUBJECT:-}" in
  "chore(release): cut "*)
    echo true
    exit 0
    ;;
esac

if grep -qx 'Cargo.toml'; then
  version=$(python3 -I -c 'import tomllib; print(tomllib.load(open("Cargo.toml", "rb"))["workspace"]["metadata"]["workspaces"]["version"])') ||
    version=""
  if [ -z "$version" ] || ! gh api "repos/$REPO/releases/tags/$version" --silent 2>/dev/null; then
    echo true
    exit 0
  fi
fi
echo false
