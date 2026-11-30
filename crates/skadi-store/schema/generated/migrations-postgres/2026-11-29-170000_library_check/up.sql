CREATE TABLE library_check_runs (id TEXT PRIMARY KEY NOT NULL, kind TEXT NOT NULL, started_by TEXT NOT NULL, started_at TIMESTAMPTZ NOT NULL, finished_at TIMESTAMPTZ NOT NULL, outcome TEXT NOT NULL, reason TEXT, checked BIGINT NOT NULL, gone BIGINT NOT NULL, unreadable BIGINT NOT NULL, cleared BIGINT NOT NULL);

CREATE INDEX library_check_runs_kind_idx ON library_check_runs(kind,finished_at);

CREATE TABLE library_check_changes (id TEXT PRIMARY KEY NOT NULL, run_id TEXT NOT NULL, at TIMESTAMPTZ NOT NULL, kind TEXT NOT NULL, acquirable_ref TEXT NOT NULL, label TEXT NOT NULL, old_path TEXT NOT NULL, old_status TEXT NOT NULL, reason TEXT NOT NULL, unmonitored BOOLEAN NOT NULL);

CREATE INDEX library_check_changes_at_idx ON library_check_changes(at);
