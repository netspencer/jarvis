#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_DIR="$(cd "${SCRIPT_DIR}/../.." && pwd)"

INSTALL_BIN_DIR="${HOME}/.local/bin"
INSTALL_BIN="${INSTALL_BIN_DIR}/jarvis"
DATA_DIR="${HOME}/.local/share/jarvis"
CONFIG_DIR="${HOME}/.config/jarvis"
ENV_FILE="${CONFIG_DIR}/env"
LOG_DIR="${HOME}/Library/Logs/jarvis"
LAUNCH_AGENTS_DIR="${HOME}/Library/LaunchAgents"

SKIP_BUILD=0
CUSTOM_BINARY=""
LOAD_AGENTS=0

usage() {
  cat <<'EOF'
Usage: install.sh [OPTIONS]

Build and install the Jarvis Family Computer release binary, directories,
environment config template (~/.config/jarvis/env, mode 0600), and macOS
user LaunchAgents (~/Library/LaunchAgents/com.jarvis.*.plist).

Options:
  --skip-build         Skip frontend & Rust release build; install target/release/jarvis
  --binary <PATH>      Install an existing prebuilt jarvis binary (implies --skip-build)
  --load               Load/restart the installed LaunchAgents immediately after install
  -h, --help           Show this help message
EOF
}

while [ $# -gt 0 ]; do
  case "$1" in
    --skip-build)
      SKIP_BUILD=1
      shift
      ;;
    --binary)
      if [ $# -lt 2 ]; then
        echo "Error: --binary requires a path argument." >&2
        exit 1
      fi
      CUSTOM_BINARY="$2"
      SKIP_BUILD=1
      shift 2
      ;;
    --load)
      LOAD_AGENTS=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "Error: Unknown option '$1'" >&2
      usage >&2
      exit 1
      ;;
  esac
done

echo "==> Jarvis Family Computer installer"
echo "    Repo: ${REPO_DIR}"

if [ "${SKIP_BUILD}" -eq 0 ]; then
  echo "==> Building embedded web assets (npm ci && npm run build)..."
  (
    cd "${REPO_DIR}/web"
    npm ci
    npm run build
  )

  echo "==> Building Rust release binary (cargo build --release --locked)..."
  (
    cd "${REPO_DIR}"
    cargo build --release --locked
  )
fi

SOURCE_BIN="${CUSTOM_BINARY:-${REPO_DIR}/target/release/jarvis}"
if [ ! -f "${SOURCE_BIN}" ]; then
  echo "Error: Release binary not found at '${SOURCE_BIN}'." >&2
  echo "Run without --skip-build, or build first with:" >&2
  echo "  cd \"${REPO_DIR}/web\" && npm ci && npm run build" >&2
  echo "  cd \"${REPO_DIR}\" && cargo build --release --locked" >&2
  exit 1
fi

echo "==> Creating runtime, config, and log directories..."
mkdir -p "${INSTALL_BIN_DIR}" "${DATA_DIR}" "${CONFIG_DIR}" "${LOG_DIR}" "${LAUNCH_AGENTS_DIR}"
chmod 755 "${INSTALL_BIN_DIR}" "${LAUNCH_AGENTS_DIR}"
chmod 700 "${DATA_DIR}" "${CONFIG_DIR}" "${LOG_DIR}"

if [ -f "${INSTALL_BIN}" ]; then
  echo "==> Saving previous binary to ${INSTALL_BIN}.prev for rollback..."
  cp -p "${INSTALL_BIN}" "${INSTALL_BIN}.prev"
fi

echo "==> Installing release binary to ${INSTALL_BIN}..."
TMP_BIN="${INSTALL_BIN}.tmp.$$"
cp "${SOURCE_BIN}" "${TMP_BIN}"
chmod 755 "${TMP_BIN}"
mv "${TMP_BIN}" "${INSTALL_BIN}"

