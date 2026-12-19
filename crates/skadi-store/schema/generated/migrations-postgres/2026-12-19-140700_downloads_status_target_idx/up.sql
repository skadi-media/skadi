CREATE INDEX downloads_status_idx ON downloads(status);

CREATE INDEX downloads_target_idx ON downloads(target_kind,target_ref);
