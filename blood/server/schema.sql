CREATE TABLE IF NOT EXISTS blood_failures (at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS blood_sources (
    device TEXT NOT NULL REFERENCES devices(id),
    kind TEXT NOT NULL CHECK(kind IN ('calendar','home')),
    digest TEXT NOT NULL UNIQUE,
    expires INTEGER NOT NULL,
    linked INTEGER NOT NULL DEFAULT 0,
    seen INTEGER,
    PRIMARY KEY(device, kind)
);
CREATE TRIGGER IF NOT EXISTS blood_unlink AFTER UPDATE OF revoked_at ON devices
WHEN NEW.revoked_at IS NOT NULL BEGIN
    DELETE FROM blood_sources WHERE device=NEW.id;
END;
CREATE TABLE IF NOT EXISTS blood_settings (key TEXT PRIMARY KEY,value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS blood_display (
    id INTEGER PRIMARY KEY CHECK(id=1), device TEXT, session TEXT,
    expires INTEGER, seen INTEGER, card TEXT, command TEXT,
    ack_by INTEGER, idle_until INTEGER, revision INTEGER, label TEXT
);
INSERT OR IGNORE INTO blood_display(id,card) VALUES(1,'blank');
CREATE TABLE IF NOT EXISTS blood_jobs (
    id TEXT PRIMARY KEY, args TEXT NOT NULL, submitted INTEGER NOT NULL,
    state TEXT NOT NULL, updated INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS blood_agents (
    device TEXT PRIMARY KEY REFERENCES devices(id),
    digest TEXT NOT NULL UNIQUE,
    scope TEXT NOT NULL CHECK(scope IN ('read','edit','control'))
);
