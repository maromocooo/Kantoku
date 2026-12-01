#!/usr/bin/env bash
# daihon-check: done-notify/s1-c2
# def-hash: sha256:5864d203c85b1bc2ce7c9533d76121e8ff58c9203955fb2e166c79907d81fd42
# 通知を記録ファイルに出す仮想の出力先で、成功の通知を確かめる。
set -euo pipefail

command -v sample-cli >/dev/null 2>&1 || exit 77

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
export SAMPLE_CLI_HOME="$work/state"
export SAMPLE_CLI_NOTIFY=file

sample-cli init demo >/dev/null
sample-cli watch demo -- sleep 1
grep -c "demo が終わりました" "$SAMPLE_CLI_HOME/notifications.log" | grep -qx 1
