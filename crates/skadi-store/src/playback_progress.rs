//! Playback progress per household member (SKADI-T-0813, SKADI-A-0006).
//!
//! Where a member is in a film or an episode, and whether they finished it.
//! Each client reports as it plays and reads the member's rows for its Home
//! and for resume, so a film started on the phone goes on in the browser.
//!
//! Three rules, each a decision of SKADI-A-0006:
//! - **The most recent play wins.** A report carries when it was played. Of
//!   two reports for one item, the later play is kept, whichever arrives
//!   first: a phone that was offline uploads an old place and does not undo a
//!   newer one, and a rewatch from the start does replace a later place.
//! - **A removal is a row.** "Remove from Home" hides the row and stamps it.
//!   An older report from another device then does not put the item back; a
//!   newer play does.
//! - **A member's rows go with the member.**
//!
//! In the shared store, like [`crate::history`]: the row names its film or
//! episode by an opaque key, because the referent is in another crate's
//! schema. Audiobooks are not here (SKADI-A-0005, SKADI-T-0748).

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use diesel::prelude::*;
use diesel_dualdb::types::Timestamp;

use skadi_core::Result;

use crate::schema::playback_progress;
use crate::{Store, db_err};

/// One member's place in one film or episode.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlaybackProgress {
    pub member_id: String,
    /// `movie:<movie id>:<edition id>` or `episode:<series id>:<episode id>`.
    pub item_key: String,
    /// `movie` or `episode`.
    pub kind: String,
    /// The movie id, or the series id.
    pub parent_id: String,
    /// The edition id, or the episode id.
    pub item_id: String,
    pub position_ms: i64,
    pub duration_ms: i64,
    pub finished: bool,
    /// Taken off Home by the member.
    pub hidden: bool,
    /// When it was played, as the device says.
    pub played_at: DateTime<Utc>,
    pub title: String,
    pub subtitle: Option<String>,
    pub poster_url: Option<String>,
    pub season: Option<i32>,
    pub number: Option<i32>,
}

/// Reads and writes of playback progress.
#[async_trait]
pub trait PlaybackProgressRepo: Send + Sync {
    /// Take a report. It is kept when the member has no row for the item, or
    /// when its play is not older than the row's. Returns the row as it is
    /// after the call: the report, or the newer row that stays.
    ///
    /// A report that is kept shows the item on Home again (`hidden` is what
    /// the report says, which a client sends as false).
    async fn report_progress(&self, report: &PlaybackProgress) -> Result<PlaybackProgress>;

    /// The member's rows, the latest play first. Hidden rows are in the list:
    /// a client needs them to know not to show its own copy.
    async fn progress_for(&self, member_id: &str) -> Result<Vec<PlaybackProgress>>;

    /// Take the item off the member's Home, as of `at`. Returns whether the
    /// member had a row for it. A row with a play later than `at` stays as it
    /// is: the removal is older than what it would remove.
    async fn hide_progress(
        &self,
        member_id: &str,
        item_key: &str,
        at: DateTime<Utc>,
    ) -> Result<bool>;

    /// Delete every row of a member (the member was deleted). Returns how
    /// many.
    async fn delete_progress_for(&self, member_id: &str) -> Result<usize>;
}

// A report with no subtitle or poster must clear the last one, not keep it:
// the default changeset skips `None` fields.
#[derive(Queryable, Selectable, Insertable, AsChangeset)]
#[diesel(table_name = playback_progress)]
#[diesel(treat_none_as_null = true)]
struct Row {
    member_id: String,
    item_key: String,
    kind: String,
    parent_id: String,
    item_id: String,
    position_ms: i64,
    duration_ms: i64,
    finished: bool,
    hidden: bool,
    played_at: Timestamp,
    title: String,
    subtitle: Option<String>,
    poster_url: Option<String>,
    season: Option<i32>,
    number: Option<i32>,
}

impl From<Row> for PlaybackProgress {
    fn from(r: Row) -> Self {
        PlaybackProgress {
            member_id: r.member_id,
            item_key: r.item_key,
            kind: r.kind,
            parent_id: r.parent_id,
            item_id: r.item_id,
            position_ms: r.position_ms,
            duration_ms: r.duration_ms,
            finished: r.finished,
            hidden: r.hidden,
            played_at: r.played_at.0,
            title: r.title,
            subtitle: r.subtitle,
            poster_url: r.poster_url,
            season: r.season,
            number: r.number,
        }
    }
}

impl From<&PlaybackProgress> for Row {
    fn from(p: &PlaybackProgress) -> Self {
        Row {
            member_id: p.member_id.clone(),
            item_key: p.item_key.clone(),
            kind: p.kind.clone(),
            parent_id: p.parent_id.clone(),
            item_id: p.item_id.clone(),
            position_ms: p.position_ms,
            duration_ms: p.duration_ms,
            finished: p.finished,
            hidden: p.hidden,
            played_at: Timestamp(p.played_at),
            title: p.title.clone(),
            subtitle: p.subtitle.clone(),
            poster_url: p.poster_url.clone(),
            season: p.season,
            number: p.number,
        }
    }
}

