-- A download that makes no progress is set aside (SKADI-T-0789): its slot goes
-- to the next download of its type, and it comes back at the end of its type's
-- queue after a wait that doubles each time.
--
-- `set_aside_count`: set-asides in a row without progress; it starts again
-- from 1 when a try made progress. `retry_after`: when a `set_aside` row goes
-- back in the queue; NULL otherwise. `queued_at`: when the row last entered
-- the queue, the claim order after `priority` (a row back from a set-aside
-- goes behind the rows already waiting). Rows from before take their creation
-- time, so the claim order of the rows already queued does not change.
ALTER TABLE downloads ADD COLUMN set_aside_count INTEGER NOT NULL DEFAULT 0;
ALTER TABLE downloads ADD COLUMN retry_after TIMESTAMP;
ALTER TABLE downloads ADD COLUMN queued_at TIMESTAMP;
UPDATE downloads SET queued_at = created_at;
