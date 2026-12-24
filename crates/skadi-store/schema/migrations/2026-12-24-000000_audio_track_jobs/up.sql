-- The files that wait for a playable sound track (SKADI-T-0835, SKADI-A-0007).
--
-- A film or an episode whose main sound track a phone cannot decode (DTS,
-- TrueHD) gets an AC3 copy of that track added to its file. One row per file
-- that an import or an admin asked for: the worker takes the queued rows, one
-- file at a time, and writes here how each one ended.
--
-- In the shared store, like `history`: the row names its edition or episode
-- by its acquirable ref, because the referent is in another crate's schema.
CREATE TABLE audio_track_jobs (
    -- The edition or the episode.
    acquirable_ref TEXT PRIMARY KEY NOT NULL,
    -- `movie` or `series`.
    kind        TEXT NOT NULL,
    -- `queued` (waits, or waits for another try), `done` (the track was
    -- added), `skipped` (the file does not need it, or cannot take it) or
    -- `failed` (every try failed).
    state       TEXT NOT NULL,
    -- How many tries failed.
    attempts    INTEGER NOT NULL,
    -- What the last try said: what was added, why it was skipped, the error.
    message     TEXT,
    queued_at   TIMESTAMP NOT NULL,
    -- The last change. A failed try waits from here before the next one.
    updated_at  TIMESTAMP NOT NULL
);

-- The worker's read: the queued rows of one kind, the oldest first.
CREATE INDEX audio_track_jobs_state_idx ON audio_track_jobs(kind, state, queued_at);