#[async_trait]
impl PlaybackProgressRepo for Store {
    async fn report_progress(&self, report: &PlaybackProgress) -> Result<PlaybackProgress> {
        let new = Row::from(report);
        self.with_conn(move |conn| {
            // Read, then insert or update, in one transaction: two devices
            // can report the same item at the same moment.
            conn.transaction(|conn| {
                let key = (new.member_id.clone(), new.item_key.clone());
                let old: Option<Row> = playback_progress::table
                    .find(key.clone())
                    .select(Row::as_select())
                    .first(conn)
                    .optional()?;
                match old {
                    None => {
                        diesel::insert_into(playback_progress::table)
                            .values(&new)
                            .execute(conn)?;
                        diesel::result::QueryResult::Ok(new)
                    }
                    // The row's play is later: it stays.
                    Some(old) if old.played_at.0 > new.played_at.0 => Ok(old),
                    Some(_) => {
                        diesel::update(playback_progress::table.find(key))
                            .set(&new)
                            .execute(conn)?;
                        Ok(new)
                    }
                }
            })
            .map(PlaybackProgress::from)
            .map_err(db_err)
        })
        .await
    }

    async fn progress_for(&self, member_id: &str) -> Result<Vec<PlaybackProgress>> {
        let member = member_id.to_string();
        self.with_conn(move |conn| {
            let rows: Vec<Row> = playback_progress::table
                .filter(playback_progress::member_id.eq(&member))
                .order(playback_progress::played_at.desc())
                .select(Row::as_select())
                .load(conn)
                .map_err(db_err)?;
            Ok(rows.into_iter().map(PlaybackProgress::from).collect())
        })
        .await
    }

    async fn hide_progress(
        &self,
        member_id: &str,
        item_key: &str,
        at: DateTime<Utc>,
    ) -> Result<bool> {
        let key = (member_id.to_string(), item_key.to_string());
        self.with_conn(move |conn| {
            conn.transaction(|conn| {
                let old: Option<Row> = playback_progress::table
                    .find(key.clone())
                    .select(Row::as_select())
                    .first(conn)
                    .optional()?;
                let Some(old) = old else {
                    return diesel::result::QueryResult::Ok(false);
                };
                if old.played_at.0 <= at {
                    diesel::update(playback_progress::table.find(key))
                        .set((
                            playback_progress::hidden.eq(true),
                            playback_progress::played_at.eq(Timestamp(at)),
                        ))
                        .execute(conn)?;
                }
                Ok(true)
            })
            .map_err(db_err)
        })
        .await
    }

