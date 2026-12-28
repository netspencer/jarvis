#!/bin/sh
# Keep this process in the foreground so Ctrl-C releases the tunnel blocks.
set -eu
case "${1:-}" in
  ""|-*|*[!a-zA-Z0-9_.-]*) echo 'Usage: rex.sh FULL_HOST_LABEL [web|agent|both]' >&2; exit 2;;
esac
cli=$(command -v rex || true)
if [ ! -x "$cli" ]; then cli='/Applications/Rex.app/Contents/Helpers/Rex Server.rex/Contents/MacOS/rex'; fi
[ -x "$cli" ] || { echo 'Install Rex on this computer.' >&2; exit 1; }
host=$1
mode=${2:-both}
set -- -S "$host" forward new
case "$mode" in web|agent|both) ;; *) echo 'Expected web, agent or both' >&2; exit 2;; esac
if [ "$mode" != agent ]; then
  echo 'Controller at http://localhost:18797/'
  set -- "$@" -L 127.0.0.1:18797:127.0.0.1:8797
fi
if [ "$mode" != web ]; then
  echo 'Agent at http://127.0.0.1:18799/mcp'
  set -- "$@" -L 127.0.0.1:18799:127.0.0.1:8799
fi
exec "$cli" "$@"
