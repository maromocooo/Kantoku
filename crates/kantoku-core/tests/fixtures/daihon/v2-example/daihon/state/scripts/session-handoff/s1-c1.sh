#!/usr/bin/env bash
# daihon-check: session-handoff/s1-c1
# def-hash: sha256:fae6b159e5651dd4b09a0da28352b6d655b01fe21f66e03d6c2439e5c0b79919
# init のあと handoff が終了コード 0 で終わるかを確かめる。
set -euo pipefail

command -v sample-cli >/dev/null 2>&1 || exit 77

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
export SAMPLE_CLI_HOME="$work/state"

sample-cli init demo >/dev/null
sample-cli handoff demo --target laptop >/dev/null
