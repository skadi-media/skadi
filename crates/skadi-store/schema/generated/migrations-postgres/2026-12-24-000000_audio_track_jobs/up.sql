CREATE TABLE audio_track_jobs (acquirable_ref TEXT PRIMARY KEY NOT NULL, kind TEXT NOT NULL, state TEXT NOT NULL, attempts INTEGER NOT NULL, message TEXT, queued_at TIMESTAMPTZ NOT NULL, updated_at TIMESTAMPTZ NOT NULL);

CREATE INDEX audio_track_jobs_state_idx ON audio_track_jobs(kind,state,queued_at);
