#!/bin/sh
# Runs `chaperone hook <event>` in a lane or an orchestrator's session. Silent and exit 0
# otherwise: neither, no binary, or one too old to know `hook` must never break a session.
[ -n "$CHAPERONE_WORK$CHAPERONE_ORCHESTRATOR" ] || exit 0
out=$(chaperone hook "$1" 2>/dev/null) && [ -n "$out" ] && printf '%s\n' "$out"
exit 0
