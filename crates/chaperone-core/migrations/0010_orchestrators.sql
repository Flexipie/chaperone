-- Ledger v10. One orchestrator session per repo (#491): folds of the
-- `orchestrator.*` events (docs/events.md "Orchestrator").
CREATE TABLE orchestrators (
  repo             TEXT PRIMARY KEY COLLATE NOCASE,  -- switched on for `queue run`
  path             TEXT NOT NULL,                    -- its checkout
  max_context      INTEGER NOT NULL,                 -- tokens
  session          TEXT,                             -- the one that may act; none between two
  lease_expires_at TEXT,
  woken_at         TEXT,                             -- none until its first prompt
  told_json        TEXT NOT NULL DEFAULT '[]'        -- what was open at its last prompt
);
CREATE INDEX events_orchestrator ON events (json_extract(payload_json, '$.repo'), kind, at)
  WHERE kind IN ('orchestrator.started', 'orchestrator.decided');
