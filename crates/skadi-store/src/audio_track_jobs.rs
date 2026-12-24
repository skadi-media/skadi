//! The files that wait for a playable sound track (SKADI-T-0835, SKADI-A-0007).
//!
//! A film or an episode whose main sound track a phone cannot decode gets an
//! AC3 copy of that track added to its file. This module only keeps the list:
//! which files were asked for, and how each one ended. The work itself is in
//! `skadi_api::audio_track`.
//!
//! - **Asking again starts again.** A row that is `done`, `skipped` or
//!   `failed` goes back to `queued` with no failed tries: a new import put a
//!   new file at that path.
//! - **A failed try waits.** The row stays `queued` and is not due again until
//!   the wait is over. After the last try it is `failed`.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use diesel::prelude::*;
use diesel_dualdb::types::Timestamp;

use skadi_core::Result;

use crate::schema::audio_track_jobs;
use crate::{Store, db_err};

/// Where a job is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioTrackJobState {
    /// Waits for the worker, or for another try.
    Queued,
    /// The track was added.
    Done,
    /// The file does not need the track, or cannot take it.
    Skipped,
    /// Every try failed.
    Failed,
}

impl AudioTrackJobState {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Done => "done",
            Self::Skipped => "skipped",
            Self::Failed => "failed",
        }
    }

    fn parse(s: &str) -> Self {
        match s {
            "queued" => Self::Queued,
            "done" => Self::Done,
            "skipped" => Self::Skipped,
            // An unknown word must not look like work to do, or like success.
            _ => Self::Failed,
        }
    }
}

/// One file that was asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioTrackJob {
    /// The edition or the episode.
    pub acquirable_ref: String,
    /// `movie` or `series`.
    pub kind: String,
    pub state: AudioTrackJobState,
    /// How many tries failed.
    pub attempts: i32,
    /// What the last try said.
    pub message: Option<String>,
    pub queued_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[async_trait]
pub trait AudioTrackJobRepo: Send + Sync {
    /// Ask for the track on one file. `true` when the row is new or went back
    /// to `queued`; `false` when it was waiting already.
    async fn queue_audio_track_job(
        &self,
        kind: &str,
        acquirable_ref: &str,
        now: DateTime<Utc>,
    ) -> Result<bool>;

    /// The queued jobs of `kind` that may run at `now`, the oldest first: a
    /// job with a failed try is due only `retry_after` after it.
    async fn due_audio_track_jobs(
        &self,
        kind: &str,
        now: DateTime<Utc>,
        retry_after: chrono::Duration,
        limit: i64,
    ) -> Result<Vec<AudioTrackJob>>;

    /// The job ended: `done` or `skipped`, with what happened.
    async fn finish_audio_track_job(
        &self,
        acquirable_ref: &str,
        state: AudioTrackJobState,
        message: &str,
        now: DateTime<Utc>,
    ) -> Result<()>;

    /// A try failed. The job waits for the next one, or is `failed` when this
    /// was try number `max_attempts`. Returns the state it now has.
    async fn fail_audio_track_job(
        &self,
        acquirable_ref: &str,
        message: &str,
        max_attempts: i32,
        now: DateTime<Utc>,
    ) -> Result<AudioTrackJobState>;

    /// One job, if the file was ever asked for.
    async fn audio_track_job(&self, acquirable_ref: &str) -> Result<Option<AudioTrackJob>>;
}

#[derive(Queryable, Selectable, Insertable)]
#[diesel(table_name = audio_track_jobs)]
struct Row {
    acquirable_ref: String,
    kind: String,
    state: String,
    attempts: i32,
    message: Option<String>,
    queued_at: Timestamp,
    updated_at: Timestamp,
}

impl From<Row> for AudioTrackJob {
    fn from(r: Row) -> Self {
        AudioTrackJob {
            acquirable_ref: r.acquirable_ref,
            kind: r.kind,
            state: AudioTrackJobState::parse(&r.state),
            attempts: r.attempts,
            message: r.message,
            queued_at: r.queued_at.0,
            updated_at: r.updated_at.0,
        }
    }
}

