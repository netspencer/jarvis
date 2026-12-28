#!/usr/bin/env bash
set -euo pipefail

TAG="nightly"
DEST_DIR_ARG=""
DB_PATH_ARG=""
RETENTION_ARG=""

usage() {
  cat <<'EOF'
Usage: backup.sh [OPTIONS]

Creates a consistent SQLite online backup of the Jarvis database using
`jarvis admin backup`, stores it atomically with mode 0600 in the configured
backup directory (off-Mac/synced folder via JARVIS_BACKUP_DIR), verifies
integrity, and optionally prunes expired nightly backups.

Options:
  --tag <LABEL>            Backup label (default: nightly; e.g. pre-upgrade, manual)
  --dest-dir <DIR>         Override backup destination directory (default: $JARVIS_BACKUP_DIR)
  --db-path <PATH>         Override source SQLite DB path
  --retention-days <DAYS>  Prune nightly backups older than DAYS (0 disables; default: 30)
  -h, --help               Show this help message
EOF
}

while [ $# -gt 0 ]; do
  case "$1" in
    --tag)
      if [ $# -lt 2 ]; then
        echo "Error: --tag requires a value." >&2
        exit 1
      fi
      TAG="$2"
      shift 2
      ;;
    --dest-dir)
      if [ $# -lt 2 ]; then
        echo "Error: --dest-dir requires a directory." >&2
        exit 1
      fi
      DEST_DIR_ARG="$2"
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
    --retention-days)
      if [ $# -lt 2 ]; then
        echo "Error: --retention-days requires an integer." >&2
        exit 1
      fi
      RETENTION_ARG="$2"
      shift 2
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

case "${TAG}" in
  ""|*[!A-Za-z0-9._-]*)
    echo "Error: --tag may only contain letters, digits, '.', '_', and '-'." >&2
    exit 1
    ;;
esac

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
DB_PATH="${DB_PATH_ARG:-${JARVIS_DB_PATH:-${DATA_DIR}/jarvis.sqlite}}"
BACKUP_DIR="${DEST_DIR_ARG:-${JARVIS_BACKUP_DIR:-${DATA_DIR}/backups}}"
RETENTION_DAYS="${RETENTION_ARG:-${JARVIS_BACKUP_RETENTION_DAYS:-30}}"

case "${RETENTION_DAYS}" in
  ""|*[!0-9]*)
    echo "Error: retention days must be a non-negative integer (got '${RETENTION_DAYS}')." >&2
    exit 1
    ;;
esac

if [ ! -f "${DB_PATH}" ]; then
  echo "Error: Source database not found at '${DB_PATH}'." >&2
  exit 1
fi

if [ "${BACKUP_DIR}" = "${DATA_DIR}/backups" ]; then
  echo "Warning: JARVIS_BACKUP_DIR is using local default '${BACKUP_DIR}'." >&2
  echo "         Configure JARVIS_BACKUP_DIR in ${ENV_FILE} to an off-Mac or synced folder." >&2
fi

mkdir -p "${BACKUP_DIR}"

TIMESTAMP="$(date -u +%Y%m%dT%H%M%SZ)"
FINAL_DEST="${BACKUP_DIR}/jarvis-${TAG}-${TIMESTAMP}.sqlite"
TMP_DEST="${BACKUP_DIR}/.jarvis-${TAG}-${TIMESTAMP}.sqlite.tmp.$$"

cleanup() {
  rm -f "${TMP_DEST}"
}
trap cleanup EXIT

echo "[${TIMESTAMP}] Starting SQLite online backup (tag=${TAG})..."
(
  umask 077
  "${JARVIS_BIN}" admin backup --db-path "${DB_PATH}" --dest "${TMP_DEST}"
)

if [ ! -s "${TMP_DEST}" ]; then
  echo "Error: Backup file was not created or is empty." >&2
  exit 1
fi

if command -v sqlite3 >/dev/null 2>&1; then
  CHECK_RESULT="$(sqlite3 "${TMP_DEST}" "PRAGMA integrity_check;")"
  if [ "${CHECK_RESULT}" != "ok" ]; then
    echo "Error: Backup integrity_check failed: ${CHECK_RESULT}" >&2
    exit 1
  fi
fi

chmod 600 "${TMP_DEST}"
mv "${TMP_DEST}" "${FINAL_DEST}"
trap - EXIT

echo "[${TIMESTAMP}] Backup complete: ${FINAL_DEST}"

# Only prune scheduled nightly backups; never auto-delete manual or pre-upgrade snapshots.
if [ "${TAG}" = "nightly" ] && [ "${RETENTION_DAYS}" -gt 0 ]; then
  PRUNED_COUNT="$(find "${BACKUP_DIR}" -maxdepth 1 -type f -name 'jarvis-nightly-*.sqlite' -mtime "+${RETENTION_DAYS}" -print -delete | wc -l | tr -d ' ')"
  if [ "${PRUNED_COUNT}" -gt 0 ]; then
    echo "[${TIMESTAMP}] Pruned ${PRUNED_COUNT} nightly backup(s) older than ${RETENTION_DAYS} days."
  fi
fi
