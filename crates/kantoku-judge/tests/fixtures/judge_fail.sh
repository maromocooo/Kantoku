#!/bin/sh
# Exits non-zero with a message on stderr.
cat >/dev/null
echo "model not found" >&2
exit 3
