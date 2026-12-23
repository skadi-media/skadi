-- Playback progress per household member (SKADI-T-0813, SKADI-A-0006).
--
-- Where a member is in a film or an episode, and whether they finished it,
-- so "pick up where you left off" works on every device. Before this the
-- place lived only on the device that played: Android's `VideoProgress`, and
-- the browser's localStorage.
--
-- In the shared store, like `history` and `item_tags`: the row names its film
-- or episode by an opaque key, not a foreign key, because the referent is in
-- another crate's schema. Audiobooks are not here: their place stays on the
-- device (SKADI-A-0005, SKADI-T-0748).
CREATE TABLE playback_progress (
    -- The household member's id. In open mode there are no members: every
    -- caller is the one operator, so there is one shared list.
    member_id   TEXT NOT NULL,
    -- `movie:<movie id>:<edition id>` or `episode:<series id>:<episode id>`:
    -- the key the web and the Android players already keep a place under.
    item_key    TEXT NOT NULL,
    -- `movie` or `episode`.
    kind        TEXT NOT NULL,
    -- The movie id, or the series id.
    parent_id   TEXT NOT NULL,
    -- The edition id, or the episode id.
    item_id     TEXT NOT NULL,
    position_ms BIGINT NOT NULL,
    duration_ms BIGINT NOT NULL,
    -- Played to the end. Kept, not deleted: the next episode is found from it.
    finished    BOOLEAN NOT NULL,
    -- Taken off Home by the member. Kept as a row, so an older report from
    -- another device does not put the item back; a newer play does.
    hidden      BOOLEAN NOT NULL,
    -- When it was played, as the device says. Of two reports for one item the
    -- later play wins, whichever arrives first.
    played_at   TIMESTAMP NOT NULL,
    -- What a Home card shows, as the device that played had it: the film or
    -- the show, the episode ("S01E03 · Title"), its poster.
    title       TEXT NOT NULL,
    subtitle    TEXT,
    poster_url  TEXT,
    -- Episodes only: where it is in the show, to find the one after it.
    season      INTEGER,
    number      INTEGER,
    PRIMARY KEY (member_id, item_key)
);

-- A member's Home: their rows, the latest play first.
CREATE INDEX playback_progress_member_idx ON playback_progress(member_id, played_at);
