-- Ledger v9. What `queue run` starts (#489): folds of `queue.switched`,
-- `queue.started` and `queue.failed` (docs/events.md "Queue").
ALTER TABLE queue_items ADD COLUMN failed INTEGER NOT NULL DEFAULT 0;  -- starts that failed
ALTER TABLE queue_items ADD COLUMN error TEXT;                         -- why the last one did
CREATE TABLE queue_repos (
  repo      TEXT PRIMARY KEY COLLATE NOCASE,  -- switched on for `queue run`
  path      TEXT NOT NULL,                    -- its checkout
  ready_cap INTEGER NOT NULL
);
CREATE TABLE queue_stops (
  kind TEXT PRIMARY KEY,  -- paused: `queue pause`; start: nothing can start now
  why  TEXT NOT NULL,
  at   TEXT NOT NULL
);
CREATE INDEX events_queue_failed ON events (json_extract(payload_json, '$.work_id'))
  WHERE kind = 'queue.failed';