#[async_trait]
impl AudioTrackJobRepo for Store {
    async fn queue_audio_track_job(
        &self,
        kind: &str,
        acquirable_ref: &str,
        now: DateTime<Utc>,
    ) -> Result<bool> {
        let (kind, aref) = (kind.to_string(), acquirable_ref.to_string());
        self.with_conn(move |conn| {
            // Read, then insert or update, in one transaction: an import and
            // an admin can ask for the same file at the same moment.
            conn.transaction(|conn| {
                let old: Option<Row> = audio_track_jobs::table
                    .find(aref.clone())
                    .select(Row::as_select())
                    .first(conn)
                    .optional()?;
                match old {
                    None => {
                        diesel::insert_into(audio_track_jobs::table)
                            .values(&Row {
                                acquirable_ref: aref,
                                kind,
                                state: AudioTrackJobState::Queued.as_str().into(),
                                attempts: 0,
                                message: None,
                                queued_at: Timestamp(now),
                                updated_at: Timestamp(now),
                            })
                            .execute(conn)?;
                        diesel::result::QueryResult::Ok(true)
                    }
                    Some(old) if old.state == AudioTrackJobState::Queued.as_str() => Ok(false),
                    Some(_) => {
                        diesel::update(audio_track_jobs::table.find(aref))
                            .set((
                                audio_track_jobs::kind.eq(kind),
                                audio_track_jobs::state.eq(AudioTrackJobState::Queued.as_str()),
                                audio_track_jobs::attempts.eq(0),
                                audio_track_jobs::message.eq(None::<String>),
                                audio_track_jobs::queued_at.eq(Timestamp(now)),
                                audio_track_jobs::updated_at.eq(Timestamp(now)),
                            ))
                            .execute(conn)?;
                        Ok(true)
                    }
                }
            })
            .map_err(db_err)
        })
        .await
    }

    async fn due_audio_track_jobs(
        &self,
        kind: &str,
        now: DateTime<Utc>,
        retry_after: chrono::Duration,
        limit: i64,
    ) -> Result<Vec<AudioTrackJob>> {
        let kind = kind.to_string();
        let before = Timestamp(now - retry_after);
        self.with_conn(move |conn| {
            let rows: Vec<Row> = audio_track_jobs::table
                .filter(audio_track_jobs::kind.eq(&kind))
                .filter(audio_track_jobs::state.eq(AudioTrackJobState::Queued.as_str()))
                .filter(
                    audio_track_jobs::attempts
                        .eq(0)
                        .or(audio_track_jobs::updated_at.le(before)),
                )
                .order(audio_track_jobs::queued_at.asc())
                .limit(limit)
                .select(Row::as_select())
                .load(conn)
                .map_err(db_err)?;
            Ok(rows.into_iter().map(AudioTrackJob::from).collect())
        })
        .await
    }

    async fn finish_audio_track_job(
        &self,
        acquirable_ref: &str,
        state: AudioTrackJobState,
        message: &str,
        now: DateTime<Utc>,
    ) -> Result<()> {
        let (aref, message) = (acquirable_ref.to_string(), message.to_string());
        self.with_conn(move |conn| {
            diesel::update(audio_track_jobs::table.find(aref))
                .set((
                    audio_track_jobs::state.eq(state.as_str()),
                    audio_track_jobs::message.eq(Some(message)),
                    audio_track_jobs::updated_at.eq(Timestamp(now)),
                ))
                .execute(conn)
                .map(|_| ())
                .map_err(db_err)
        })
        .await
    }

    async fn fail_audio_track_job(
        &self,
        acquirable_ref: &str,
        message: &str,
        max_attempts: i32,
        now: DateTime<Utc>,
    ) -> Result<AudioTrackJobState> {
        let (aref, message) = (acquirable_ref.to_string(), message.to_string());
        self.with_conn(move |conn| {
            conn.transaction(|conn| {
                let attempts: Option<i32> = audio_track_jobs::table
                    .find(aref.clone())
                    .select(audio_track_jobs::attempts)
                    .first(conn)
                    .optional()?;
                let attempts = attempts.unwrap_or(0) + 1;
                let state = if attempts >= max_attempts {
                    AudioTrackJobState::Failed
                } else {
                    AudioTrackJobState::Queued
                };
                diesel::update(audio_track_jobs::table.find(aref))
                    .set((
                        audio_track_jobs::state.eq(state.as_str()),
                        audio_track_jobs::attempts.eq(attempts),
                        audio_track_jobs::message.eq(Some(message)),
                        audio_track_jobs::updated_at.eq(Timestamp(now)),
                    ))
                    .execute(conn)?;
                diesel::result::QueryResult::Ok(state)
            })
            .map_err(db_err)
        })
        .await
    }

