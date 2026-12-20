set -euo pipefail
cargo build -q -p chaperone-cli -p chaperone-fake
BIN="$PWD/target/debug/chaperone"
T=$(mktemp -d "${TMPDIR:-/tmp}/smoke555.XXXX")
trap 'rm -rf "$T"; echo "stopped: removed $T"' EXIT
DB="$T/ledger.db"
g1() { "$BIN" --db "$DB" work get 1; }
c() { "$BIN" --db "$DB" "$@" --agent lane --session lane; }
"$BIN" --db "$DB" migrate >/dev/null
c work create --title t >/dev/null
c work claim 1 --account work >/dev/null
hook() { echo "$2" | DAISY_AGENT=lane DAISY_SESSION=lane CHAPERONE_WORK=1 PATH="$T/bin:$PATH" CHAPERONE_RESUME_WAIT=0 "$BIN" --db "$DB" hook "$1"; }
events() { sqlite3 "$DB" "SELECT id, kind, json_extract(payload_json,'$.type'), json_extract(payload_json,'$.note'), json_extract(payload_json,'$.changed.cli_session_id.to'), json_extract(payload_json,'$.account') FROM events WHERE id > $1 ORDER BY id"; }
last() { sqlite3 "$DB" "SELECT max(id) FROM events"; }

echo '$ hook stop-failure {"error":"rate_limit","session_id":"sess-abc"}'
n=$(last); hook stop-failure '{"error":"rate_limit","session_id":"sess-abc"}'
events $n
echo '$ work get 1 | cli_session_id, account'
g1 | jq -c '.data | {cli_session_id, account}'
[ "$(g1 | jq -r .data.cli_session_id)" = sess-abc ] && echo "case rate-limit-session"

echo '$ same stop again'
n=$(last); hook stop-failure '{"error":"rate_limit","session_id":"sess-abc"}'
echo "new events: $(events $n | wc -l | tr -d ' ')"
[ -z "$(events $n)" ] && echo "case repeat-stop"

echo '$ work claim 1 --account personal (the switch)'
n=$(last); c work claim 1 --account personal >/dev/null
events $n
g1 | jq -c '.data | {account, cli_session_id}'
[ "$(events $n | wc -l | tr -d ' ')" = 1 ] && [ "$(g1 | jq -r .data.account)" = personal ] && echo "case switch"

echo '$ hook stop-failure {"error":"server_error","session_id":"sess-xyz"} with a stub herdr'
mkdir -p "$T/bin"; printf '#!/bin/sh\necho "$*" >> %s/herdr.log\n' "$T" > "$T/bin/herdr"; chmod +x "$T/bin/herdr"
n=$(last); hook stop-failure '{"error":"server_error","session_id":"sess-xyz"}'
for i in $(seq 50); do [ -s "$T/herdr.log" ] && break; sleep 0.2; done
events $n
echo "herdr got: $(cat "$T/herdr.log")"
grep -q "auto-resume 1/2" "$T/herdr.log" && [ "$(g1 | jq -r .data.cli_session_id)" = sess-abc ] && echo "case server-error"

echo '$ review on a free account (fake claude logging CLAUDE_CONFIG_DIR)'
chaperone slot run -- cargo nextest run -p chaperone-cli --test verify --test hook a_review_runs_on_an_account a_rate_limit_stop stop_failure 2>&1 | grep -E "PASS|FAIL|Summary"
