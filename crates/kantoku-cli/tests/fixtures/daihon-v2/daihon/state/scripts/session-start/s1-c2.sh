#!/usr/bin/env bash
# daihon-check: session-start/s1-c2
# def-hash: sha256:2b117d37a108741aaf1529e998579faa04af905fa2a004ffdc7d2b59a3a313d9
# init のあとの list に demo の行があるかを確かめる。
set -euo pipefail

command -v sample-cli >/dev/null 2>&1 || exit 77

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
export SAMPLE_CLI_HOME="$work/state"

sample-cli init demo >/dev/null
sample-cli list | grep -qx 'demo'
