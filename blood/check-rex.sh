#!/bin/sh
# Explicit local integration test. Only the session created below is used.
set -eu
umask 077
cd "$(dirname "$0")"
cli=$(command -v rex || true)
if [ ! -x "$cli" ]; then cli='/Applications/Rex.app/Contents/Helpers/Rex Server.rex/Contents/MacOS/rex'; fi
unset REX_SERVER REX_BLOCK
state=$(mktemp -d "$PWD/../.local/rex-test.XXXXXX")
session=
tunnel=
server=
cleanup() {
  if [ -n "$tunnel" ]; then kill -INT "$tunnel" 2>/dev/null || true; fi
  if [ -n "$session" ]; then "$cli" kill "$session"; fi
  if [ -n "$server" ]; then kill "$server" 2>/dev/null || true; fi
}
trap cleanup EXIT
env -i PATH="$PATH" JARVIS_PORT=19351 JARVIS_REX_PORT=19352 JARVIS_DB="$state/test.sqlite" \
  bin/jarvis serve > "$state/log" &
server=$!
sleep 0.3
grep -q 19351 "$state/log"
session=$("$cli" --autostart=false new "jarvis-test-$$" --shell=none -- /bin/sleep 60)
test -n "$session"
"$cli" forward new --session "$session" -L 127.0.0.1:19352:127.0.0.1:19351 &
tunnel=$!
target=http://localhost:19352
request() { curl --noproxy '*' -4 -s --max-time 2 -o /dev/null -w '%{http_code}' "$@"; }
for i in 1 2 3 4 5; do
  if [ "$(request "$target/health")" = 200 ]; then break; fi
  sleep 0.3
done
kill -0 "$tunnel"
test "$(request "$target/health")" = 200
test "$(request "$target/api/snapshot")" = 401
test "$(request "$target/api/snapshot" -H 'Host: other.invalid')" = 403
test "$(request "$target/api/commands" -H 'Origin: http://127.0.0.1:19351' -d '{}')" = 403
test "$(request "$target/api/commands" -H "Origin: $target" -H 'Content-Type: application/json' -d '{}')" = 401
echo 'Rex loopback forward, host, origin and authorization passed.'
