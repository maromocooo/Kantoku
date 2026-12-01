#!/usr/bin/env bash
# daihon-check: session-handoff/s1-c2
# def-hash: sha256:8ade1ddf7dae568d8390fd4233e4b9a8913bb9320201a7176f186912cc60d360
# handoff のあとの status に引き継ぎ先が出るかを確かめる。
set -euo pipefail

command -v sample-cli >/dev/null 2>&1 || exit 77

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
export SAMPLE_CLI_HOME="$work/state"

sample-cli init demo >/dev/null
sample-cli handoff demo --target laptop >/dev/null
sample-cli status demo | grep -qx 'target: laptop'
