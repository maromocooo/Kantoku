#!/usr/bin/env bash
# daihon-check: session-start/s1-c1
# def-hash: sha256:2de88d24ac55634f04f84c8434ca7f2c2c29e1c0d151ff421bf52cffde23f520
# 空の SAMPLE_CLI_HOME で init し、終了コードと出力を確かめる。
set -euo pipefail

command -v sample-cli >/dev/null 2>&1 || exit 77

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
export SAMPLE_CLI_HOME="$work/state"

out="$(sample-cli init demo)"
test "$out" = "initialized session: demo"
