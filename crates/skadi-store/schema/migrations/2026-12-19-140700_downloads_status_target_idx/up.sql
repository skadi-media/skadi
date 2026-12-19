-- Index the two shapes of read on `downloads` (SKADI-T-0807).
--
-- The table had only its primary key, so each read below was a full scan, and
-- the table keeps every finished row: on the live stack it held 11,754 rows on
-- 2026-12-19, 89% of them `removed`.
--
-- `downloads_status_idx`: the reads by status. The worker's list of the rows it
-- may hold (`status IN WORKER_HELD`, SKADI-T-0806), the claim and queue reads
-- (`status = 'queued'`), the active slots, the set-aside, remove and error
-- reads. Each filters on status alone, so status alone is the key.
--
-- `downloads_target_idx`: the per-item lookups, `live_download_for`
-- (SKADI-T-0795) and `unimported_downloads_for` (SKADI-T-0804). Both filter
-- `target_kind = ? AND target_ref = ?` and then on status; an item has few
-- rows, so the pair is enough, and the status filter runs on those rows.
--
-- The table is small, so a plain CREATE INDEX is fine (no CONCURRENTLY).
CREATE INDEX downloads_status_idx ON downloads(status);
CREATE INDEX downloads_target_idx ON downloads(target_kind, target_ref);
