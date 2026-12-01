#!/usr/bin/env bash
# daihon-check: session-handoff/s2-c1
# def-hash: sha256:86a83e6cf68d9f802d6bb096599f2689ac7661f0922d267f9e93d2844fbc45f7
# 1 台の中で 2 つの作業コピーを 2 台のマシンに見立てて確かめる（仮想）。
set -euo pipefail

command -v sample-cli >/dev/null 2>&1 || exit 77

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
git init -q --bare "$work/remote.git"
git clone -q "$work/remote.git" "$work/desk" 2>/dev/null
git clone -q "$work/remote.git" "$work/laptop" 2>/dev/null

(
  cd "$work/desk"
  export SAMPLE_CLI_HOME="$PWD/.sample-cli-state"
  sample-cli init demo >/dev/null
  sample-cli handoff demo --target laptop >/dev/null
  git add -A && git -c user.name=check -c user.email=check@example.invalid commit -qm handoff
  git push -q origin HEAD 2>/dev/null
)

cd "$work/laptop"
git pull -q origin HEAD 2>/dev/null
export SAMPLE_CLI_HOME="$PWD/.sample-cli-state"
out="$(sample-cli resume demo)"
test "$out" = "resumed demo on target: laptop"
