#!/usr/bin/env bash
set -euo pipefail

SRC_BACKUP=""
DB_PATH_ARG=""
ISOLATED=0
NO_RESTART=0

usage() {
  cat <<'EOF'
Usage: restore.sh --src <BACKUP_FILE> [OPTIONS]

Safely restores a Jarvis SQLite backup:
  1. Stops the com.jarvis.family-computer LaunchAgent (unless --isolated).
  2. Preserves the current database as <db-path>.pre-restore.<timestamp> (unless --isolated).
  3. Runs `jarvis admin restore --src <BACKUP_FILE> --invalidate-sessions`, which
     restores the database AND invalidates all restored sessions & pairing codes so
     any device revoked after the snapshot stays denied.
  4. Verifies SQLite integrity and lists device status.
  5. Prints mandatory re-pairing instructions and restarts the service (unless --no-restart or --isolated).

Options:
  --src <PATH>      Path to backup SQLite file to restore (required)
  --db-path <PATH>  Target database path (required with --isolated; defaults to live DB)
  --isolated        Restore into an isolated non-live path without stopping/restarting live service
  --no-restart      Do not restart the LaunchAgent after a live restore
  -h, --help        Show this help message
EOF
}

while [ $# -gt 0 ]; do
  case "$1" in
    --src)
      if [ $# -lt 2 ]; then
        echo "Error: --src requires a backup file path." >&2
        exit 1
      fi
      SRC_BACKUP="$2"
      shift 2
      ;;
    --db-path)
      if [ $# -lt 2 ]; then
        echo "Error: --db-path requires a file path." >&2
        exit 1
      fi
      DB_PATH_ARG="$2"
      shift 2
      ;;
    --isolated)
      ISOLATED=1
      shift
      ;;
    --no-restart)
      NO_RESTART=1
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

if [ -z "${SRC_BACKUP}" ]; then
  echo "Error: --src <BACKUP_FILE> is required." >&2
  usage >&2
  exit 1
fi

if [ ! -f "${SRC_BACKUP}" ] || [ ! -s "${SRC_BACKUP}" ]; then
  echo "Error: Backup file '${SRC_BACKUP}' does not exist or is empty." >&2
  exit 1
fi

ENV_FILE="${JARVIS_ENV_FILE:-${HOME}/.config/jarvis/env}"
if [ -f "${ENV_FILE}" ]; then
  set -a
  # shellcheck disable=SC1090
  . "${ENV_FILE}"
  set +a
fi

JARVIS_BIN="${JARVIS_BIN:-${HOME}/.local/bin/jarvis}"
if [ ! -x "${JARVIS_BIN}" ]; then
  if command -v jarvis >/dev/null 2>&1; then
    JARVIS_BIN="$(command -v jarvis)"
  else
    echo "Error: jarvis binary not found at '${JARVIS_BIN}' or in PATH." >&2
    exit 1
  fi
fi

DATA_DIR="${JARVIS_DATA_DIR:-${HOME}/.local/share/jarvis}"
LIVE_DB_PATH="${JARVIS_DB_PATH:-${DATA_DIR}/jarvis.sqlite}"

if [ "${ISOLATED}" -eq 1 ]; then
  if [ -z "${DB_PATH_ARG}" ]; then
    echo "Error: --isolated requires an explicit --db-path pointing outside the live DB." >&2
    exit 1
  fi
  DB_PATH="${DB_PATH_ARG}"
  if [ "${DB_PATH}" = "${LIVE_DB_PATH}" ]; then
    echo "Error: --isolated target '${DB_PATH}' matches the live DB path. Refusing to overwrite." >&2
    exit 1
  fi
else
  DB_PATH="${DB_PATH_ARG:-${LIVE_DB_PATH}}"
fi

PLIST_PATH="${HOME}/Library/LaunchAgents/com.jarvis.family-computer.plist"
TIMESTAMP="$(date -u +%Y%m%dT%H%M%SZ)"
PRESERVED_PATH=""

