-- The library check (SKADI-T-0792, initiative COLLIERY-I-0693): a record of
-- each run, and of each item a run set to Missing because its file is gone.
--
-- Self-contained: two new tables, nothing else changes.

-- One row per run of the check for one kind.
CREATE TABLE library_check_runs (
    id          TEXT PRIMARY KEY NOT NULL,
    -- `movie` | `series` | `audiobook`.
    kind        TEXT NOT NULL,
    -- `sweep` (the end of a storage pass) or `manual` (the API call).
    started_by  TEXT NOT NULL,
    started_at  TIMESTAMP NOT NULL,
    finished_at TIMESTAMP NOT NULL,
    -- `done` = the check ran and made its changes; `refused` = it changed
    -- nothing, and `reason` says why.
    outcome     TEXT NOT NULL,
    reason      TEXT,
    -- Files the run read, files not found, files it could not read, and items
    -- it set to Missing.
    checked     BIGINT NOT NULL,
    gone        BIGINT NOT NULL,
    unreadable  BIGINT NOT NULL,
    cleared     BIGINT NOT NULL
);

CREATE INDEX library_check_runs_kind_idx ON library_check_runs(kind, finished_at);

-- One row per item a run set to Missing.
CREATE TABLE library_check_changes (
    id             TEXT PRIMARY KEY NOT NULL,
    run_id         TEXT NOT NULL,
    at             TIMESTAMP NOT NULL,
    kind           TEXT NOT NULL,
    -- The episode or edition. Not a foreign key, as in `library_files`.
    acquirable_ref TEXT NOT NULL,
    -- The item's name when the change was made.
    label          TEXT NOT NULL,
    old_path       TEXT NOT NULL,
    old_status     TEXT NOT NULL,
    reason         TEXT NOT NULL,
    -- The item was unmonitored as well.
    unmonitored    BOOLEAN NOT NULL
);

CREATE INDEX library_check_changes_at_idx ON library_check_changes(at);
