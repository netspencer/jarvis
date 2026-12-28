-- Core schema for Jarvis Family Computer (U2, U3, and foundational U4/U5 tables).

CREATE TABLE IF NOT EXISTS schema_migrations (
    version INTEGER PRIMARY KEY,
    applied_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS devices (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    role TEXT NOT NULL CHECK (role IN ('controller', 'display')),
    session_token_hash TEXT UNIQUE,
    created_at TEXT NOT NULL,
    revoked_at TEXT
);

CREATE INDEX IF NOT EXISTS idx_devices_token_hash
    ON devices(session_token_hash);

CREATE TABLE IF NOT EXISTS pairing_codes (
    id TEXT PRIMARY KEY,
    code_hash TEXT NOT NULL UNIQUE,
    device_name TEXT NOT NULL,
    role TEXT NOT NULL CHECK (role IN ('controller', 'display')),
    created_at TEXT NOT NULL,
    expires_at TEXT NOT NULL,
    used_at TEXT,
    device_id TEXT REFERENCES devices(id)
);

CREATE INDEX IF NOT EXISTS idx_pairing_codes_hash
    ON pairing_codes(code_hash);

CREATE TABLE IF NOT EXISTS list_meta (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    revision INTEGER NOT NULL DEFAULT 0
);

INSERT OR IGNORE INTO list_meta (id, revision) VALUES (1, 0);

CREATE TABLE IF NOT EXISTS groceries (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    normalized_name TEXT NOT NULL,
    quantity TEXT,
    checked INTEGER NOT NULL DEFAULT 0 CHECK (checked IN (0, 1)),
    deleted INTEGER NOT NULL DEFAULT 0 CHECK (deleted IN (0, 1)),
    last_receipt_id TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_groceries_open
    ON groceries(deleted, checked, normalized_name);

CREATE TABLE IF NOT EXISTS turns (
    turn_id TEXT NOT NULL,
    device_id TEXT NOT NULL REFERENCES devices(id),
    status TEXT NOT NULL CHECK (status IN ('pending', 'running', 'completed', 'interrupted', 'canceled', 'failed')),
    transcript TEXT,
    response_text TEXT,
    payload_hash TEXT NOT NULL,
    timings_json TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (device_id, turn_id)
);

CREATE TABLE IF NOT EXISTS operation_receipts (
    receipt_id TEXT PRIMARY KEY,
    caller_device_id TEXT NOT NULL REFERENCES devices(id),
    request_id TEXT,
    turn_id TEXT,
    step_index INTEGER,
    normalized_action_key TEXT,
    operation TEXT NOT NULL,
    payload_hash TEXT NOT NULL,
    status TEXT NOT NULL,
    message TEXT NOT NULL,
    revision INTEGER NOT NULL,
    receipt_json TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_receipts_caller_request
    ON operation_receipts(caller_device_id, request_id)
    WHERE request_id IS NOT NULL;

CREATE UNIQUE INDEX IF NOT EXISTS idx_receipts_turn_step
    ON operation_receipts(caller_device_id, turn_id, step_index)
    WHERE turn_id IS NOT NULL AND step_index IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_receipts_turn_normalized
    ON operation_receipts(caller_device_id, turn_id, normalized_action_key)
    WHERE turn_id IS NOT NULL AND normalized_action_key IS NOT NULL;

CREATE TABLE IF NOT EXISTS turn_stops (
    device_id TEXT NOT NULL REFERENCES devices(id),
    turn_id TEXT NOT NULL,
    stopped_at TEXT NOT NULL,
    PRIMARY KEY (device_id, turn_id)
);
