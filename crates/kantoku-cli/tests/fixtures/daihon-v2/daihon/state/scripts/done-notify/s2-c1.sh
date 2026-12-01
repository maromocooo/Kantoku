#!/usr/bin/env bash
# daihon-check: done-notify/s2-c1
# def-hash: sha256:ef56157b7d76b175cf47986c300b0f0e90a77f93b2517790b0c2775a6ac40055
# 通知を記録ファイルに出す仮想の出力先で、失敗の通知を確かめる。
set -euo pipefail

command -v sample-cli >/dev/null 2>&1 || exit 77

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
export SAMPLE_CLI_HOME="$work/state"
export SAMPLE_CLI_NOTIFY=file

sample-cli init demo >/dev/null
sample-cli watch demo -- false || true
grep -q "demo が失敗しました（終了コード 1）" "$SAMPLE_CLI_HOME/notifications.log"
