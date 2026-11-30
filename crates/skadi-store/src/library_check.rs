//! The record of the library check (SKADI-T-0792, initiative COLLIERY-I-0693).
//!
//! The check compares the rows that name a library file with the disk. This
//! module only stores what it did: one row per run of one kind, and one row
//! per item a run set to Missing because its file is gone. The check itself is
//! in `skadi_library_scan::check`.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use diesel::prelude::*;
use diesel_dualdb::types::Timestamp;

use skadi_core::Result;

use crate::schema::{library_check_changes, library_check_runs};
use crate::{Store, db_err};

/// How a run of the check ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LibraryCheckOutcome {
    /// The check ran and made its changes (none, maybe).
    Done,
    /// The check changed nothing; the run's `reason` says why.
    Refused,
}

impl LibraryCheckOutcome {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            LibraryCheckOutcome::Done => "done",
            LibraryCheckOutcome::Refused => "refused",
        }
    }

    fn parse(s: &str) -> Self {
        // An unknown word reads as refused: it must not look like a clean run.
        if s == "done" {
            LibraryCheckOutcome::Done
        } else {
            LibraryCheckOutcome::Refused
        }
    }
}

/// One run of the check for one kind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LibraryCheckRun {
    pub id: String,
    /// `movie` | `series` | `audiobook`.
    pub kind: String,
    /// `sweep` (the end of a storage pass) or `manual` (the API call).
    pub started_by: String,
    pub started_at: DateTime<Utc>,
    pub finished_at: DateTime<Utc>,
    pub outcome: LibraryCheckOutcome,
    /// Why a run changed nothing. `None` for a run that is done.
    pub reason: Option<String>,
    /// Files read, files not found, files that could not be read.
    pub checked: i64,
    pub gone: i64,
    pub unreadable: i64,
    /// Items set to Missing.
    pub cleared: i64,
}

/// One item a run set to Missing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LibraryCheckChange {
    pub id: String,
    pub run_id: String,
    pub at: DateTime<Utc>,
    pub kind: String,
    /// The episode or edition.
    pub acquirable_ref: String,
    /// The item's name when the change was made.
    pub label: String,
    pub old_path: String,
    /// The status the row had before, e.g. `Imported`.
    pub old_status: String,
    pub reason: String,
    /// The item was unmonitored as well.
    pub unmonitored: bool,
}

/// The record of the library check.
#[async_trait]
pub trait LibraryCheckRepo: Send + Sync {
    /// Write one run.
    async fn record_library_check_run(&self, run: &LibraryCheckRun) -> Result<()>;

    /// Write one change.
    async fn record_library_check_change(&self, change: &LibraryCheckChange) -> Result<()>;

    /// The newest run of each kind, in kind order.
    async fn last_library_check_runs(&self) -> Result<Vec<LibraryCheckRun>>;

    /// The changes, newest first, and how many there are in all.
    async fn list_library_check_changes(
        &self,
        limit: i64,
        offset: i64,
    ) -> Result<(Vec<LibraryCheckChange>, i64)>;
}

#[derive(Queryable, Selectable, Insertable)]
#[diesel(table_name = library_check_runs)]
struct RunRow {
    id: String,
    kind: String,
    started_by: String,
    started_at: Timestamp,
    finished_at: Timestamp,
    outcome: String,
    reason: Option<String>,
    checked: i64,
    gone: i64,
    unreadable: i64,
    cleared: i64,
}

impl From<RunRow> for LibraryCheckRun {
    fn from(r: RunRow) -> Self {
        Self {
            id: r.id,
            kind: r.kind,
            started_by: r.started_by,
            started_at: r.started_at.0,
            finished_at: r.finished_at.0,
            outcome: LibraryCheckOutcome::parse(&r.outcome),
            reason: r.reason,
            checked: r.checked,
            gone: r.gone,
            unreadable: r.unreadable,
            cleared: r.cleared,
        }
    }
}

#[derive(Queryable, Selectable, Insertable)]
#[diesel(table_name = library_check_changes)]
struct ChangeRow {
    id: String,
    run_id: String,
    at: Timestamp,
    kind: String,
    acquirable_ref: String,
    label: String,
    old_path: String,
    old_status: String,
    reason: String,
    unmonitored: bool,
}

impl From<ChangeRow> for LibraryCheckChange {
    fn from(r: ChangeRow) -> Self {
        Self {
            id: r.id,
            run_id: r.run_id,
            at: r.at.0,
            kind: r.kind,
            acquirable_ref: r.acquirable_ref,
            label: r.label,
            old_path: r.old_path,
            old_status: r.old_status,
            reason: r.reason,
            unmonitored: r.unmonitored,
        }
    }
}

#[async_trait]
impl LibraryCheckRepo for Store {
    async fn record_library_check_run(&self, run: &LibraryCheckRun) -> Result<()> {
        let row = RunRow {
            id: run.id.clone(),
            kind: run.kind.clone(),
            started_by: run.started_by.clone(),
            started_at: Timestamp(run.started_at),
            finished_at: Timestamp(run.finished_at),
            outcome: run.outcome.as_str().to_string(),
            reason: run.reason.clone(),
            checked: run.checked,
            gone: run.gone,
            unreadable: run.unreadable,
            cleared: run.cleared,
        };
        self.with_conn(move |conn| {
            diesel::insert_into(library_check_runs::table)
                .values(row)
                .execute(conn)
                .map_err(db_err)?;
            Ok(())
        })
        .await
    }

