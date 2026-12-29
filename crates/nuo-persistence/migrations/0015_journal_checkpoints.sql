-- The migration ledger is the writer compatibility gate for this instance.
-- Older writers would treat usage frames as torn tails and skip checkpoints
-- containing workspace effects. The catalog itself needs no new columns.
SELECT 1;
