-- Ledger v8. The work queue (#486): folds of the `queue.*` events
-- (docs/events.md "Queue").
CREATE TABLE queue_items (
  key        TEXT PRIMARY KEY COLLATE NOCASE,  -- owner/repo#N or TEAM-123
  pos        INTEGER NOT NULL,
  repo       TEXT NOT NULL,
  label      TEXT,
  agent      TEXT,                             -- the CLI that runs the lane
  after_json TEXT NOT NULL,                    -- the keys it waits for
  added_at   TEXT NOT NULL
);
CREATE TABLE queue_limits (
  repo       TEXT PRIMARY KEY COLLATE NOCASE,  -- '' is the whole machine
  lanes      INTEGER NOT NULL,
  updated_at TEXT NOT NULL
);