    async fn record_library_check_change(&self, change: &LibraryCheckChange) -> Result<()> {
        let row = ChangeRow {
            id: change.id.clone(),
            run_id: change.run_id.clone(),
            at: Timestamp(change.at),
            kind: change.kind.clone(),
            acquirable_ref: change.acquirable_ref.clone(),
            label: change.label.clone(),
            old_path: change.old_path.clone(),
            old_status: change.old_status.clone(),
            reason: change.reason.clone(),
            unmonitored: change.unmonitored,
        };
        self.with_conn(move |conn| {
            diesel::insert_into(library_check_changes::table)
                .values(row)
                .execute(conn)
                .map_err(db_err)?;
            Ok(())
        })
        .await
    }

    async fn last_library_check_runs(&self) -> Result<Vec<LibraryCheckRun>> {
        self.with_conn(move |conn| {
            let kinds: Vec<String> = library_check_runs::table
                .select(library_check_runs::kind)
                .distinct()
                .order(library_check_runs::kind.asc())
                .load(conn)
                .map_err(db_err)?;
            let mut out = Vec::with_capacity(kinds.len());
            for kind in kinds {
                let row: Option<RunRow> = library_check_runs::table
                    .filter(library_check_runs::kind.eq(&kind))
                    .order((
                        library_check_runs::finished_at.desc(),
                        library_check_runs::id.desc(),
                    ))
                    .select(RunRow::as_select())
                    .first(conn)
                    .optional()
                    .map_err(db_err)?;
                out.extend(row.map(LibraryCheckRun::from));
            }
            Ok(out)
        })
        .await
    }

    async fn list_library_check_changes(
        &self,
        limit: i64,
        offset: i64,
    ) -> Result<(Vec<LibraryCheckChange>, i64)> {
        self.with_conn(move |conn| {
            let total: i64 = library_check_changes::table
                .count()
                .get_result(conn)
                .map_err(db_err)?;
            let rows: Vec<ChangeRow> = library_check_changes::table
                .order((
                    library_check_changes::at.desc(),
                    library_check_changes::id.desc(),
                ))
                .limit(limit)
                .offset(offset)
                .select(ChangeRow::as_select())
                .load(conn)
                .map_err(db_err)?;
            Ok((
                rows.into_iter().map(LibraryCheckChange::from).collect(),
                total,
            ))
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn t(s: i64) -> DateTime<Utc> {
        Utc.timestamp_opt(1_700_000_000 + s, 0).unwrap()
    }

    fn run(id: &str, kind: &str, at: i64, outcome: LibraryCheckOutcome) -> LibraryCheckRun {
        LibraryCheckRun {
            id: id.into(),
            kind: kind.into(),
            started_by: "sweep".into(),
            started_at: t(at),
            finished_at: t(at + 1),
            outcome,
            reason: (outcome == LibraryCheckOutcome::Refused).then(|| "no answer".into()),
            checked: 10,
            gone: 1,
            unreadable: 0,
            cleared: 1,
        }
    }

    async fn store() -> Store {
        let path = skadi_core::unique_temp_path("library-check").with_extension("db");
        let store = Store::connect(&format!("sqlite://{}", path.display())).unwrap();
        store.run_migrations().await.unwrap();
        store
    }

    #[tokio::test]
    async fn the_newest_run_of_each_kind_is_read_back() {
        let store = store().await;
        assert!(store.last_library_check_runs().await.unwrap().is_empty());
        for r in [
            run("a", "series", 1, LibraryCheckOutcome::Done),
            run("b", "series", 5, LibraryCheckOutcome::Refused),
            run("c", "movie", 3, LibraryCheckOutcome::Done),
        ] {
            store.record_library_check_run(&r).await.unwrap();
        }
        let last = store.last_library_check_runs().await.unwrap();
        assert_eq!(last.len(), 2);
        assert_eq!((last[0].kind.as_str(), last[0].id.as_str()), ("movie", "c"));
        assert_eq!(last[1], run("b", "series", 5, LibraryCheckOutcome::Refused));
    }

    #[tokio::test]
    async fn changes_are_listed_newest_first_with_a_total() {
        let store = store().await;
        for (id, at) in [("x", 1), ("y", 3), ("z", 2)] {
            store
                .record_library_check_change(&LibraryCheckChange {
                    id: id.into(),
                    run_id: "r".into(),
                    at: t(at),
                    kind: "series".into(),
                    acquirable_ref: format!("ep-{id}"),
                    label: "Show S01E01".into(),
                    old_path: "/library/tv/a.mkv".into(),
                    old_status: "Imported".into(),
                    reason: "file not found".into(),
                    unmonitored: true,
                })
                .await
                .unwrap();
        }
        let (rows, total) = store.list_library_check_changes(2, 0).await.unwrap();
        assert_eq!(total, 3);
        let ids: Vec<&str> = rows.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["y", "z"]);
        assert!(rows[0].unmonitored);
    }
}
