CREATE TABLE playback_progress (member_id TEXT NOT NULL, item_key TEXT NOT NULL, kind TEXT NOT NULL, parent_id TEXT NOT NULL, item_id TEXT NOT NULL, position_ms BIGINT NOT NULL, duration_ms BIGINT NOT NULL, finished BOOLEAN NOT NULL, hidden BOOLEAN NOT NULL, played_at TIMESTAMPTZ NOT NULL, title TEXT NOT NULL, subtitle TEXT, poster_url TEXT, season INTEGER, number INTEGER, PRIMARY KEY (member_id, item_key));

CREATE INDEX playback_progress_member_idx ON playback_progress(member_id,played_at);
