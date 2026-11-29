-- Ledger v7. No schema change: the bump only makes a v6 binary refuse the
-- file, so it never meets an `escape.recorded` it cannot read (#276), as
-- v5 did for `backlog.prioritised`.
SELECT 1;
