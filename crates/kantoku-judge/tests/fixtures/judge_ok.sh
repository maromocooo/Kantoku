#!/bin/sh
# Reads the request and answers: yes if the question is log_matches, no otherwise.
req=$(cat)
case "$req" in
  *'"protocol":"kantoku-judge/1"'*) ;;
  *) echo "missing protocol" >&2; exit 2 ;;
esac
case "$req" in
  *'"kind":"log_matches"'*) v=true ;;
  *) v=false ;;
esac
echo "loading model..."
printf '{"answer":{"type":"yes_no","value":%s,"probability":0.87},"rationale":"fixture","model":"fixture-model"}\n' "$v"