    async fn delete_progress_for(&self, member_id: &str) -> Result<usize> {
        let member = member_id.to_string();
        self.with_conn(move |conn| {
            diesel::delete(
                playback_progress::table.filter(playback_progress::member_id.eq(&member)),
            )
            .execute(conn)
            .map_err(db_err)
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn temp_store() -> Store {
        let path = skadi_core::unique_temp_path("progress").with_extension("db");
        let store = Store::connect(&format!("sqlite://{}", path.display())).unwrap();
        store.run_migrations().await.unwrap();
        store
    }

    fn at(minutes: i64) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-12-01T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
            + chrono::Duration::minutes(minutes)
    }

    fn film(member: &str, position_ms: i64, played: DateTime<Utc>) -> PlaybackProgress {
        PlaybackProgress {
            member_id: member.into(),
            item_key: "movie:m1:e1".into(),
            kind: "movie".into(),
            parent_id: "m1".into(),
            item_id: "e1".into(),
            position_ms,
            duration_ms: 6_000_000,
            finished: false,
            hidden: false,
            played_at: played,
            title: "Amber Tide".into(),
            subtitle: None,
            poster_url: Some("http://example.test/p.jpg".into()),
            season: None,
            number: None,
        }
    }

    #[tokio::test]
    async fn a_report_is_kept_and_read_back() {
        let store = temp_store().await;
        assert!(store.progress_for("robin").await.unwrap().is_empty());
        let kept = store
            .report_progress(&film("robin", 60_000, at(0)))
            .await
            .unwrap();
        assert_eq!(kept, film("robin", 60_000, at(0)));
        assert_eq!(store.progress_for("robin").await.unwrap(), vec![kept]);
    }

    #[tokio::test]
    async fn the_most_recent_play_wins_whichever_arrives_first() {
        let store = temp_store().await;
        store
            .report_progress(&film("robin", 600_000, at(10)))
            .await
            .unwrap();
        // An older play arrives late (a phone that was offline): the row stays,
        // and the call says so.
        let kept = store
            .report_progress(&film("robin", 90_000, at(5)))
            .await
            .unwrap();
        assert_eq!(kept.position_ms, 600_000);
        assert_eq!(
            store.progress_for("robin").await.unwrap()[0].position_ms,
            600_000
        );
        // A later play at an earlier place (a rewatch) replaces it.
        let kept = store
            .report_progress(&film("robin", 30_000, at(20)))
            .await
            .unwrap();
        assert_eq!(kept.position_ms, 30_000);
        let rows = store.progress_for("robin").await.unwrap();
        assert_eq!(rows.len(), 1, "one row per item");
        assert_eq!((rows[0].position_ms, rows[0].played_at), (30_000, at(20)));
        // The same play again (a retry) is taken.
        let mut again = film("robin", 30_000, at(20));
        again.finished = true;
        assert!(store.report_progress(&again).await.unwrap().finished);
    }

    #[tokio::test]
    async fn a_member_never_sees_the_rows_of_another() {
        let store = temp_store().await;
        store
            .report_progress(&film("robin", 60_000, at(0)))
            .await
            .unwrap();
        store
            .report_progress(&film("sam", 120_000, at(1)))
            .await
            .unwrap();
        let robin = store.progress_for("robin").await.unwrap();
        assert_eq!(robin.len(), 1);
        assert_eq!(robin[0].position_ms, 60_000);
        assert_eq!(
            store.progress_for("sam").await.unwrap()[0].position_ms,
            120_000
        );
        assert!(store.progress_for("jamie").await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_removal_holds_against_an_older_report_and_not_a_newer_play() {
        let store = temp_store().await;
        store
            .report_progress(&film("robin", 60_000, at(0)))
            .await
            .unwrap();
        assert!(
            store
                .hide_progress("robin", "movie:m1:e1", at(10))
                .await
                .unwrap()
        );
        assert!(store.progress_for("robin").await.unwrap()[0].hidden);
        // Another device uploads the place it held from before the removal.
        let kept = store
            .report_progress(&film("robin", 90_000, at(5)))
            .await
            .unwrap();
        assert!(kept.hidden, "the removal is the later event");
        // The member plays it again: it is back.
        let kept = store
            .report_progress(&film("robin", 5_000, at(30)))
            .await
            .unwrap();
        assert!(!kept.hidden);
        // A removal older than the last play changes nothing.
        assert!(
            store
                .hide_progress("robin", "movie:m1:e1", at(20))
                .await
                .unwrap()
        );
        assert!(!store.progress_for("robin").await.unwrap()[0].hidden);
        // No row: nothing to remove.
        assert!(
            !store
                .hide_progress("robin", "movie:nope:x", at(40))
                .await
                .unwrap()
        );
        assert!(
            !store
                .hide_progress("sam", "movie:m1:e1", at(40))
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn the_list_is_the_latest_play_first() {
        let store = temp_store().await;
        let mut episode = film("robin", 1_000, at(7));
        episode.item_key = "episode:s1:ep3".into();
        episode.kind = "episode".into();
        episode.subtitle = Some("S01E03 · The Ferry".into());
        episode.season = Some(1);
        episode.number = Some(3);
        store
            .report_progress(&film("robin", 60_000, at(0)))
            .await
            .unwrap();
        store.report_progress(&episode).await.unwrap();
        let rows = store.progress_for("robin").await.unwrap();
        assert_eq!(
            rows.iter().map(|r| r.item_key.as_str()).collect::<Vec<_>>(),
            vec!["episode:s1:ep3", "movie:m1:e1"]
        );
        assert_eq!((rows[0].season, rows[0].number), (Some(1), Some(3)));
    }

    #[tokio::test]
    async fn a_report_without_a_poster_clears_the_last_one() {
        let store = temp_store().await;
        store
            .report_progress(&film("robin", 60_000, at(0)))
            .await
            .unwrap();
        let mut bare = film("robin", 70_000, at(1));
        bare.poster_url = None;
        store.report_progress(&bare).await.unwrap();
        assert_eq!(
            store.progress_for("robin").await.unwrap()[0].poster_url,
            None
        );
    }

    #[tokio::test]
    async fn deleting_a_member_deletes_their_rows_only() {
        let store = temp_store().await;
        store
            .report_progress(&film("robin", 60_000, at(0)))
            .await
            .unwrap();
        store
            .report_progress(&film("sam", 60_000, at(0)))
            .await
            .unwrap();
        assert_eq!(store.delete_progress_for("robin").await.unwrap(), 1);
        assert!(store.progress_for("robin").await.unwrap().is_empty());
        assert_eq!(store.progress_for("sam").await.unwrap().len(), 1);
        assert_eq!(store.delete_progress_for("robin").await.unwrap(), 0);
    }
}
