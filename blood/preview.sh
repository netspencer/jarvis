#!/bin/sh
# Per-login loopback preview. Store launchd files in the checkout, not LaunchAgents.
set -eu
umask 077
cd "$(dirname "$0")"
root=$(pwd -P)
state="$root/../.local/native"
mkdir -p "$state"
database="${JARVIS_DB:-$state/house.sqlite}"
robot="${JARVIS_ECOVACS_DIR:-$root/../.local/ecovacs}"
zone="${TZ:-$(readlink /etc/localtime | sed 's|.*zoneinfo/||')}"
domain="gui/$(id -u)"
action="${1:-status}"
if [ "$#" -gt 0 ]; then shift; fi
if [ "$#" -eq 0 ]; then set -- serve display scheduler watch; fi

for service in "$@"; do
  case "$service" in serve|display|scheduler|watch) ;; *) echo "Unknown service" >&2; exit 1;; esac
  label="local.jarvis.blood.$service"
  file="$state/$service.plist"
  case "$action" in
    status)
      printf '%s ' "$service"
      if launchctl print "$domain/$label" >/dev/null 2>&1; then
        launchctl print "$domain/$label" | awk '/state = / {print $3;exit}'
      else echo stopped; fi
      ;;
    stop)
      if launchctl print "$domain/$label" >/dev/null 2>&1; then launchctl bootout "$domain/$label"; fi
      ;;
    start)
      test -x "$root/bin/jarvis"
      if [ "$service" = watch ] && [ ! -s "$robot/client.conf" ]; then echo 'Skipping unconfigured Ecovacs observer'; continue; fi
      if launchctl print "$domain/$label" >/dev/null 2>&1; then echo "$service already registered"; continue; fi
      plutil -create xml1 "$file"
      plutil -insert Label -string "$label" "$file"
      plutil -insert WorkingDirectory -string "$root" "$file"
      plutil -insert ProgramArguments -json '[]' "$file"
      plutil -insert ProgramArguments.0 -string "$root/bin/jarvis" "$file"
      plutil -insert ProgramArguments.1 -string "$service" "$file"
      plutil -insert RunAtLoad -bool YES "$file"
      plutil -insert StandardOutPath -string "$state/$service.log" "$file"
      plutil -insert StandardErrorPath -string "$state/$service.err" "$file"
      plutil -insert EnvironmentVariables -json '{}' "$file"
      plutil -insert EnvironmentVariables.JARVIS_DB -string "$database" "$file"
      plutil -insert EnvironmentVariables.TZ -string "$zone" "$file"
      if [ -s "$robot/client.conf" ]; then
        plutil -insert EnvironmentVariables.JARVIS_ECOVACS_DIR -string "$robot" "$file"
      fi
      launchctl bootstrap "$domain" "$file"
      ;;
    *) echo 'Use preview.sh start|stop|status [serve display scheduler watch]' >&2; exit 1;;
  esac
done
