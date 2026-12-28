-- Reminders schema for Jarvis Family Computer (U6).

CREATE TABLE IF NOT EXISTS reminders (
    id TEXT PRIMARY KEY,
    title TEXT NOT NULL,
    normalized_title TEXT NOT NULL,
    due_at_utc TEXT NOT NULL,
    timezone TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('scheduled', 'due', 'acknowledged', 'canceled')),
    created_by TEXT NOT NULL REFERENCES devices(id),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    due_marked_at TEXT,
    acknowledged_at TEXT,
    canceled_at TEXT
);

CREATE INDEX IF NOT EXISTS idx_reminders_state_due
    ON reminders(state, due_at_utc);
