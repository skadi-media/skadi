-- What the browser stream found out about a video file (SKADI-T-0840).
--
-- The stream needs the file's length, its audio tracks and where its
-- keyframes are before it can list a segment. Finding the keyframes can take
-- one seek for each six seconds of video, many seconds on a network share, so
-- the answer is kept and a file is slow at most once.
--
-- A cache: losing a row costs one probe. Keyed by path, in the shared store,
-- because films and episodes are in other crates' schemas.
CREATE TABLE stream_probes (
    path        TEXT PRIMARY KEY NOT NULL,
    -- The file as it was when probed. A row whose size or time differs from
    -- the file's is not used, and the next probe replaces it.
    size_bytes  BIGINT NOT NULL,
    mtime_ms    BIGINT NOT NULL,
    -- The result, as the stream service writes it.
    probe       JSON NOT NULL
);
