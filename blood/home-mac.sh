#!/bin/sh
# Run on the designated home Mac as the signed-in household account.
set -eu
umask 077
cd "$(dirname "$0")"
domain="gui/$(id -u)"
agents="$HOME/Library/LaunchAgents"
case "${1:-}" in
  stage)
    case "${2:-}" in /*) root=$2;; *) echo 'Supply an absolute path for a new staging directory.' >&2; exit 2;; esac
    agents="$root/LaunchAgents";;
  install|uninstall) root="$HOME/Library/Application Support/Jarvis";;
  *) echo 'Usage: home-mac.sh stage ABSOLUTE_DIR | install | uninstall' >&2; exit 2;;
esac
roles='serve display scheduler agent watch'
if [ "$1" = uninstall ]; then
  for role in $roles; do
    label="local.jarvis.home.$role"
    file="$agents/$label.plist"
    if [ -f "$file" ] && [ "$(plutil -extract ProgramArguments.0 raw "$file")" = "$root/jarvis" ]; then
      if launchctl print "$domain/$label" >/dev/null 2>&1; then launchctl bootout "$domain/$label"; fi
      mv "$file" "$root/$label.disabled"
    fi
  done
  echo 'Stopped services. The private database and executable remain in Application Support.'
  exit
fi
test -x bin/jarvis
if [ "$1" = stage ]; then mkdir -m 700 "$root"; else
  for role in $roles; do
    if launchctl print "$domain/local.jarvis.blood.$role" >/dev/null 2>&1 ||
       launchctl print "$domain/local.jarvis.home.$role" >/dev/null 2>&1 ||
       [ -e "$agents/local.jarvis.home.$role.plist" ]; then
      echo "Existing Jarvis job for $role. Stop the preview or uninstall this version before installing." >&2
      exit 1
    fi
  done
  mkdir -p "$root"
fi
root=$(cd "$root" && pwd -P)
mkdir -p "$agents"
robot="${JARVIS_ECOVACS_DIR:-$root/ecovacs}"
case "$robot" in /*) ;; *) echo 'Use an absolute Ecovacs directory.' >&2; exit 2;; esac
tz="${TZ:-$(readlink /etc/localtime | sed 's|.*zoneinfo/||')}"
install -m 700 bin/jarvis "$root/jarvis.new"
mv "$root/jarvis.new" "$root/jarvis"
db="$root/house.sqlite"
JARVIS_DB="$db" "$root/jarvis" devices | grep -q '^\['
for role in $roles; do
  if [ "$role" = watch ] && [ ! -s "$robot/client.conf" ]; then continue; fi
  label="local.jarvis.home.$role"
  file="$root/$label.new"
  plutil -create xml1 "$file"
  put() { plutil -insert "$@" "$file"; }
  put Label -string "$label"
  put WorkingDirectory -string "$root"
  put ProgramArguments -json '[]'
  put ProgramArguments.0 -string "$root/jarvis"
  put ProgramArguments.1 -string "$role"
  put RunAtLoad -bool YES
  put ThrottleInterval -integer 30
  # Bad sign-in is a clean watch exit. Do not loop on a Keychain prompt.
  if [ "$role" = watch ]; then put KeepAlive -json '{"SuccessfulExit":false}'
  else put KeepAlive -bool YES; fi
  put EnvironmentVariables -json '{}'
  put EnvironmentVariables.JARVIS_DB -string "$db"
  put EnvironmentVariables.TZ -string "$tz"
  if [ -s "$robot/client.conf" ]; then put EnvironmentVariables.JARVIS_ECOVACS_DIR -string "$robot"; fi
  case "$role" in
    serve) put EnvironmentVariables.JARVIS_REX_PORT -string 18797;;
    agent) put EnvironmentVariables.JARVIS_REX_PORT -string 18799;;
  esac
  plutil -lint "$file"
  mv "$file" "$agents/$label.plist"
  if [ "$1" = install ]; then launchctl bootstrap "$domain" "$agents/$label.plist"; fi
done
