#!/bin/sh
# Prints something that is not a valid response.
cat >/dev/null
echo '{"answer": {"type": "yes_no", "value": tru'
