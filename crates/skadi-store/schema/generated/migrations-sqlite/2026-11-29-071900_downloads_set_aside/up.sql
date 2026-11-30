ALTER TABLE downloads ADD COLUMN set_aside_count INTEGER NOT NULL DEFAULT 0;

ALTER TABLE downloads ADD COLUMN retry_after TEXT;

ALTER TABLE downloads ADD COLUMN queued_at TEXT;

UPDATE downloads SET queued_at = created_at;