if [ "${ISOLATED}" -eq 0 ]; then
  echo "==> Stopping Jarvis LaunchAgent to halt database writes..."
  if command -v launchctl >/dev/null 2>&1; then
    launchctl bootout "gui/$(id -u)" "${PLIST_PATH}" 2>/dev/null || true
  fi
  sleep 1
  if pgrep -f "${JARVIS_BIN} serve" >/dev/null 2>&1; then
    echo "Error: A running 'jarvis serve' process is still active. Stop it before restoring." >&2
    exit 1
  fi

  mkdir -p "$(dirname "${DB_PATH}")"
  if [ -f "${DB_PATH}" ]; then
    PRESERVED_PATH="${DB_PATH}.pre-restore.${TIMESTAMP}"
    echo "==> Preserving current database to ${PRESERVED_PATH}..."
    (
      umask 077
      cp -p "${DB_PATH}" "${PRESERVED_PATH}"
      if [ -f "${DB_PATH}-wal" ]; then
        cp -p "${DB_PATH}-wal" "${PRESERVED_PATH}-wal"
      fi
      if [ -f "${DB_PATH}-shm" ]; then
        cp -p "${DB_PATH}-shm" "${PRESERVED_PATH}-shm"
      fi
    )
    chmod 600 "${PRESERVED_PATH}"
    rm -f "${DB_PATH}-wal" "${DB_PATH}-shm"
  fi
else
  mkdir -p "$(dirname "${DB_PATH}")"
  echo "==> Running isolated restore into ${DB_PATH}..."
fi

echo "==> Restoring database from ${SRC_BACKUP} and invalidating all sessions & pairing codes..."
(
  umask 077
  "${JARVIS_BIN}" admin restore \
    --src "${SRC_BACKUP}" \
    --db-path "${DB_PATH}" \
    --invalidate-sessions
)

if [ ! -s "${DB_PATH}" ]; then
  echo "Error: Restored database '${DB_PATH}' is missing or empty." >&2
  exit 1
fi
chmod 600 "${DB_PATH}"

echo "==> Verifying database integrity..."
if command -v sqlite3 >/dev/null 2>&1; then
  CHECK_RESULT="$(sqlite3 "${DB_PATH}" "PRAGMA integrity_check;")"
  if [ "${CHECK_RESULT}" != "ok" ]; then
    echo "Error: Restored database failed PRAGMA integrity_check: ${CHECK_RESULT}" >&2
    exit 1
  fi
  echo "    SQLite PRAGMA integrity_check: ok"
else
  echo "    Note: sqlite3 CLI not found; skipped external PRAGMA integrity_check."
fi

echo "==> Current device records after session invalidation:"
"${JARVIS_BIN}" admin list-devices --db-path "${DB_PATH}" || true

cat <<EOF

========================================================================
MANDATORY SECURITY NOTICE — RE-PAIRING REQUIRED
========================================================================
All restored device sessions and unused pairing codes have been
INVALIDATED so that any device revoked after the backup snapshot stays
permanently denied.

Restored DB:  ${DB_PATH}
EOF
if [ -n "${PRESERVED_PATH}" ]; then
  echo "Previous DB:  ${PRESERVED_PATH} (reconcile any edits made after backup)"
fi
cat <<EOF

After verifying the service is running, re-pair ONLY approved devices:
  1. Household phone(s):
       ${JARVIS_BIN} admin pair-code --device-name "<Phone Name>" --db-path "${DB_PATH}"
  2. Mac presentation display window:
       ${JARVIS_BIN} admin display-code --device-name "Mac Presentation Window" --db-path "${DB_PATH}"
  3. Confirm any previously revoked phone remains denied (401 Unauthorized).
========================================================================
EOF

if [ "${ISOLATED}" -eq 0 ] && [ "${NO_RESTART}" -eq 0 ]; then
  if [ -f "${PLIST_PATH}" ] && command -v launchctl >/dev/null 2>&1; then
    echo "==> Restarting Jarvis LaunchAgent..."
    launchctl bootstrap "gui/$(id -u)" "${PLIST_PATH}"
    sleep 2
    if command -v curl >/dev/null 2>&1; then
      if curl -fsS http://127.0.0.1:8787/health >/dev/null 2>&1 && curl -fsS http://127.0.0.1:8788/health >/dev/null 2>&1; then
        echo "==> Service restarted and healthy on ports 8787 and 8788."
      else
        echo "Warning: Service started but health endpoints are not yet responding." >&2
        echo "Check ~/Library/Logs/jarvis/stderr.log." >&2
      fi
    fi
  else
    echo "Note: LaunchAgent plist not found at ${PLIST_PATH}; start jarvis manually."
  fi
fi