    async fn audio_track_job(&self, acquirable_ref: &str) -> Result<Option<AudioTrackJob>> {
        let aref = acquirable_ref.to_string();
        self.with_conn(move |conn| {
            audio_track_jobs::table
                .find(aref)
                .select(Row::as_select())
                .first(conn)
                .optional()
                .map(|r: Option<Row>| r.map(AudioTrackJob::from))
                .map_err(db_err)
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn temp_store() -> Store {
        let path = skadi_core::unique_temp_path("audio-track-jobs").with_extension("db");
        let store = Store::connect(&format!("sqlite://{}", path.display())).unwrap();
        store.run_migrations().await.unwrap();
        store
    }

    fn at(minutes: i64) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-12-24T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
            + chrono::Duration::minutes(minutes)
    }

    const DAY: chrono::Duration = chrono::Duration::hours(24);

    #[tokio::test]
    async fn a_queued_file_is_due_once_and_asking_again_changes_nothing() {
        let s = temp_store().await;
        assert!(s.queue_audio_track_job("movie", "e1", at(0)).await.unwrap());
        assert!(!s.queue_audio_track_job("movie", "e1", at(5)).await.unwrap());
        let due = s
            .due_audio_track_jobs("movie", at(6), DAY, 10)
            .await
            .unwrap();
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].acquirable_ref, "e1");
        assert_eq!(due[0].queued_at, at(0));
        assert_eq!(due[0].state, AudioTrackJobState::Queued);
    }

    #[tokio::test]
    async fn each_kind_reads_its_own_jobs_the_oldest_first() {
        let s = temp_store().await;
        s.queue_audio_track_job("movie", "late", at(9))
            .await
            .unwrap();
        s.queue_audio_track_job("movie", "early", at(1))
            .await
            .unwrap();
        s.queue_audio_track_job("series", "ep", at(0))
            .await
            .unwrap();
        let refs = |jobs: Vec<AudioTrackJob>| -> Vec<String> {
            jobs.into_iter().map(|j| j.acquirable_ref).collect()
        };
        let movies = s
            .due_audio_track_jobs("movie", at(10), DAY, 10)
            .await
            .unwrap();
        assert_eq!(refs(movies), ["early", "late"]);
        let series = s
            .due_audio_track_jobs("series", at(10), DAY, 10)
            .await
            .unwrap();
        assert_eq!(refs(series), ["ep"]);
        let one = s
            .due_audio_track_jobs("movie", at(10), DAY, 1)
            .await
            .unwrap();
        assert_eq!(refs(one), ["early"]);
    }

    #[tokio::test]
    async fn a_finished_job_is_not_due_and_a_new_import_queues_it_again() {
        let s = temp_store().await;
        s.queue_audio_track_job("movie", "e1", at(0)).await.unwrap();
        s.finish_audio_track_job("e1", AudioTrackJobState::Done, "added AC3 5.1", at(1))
            .await
            .unwrap();
        assert!(
            s.due_audio_track_jobs("movie", at(2), DAY, 10)
                .await
                .unwrap()
                .is_empty()
        );
        let job = s.audio_track_job("e1").await.unwrap().unwrap();
        assert_eq!(job.state, AudioTrackJobState::Done);
        assert_eq!(job.message.as_deref(), Some("added AC3 5.1"));

        assert!(s.queue_audio_track_job("movie", "e1", at(3)).await.unwrap());
        let job = s.audio_track_job("e1").await.unwrap().unwrap();
        assert_eq!(job.state, AudioTrackJobState::Queued);
        assert_eq!(job.message, None);
        assert_eq!(job.queued_at, at(3));
    }

    #[tokio::test]
    async fn a_failed_try_waits_and_the_last_one_is_final() {
        let s = temp_store().await;
        s.queue_audio_track_job("movie", "e1", at(0)).await.unwrap();
        let state = s
            .fail_audio_track_job("e1", "ffmpeg failed", 2, at(1))
            .await
            .unwrap();
        assert_eq!(state, AudioTrackJobState::Queued);
        // Not due before the wait is over.
        assert!(
            s.due_audio_track_jobs("movie", at(60), DAY, 10)
                .await
                .unwrap()
                .is_empty()
        );
        let due = s
            .due_audio_track_jobs("movie", at(1) + DAY, DAY, 10)
            .await
            .unwrap();
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].attempts, 1);

        let state = s
            .fail_audio_track_job("e1", "ffmpeg failed again", 2, at(1) + DAY)
            .await
            .unwrap();
        assert_eq!(state, AudioTrackJobState::Failed);
        assert!(
            s.due_audio_track_jobs("movie", at(1) + DAY + DAY, DAY, 10)
                .await
                .unwrap()
                .is_empty()
        );
        let job = s.audio_track_job("e1").await.unwrap().unwrap();
        assert_eq!(job.attempts, 2);
        assert_eq!(job.message.as_deref(), Some("ffmpeg failed again"));

        // Asking again gives it its tries back.
        assert!(
            s.queue_audio_track_job("movie", "e1", at(9000))
                .await
                .unwrap()
        );
        assert_eq!(s.audio_track_job("e1").await.unwrap().unwrap().attempts, 0);
    }
}
