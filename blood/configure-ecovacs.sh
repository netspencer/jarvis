#!/bin/sh
# Import the public client's interoperability settings without executing any
# downloaded code. No Python runtime, login, account token or email is needed.
set -eu
umask 077
dir="${JARVIS_ECOVACS_DIR:-$HOME/.config/jarvis}"
mkdir -p "$dir"
[ "$(stat -f %u "$dir")" = "$(id -u)" ] && [ "$(stat -f %Lp "$dir")" = 700 ] || {
  echo "Use a private, owner-only directory for JARVIS_ECOVACS_DIR." >&2
  exit 1
}
src=$(mktemp "$dir/.client-source.XXXXXX")
out=$(mktemp "$dir/.client-conf.XXXXXX")
trap 'rm -f "$src" "$out"' EXIT
curl -fsS 'https://raw.githubusercontent.com/DeebotUniverse/client.py/35173e72d9582263c418e878b1796e8225b5d4c5/deebot_client/authentication.py' -o "$src"
[ "$(shasum -a 256 "$src" | awk '{print $1}')" = 450c78e392447db7d48a09c78d482616c73905214e6320fb5f1ce0a7f441d855 ]
awk -F'"' '/^_(AUTH_)?CLIENT_(KEY|SECRET) =/ {fields[$1]=$2}
END {print fields["_AUTH_CLIENT_KEY = "]; print fields["_AUTH_CLIENT_SECRET = "];
     print fields["_CLIENT_KEY = "]; print fields["_CLIENT_SECRET = "]}' "$src" > "$out"
awk 'NF!=1 {exit 1} END {if(NR!=4)exit 1}' "$out"
mv "$out" "$dir/client.conf"
if [ ! -e "$dir/ecovacs-client-id" ]; then
  (set -C; openssl rand -hex 16 > "$dir/ecovacs-client-id")
fi
echo "US client ready. Existing Keychain entries were left untouched."
