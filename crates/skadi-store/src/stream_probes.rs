//! What the browser stream found out about a video file (SKADI-T-0840).
//!
//! A cache in front of `ffprobe`: the stream service asks here first, and
//! writes here what a probe found. A row counts only for the file as it was:
//! its size and modification time are part of the question.
//!
//! The result is opaque here (JSON the stream service writes and reads), so
//! this crate does not need to know what a stream is.

use async_trait::async_trait;
use diesel::prelude::*;
use diesel_dualdb::types::Json;

use skadi_core::Result;

use crate::schema::stream_probes;
use crate::{Store, db_err};

/// A file as it was when it was probed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamProbeKey {
    pub path: String,
    pub size_bytes: i64,
    /// Modification time, milliseconds since 1970.
    pub mtime_ms: i64,
}

/// Reads and writes of saved stream probes.
#[async_trait]
pub trait StreamProbeRepo: Send + Sync {
    /// The saved result for this file, or `None` when there is none or the
    /// file has changed since.
    async fn stream_probe(&self, key: &StreamProbeKey) -> Result<Option<serde_json::Value>>;

    /// Save a result, in place of any earlier one for the path.
    async fn save_stream_probe(
        &self,
        key: &StreamProbeKey,
        probe: &serde_json::Value,
    ) -> Result<()>;
}

#[derive(Insertable)]
#[diesel(table_name = stream_probes)]
struct Row {
    path: String,
    size_bytes: i64,
    mtime_ms: i64,
    probe: Json<serde_json::Value>,
}

#[async_trait]
impl StreamProbeRepo for Store {
    async fn stream_probe(&self, key: &StreamProbeKey) -> Result<Option<serde_json::Value>> {
        let key = key.clone();
        self.with_conn(move |conn| {
            let found: Option<Json<serde_json::Value>> = stream_probes::table
                .find(&key.path)
                .filter(stream_probes::size_bytes.eq(key.size_bytes))
                .filter(stream_probes::mtime_ms.eq(key.mtime_ms))
                .select(stream_probes::probe)
                .first(conn)
                .optional()
                .map_err(db_err)?;
            Ok(found.map(|j| j.0))
        })
        .await
    }

    async fn save_stream_probe(
        &self,
        key: &StreamProbeKey,
        probe: &serde_json::Value,
    ) -> Result<()> {
        let row = Row {
            path: key.path.clone(),
            size_bytes: key.size_bytes,
            mtime_ms: key.mtime_ms,
            probe: Json(probe.clone()),
        };
        self.with_conn(move |conn| {
            conn.dispatch(
                |pg| {
                    diesel::insert_into(stream_probes::table)
                        .values(&row)
                        .on_conflict(stream_probes::path)
                        .do_update()
                        .set((
                            stream_probes::size_bytes.eq(row.size_bytes),
                            stream_probes::mtime_ms.eq(row.mtime_ms),
                            stream_probes::probe.eq(&row.probe),
                        ))
                        .execute(pg)
                },
                |sqlite| {
                    diesel::insert_into(stream_probes::table)
                        .values(&row)
                        .on_conflict(stream_probes::path)
                        .do_update()
                        .set((
                            stream_probes::size_bytes.eq(row.size_bytes),
                            stream_probes::mtime_ms.eq(row.mtime_ms),
                            stream_probes::probe.eq(&row.probe),
                        ))
                        .execute(sqlite)
                },
            )
            .map_err(db_err)?;
            Ok(())
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn key(size_bytes: i64, mtime_ms: i64) -> StreamProbeKey {
        StreamProbeKey {
            path: "/library/film.mkv".into(),
            size_bytes,
            mtime_ms,
        }
    }

    async fn round_trip(store: Store) {
        let (a, b) = (json!({"cuts": [0.0, 4.005]}), json!({"cuts": [0.0]}));
        assert_eq!(store.stream_probe(&key(10, 1)).await.unwrap(), None);
        store.save_stream_probe(&key(10, 1), &a).await.unwrap();
        assert_eq!(store.stream_probe(&key(10, 1)).await.unwrap(), Some(a));
        // A new size or time is a new file.
        assert_eq!(store.stream_probe(&key(11, 1)).await.unwrap(), None);
        assert_eq!(store.stream_probe(&key(10, 2)).await.unwrap(), None);
        // The next probe takes the row's place.
        store.save_stream_probe(&key(11, 2), &b).await.unwrap();
        assert_eq!(store.stream_probe(&key(11, 2)).await.unwrap(), Some(b));
        assert_eq!(store.stream_probe(&key(10, 1)).await.unwrap(), None);
    }

    #[tokio::test]
    async fn a_probe_counts_only_for_the_file_as_it_was() {
        let path = skadi_core::unique_temp_path("stream-probes").with_extension("db");
        let store = Store::connect(&format!("sqlite://{}", path.display())).unwrap();
        store.run_migrations().await.unwrap();
        round_trip(store).await;
    }
}