ENV_CREATED=0
if [ ! -f "${ENV_FILE}" ]; then
  echo "==> Creating config template at ${ENV_FILE} (mode 0600, no secrets)..."
  (
    umask 077
    cat > "${ENV_FILE}" <<EOF
# Jarvis Family Computer — Live Environment Configuration
# Keep permissions strictly 0600. NEVER commit this file to git.

# Runtime profile: 'live' for household Mac, 'dev' for local scripted testing only
JARVIS_PROFILE=live
JARVIS_DATA_DIR=${DATA_DIR}
# Optional explicit SQLite override (defaults to \${JARVIS_DATA_DIR}/jarvis.sqlite)
# JARVIS_DB_PATH=${DATA_DIR}/jarvis.sqlite
JARVIS_TIMEZONE=America/Los_Angeles

# Loopback listeners (Tailscale Serve proxies 8787 only; NEVER expose 8788)
JARVIS_CONTROL_ADDR=127.0.0.1:8787
JARVIS_DISPLAY_ADDR=127.0.0.1:8788

# Allowed browser origins (replace with your Tailscale HTTPS hostname)
JARVIS_CONTROL_ORIGIN=https://REPLACE_WITH_TAILSCALE_HOST.ts.net,http://127.0.0.1:8787
JARVIS_DISPLAY_ORIGIN=http://127.0.0.1:8788
JARVIS_SECURE_COOKIES=true

# Anthropic (Rig) — required for live profile
ANTHROPIC_API_KEY=REPLACE_WITH_ANTHROPIC_API_KEY
JARVIS_ANTHROPIC_MODEL=claude-sonnet-4-5

# ElevenLabs STT/TTS — required for live cloud voice
ELEVENLABS_API_KEY=REPLACE_WITH_ELEVENLABS_API_KEY
ELEVENLABS_VOICE_ID=REPLACE_WITH_ELEVENLABS_VOICE_ID

# Optional Home Assistant devices. Lighting and vacuum can be enabled independently.
# HA_URL=ws://homeassistant.local:8123/api/websocket
# HA_TOKEN=REPLACE_WITH_HA_LONG_LIVED_TOKEN
# HA_VACUUM_ENTITY=vacuum.robot
# HA_SCENE_ENTITY=scene.kitchen_evening
# HA_SCENE_NAME=Kitchen Evening

# Backup settings — set to an off-Mac / synced folder (e.g., iCloud Drive, NAS, external drive)
JARVIS_BACKUP_DIR=${DATA_DIR}/backups
JARVIS_BACKUP_RETENTION_DAYS=30
EOF
  )
  chmod 600 "${ENV_FILE}"
  ENV_CREATED=1
else
  chmod 600 "${ENV_FILE}"
  echo "==> Existing ${ENV_FILE} preserved (verified mode 0600)."
fi

render_plist() {
  local src="$1"
  local dst="$2"
  local tmp="${dst}.tmp.$$"
  local safe_home="${HOME//&/\\&}"
  local safe_repo="${REPO_DIR//&/\\&}"
  awk -v home="${safe_home}" -v repo="${safe_repo}" '{
    gsub(/__HOME__/, home);
    gsub(/__REPO_DIR__/, repo);
    print;
  }' "${src}" > "${tmp}"
  chmod 644 "${tmp}"
  mv "${tmp}" "${dst}"
  if command -v plutil >/dev/null 2>&1; then
    plutil -lint "${dst}" >/dev/null
  fi
}

echo "==> Installing LaunchAgents into ${LAUNCH_AGENTS_DIR}..."
SERVICE_PLIST="${LAUNCH_AGENTS_DIR}/com.jarvis.family-computer.plist"
BACKUP_PLIST="${LAUNCH_AGENTS_DIR}/com.jarvis.backup.plist"

render_plist "${REPO_DIR}/ops/launchd/com.jarvis.family-computer.plist" "${SERVICE_PLIST}"
render_plist "${REPO_DIR}/ops/launchd/com.jarvis.backup.plist" "${BACKUP_PLIST}"

if [ "${LOAD_AGENTS}" -eq 1 ]; then
  if [ "${ENV_CREATED}" -eq 1 ] || grep -q "REPLACE_WITH_" "${ENV_FILE}"; then
    echo "Warning: ${ENV_FILE} still contains REPLACE_WITH_ placeholders." >&2
    echo "Edit ${ENV_FILE} first, then load the LaunchAgents manually." >&2
    exit 1
  fi
  if command -v launchctl >/dev/null 2>&1; then
    UID_NUM="$(id -u)"
    echo "==> Reloading LaunchAgents for gui/${UID_NUM}..."
    launchctl bootout "gui/${UID_NUM}" "${SERVICE_PLIST}" 2>/dev/null || true
    launchctl bootstrap "gui/${UID_NUM}" "${SERVICE_PLIST}"
    launchctl bootout "gui/${UID_NUM}" "${BACKUP_PLIST}" 2>/dev/null || true
    launchctl bootstrap "gui/${UID_NUM}" "${BACKUP_PLIST}"
    echo "==> LaunchAgents loaded."
  else
    echo "Warning: launchctl not available on this host; skipping agent load." >&2
  fi
fi

cat <<EOF

Install complete!
  Binary:         ${INSTALL_BIN}
  Data dir:       ${DATA_DIR}
  Env config:     ${ENV_FILE} (mode 0600)
  Logs dir:       ${LOG_DIR}
  LaunchAgents:   ${SERVICE_PLIST}
                  ${BACKUP_PLIST}

Next steps:
  1. Edit ${ENV_FILE} with your live Tailscale origin, API keys, and off-Mac JARVIS_BACKUP_DIR.
  2. Configure Tailscale Serve (controller port 8787 ONLY):
       tailscale serve --bg http://127.0.0.1:8787
  3. Start (or restart) the LaunchAgents:
       launchctl bootstrap "gui/\$(id -u)" "${SERVICE_PLIST}"
       launchctl bootstrap "gui/\$(id -u)" "${BACKUP_PLIST}"
  4. Verify health:
       curl -fsS http://127.0.0.1:8787/health && echo
       curl -fsS http://127.0.0.1:8788/health && echo
  5. Pair your phones and local display window (see docs/runbook.md).
EOF
