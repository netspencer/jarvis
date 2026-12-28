CREATE TABLE IF NOT EXISTS blood_failures (at INTEGER NOT NULL);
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
