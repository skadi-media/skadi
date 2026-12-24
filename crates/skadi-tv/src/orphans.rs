//! The library check's match and in-place import for television
//! (SKADI-T-0793): an episode file in the library that no row holds is matched
//! to its episode by the library's own naming, and imported where it is once a
//! person confirms it.
//!
//! The series is found by its folder (the first folder under the television
//! folder): its `{tmdb-…}` or `{tvdb-…}` tag, else its title and year. The
//! episode is found by the file name, through the same [`EpisodeMatcher`] the
//! imports use; when that finds none, by the season folder and the number in
//! the name. A name in absolute numbers (`pluto_-_004_-_episode-4.mkv` in
//! `Season_01`) matches the episode of that absolute number, else S01E04.

use std::path::{Path, PathBuf};

use skadi_core::{AppError, EpisodeId, Result};
use skadi_library_scan::orphans::{first_folder, plain_name, tag_id, year_in};
use skadi_library_scan::storage::{ImportedOrphan, MatchedItem, OrphanMatch};
use skadi_quality::parse_tv;
use skadi_store::{ConfigRepo, Store};

use crate::episode::Episode;
use crate::matcher::EpisodeMatcher;
use crate::naming::SeriesNaming;
use crate::repo::{SeriesFilter, TvRepo};
use crate::series::{Series, SeriesType};

async fn naming(store: &Store) -> SeriesNaming {
    match store.list_config().await {
        Ok(entries) => SeriesNaming::from_view(&skadi_config::ConfigView::from_pairs(
            entries.into_iter().map(|e| (e.key, e.value)),
        )),
        Err(_) => SeriesNaming::default(),
    }
}

async fn all_series(store: &Store) -> Result<Vec<Series>> {
    store
        .list_series(SeriesFilter {
            monitored: None,
            limit: None,
            offset: None,
        })
        .await
}

/// Match each of `paths`, files under the television `folder`.
pub(crate) async fn match_orphans(
    store: &Store,
    folder: &Path,
    paths: &[PathBuf],
) -> Result<Vec<OrphanMatch>> {
    let series = all_series(store).await?;
    let naming = naming(store).await;
    Ok(paths
        .iter()
        .map(|p| match resolve(&series, &naming, folder, p) {
            Ok(r) => OrphanMatch::found(r.item),
            Err(why) => OrphanMatch::none(why),
        })
        .collect())
}

/// Import `path` in place, after matching it again.
pub(crate) async fn import_orphan(
    store: &Store,
    folder: &Path,
    path: &Path,
) -> Result<ImportedOrphan> {
    use skadi_library_scan::{Prober as _, ScanSource as _};
    let series = all_series(store).await?;
    let naming = naming(store).await;
    let found = resolve(&series, &naming, folder, path).map_err(AppError::Validation)?;
    for id in &found.episodes {
        crate::import::adopt_in_place(store, path, *id, None).await?;
    }
    // Media info now, as an import has it: the probe off the async runtime,
    // stored the way the library scan stores it.
    let probe = path.to_path_buf();
    let info = tokio::task::spawn_blocking(move || skadi_library_scan::DefaultProber.probe(&probe))
        .await
        .unwrap_or(None);
    let scan = crate::scan::EpisodeScanSource::new(store.clone());
    for id in &found.episodes {
        // As an import does (SKADI-T-0835).
        if let Some(info) = &info {
            skadi_api::audio_track::queue_if_needed(
                store,
                skadi_core::MediaKind::Series,
                &id.to_string(),
                info,
            )
            .await;
        }
        if let Err(e) = scan.store(&id.to_string(), info.clone()).await {
            tracing::warn!(episode = %id, error = %e, "library check: media info not stored");
        }
    }
    Ok(ImportedOrphan {
        label: found.item.label,
        files: vec![path.to_path_buf()],
    })
}

struct Resolved {
    item: MatchedItem,
    episodes: Vec<EpisodeId>,
}

/// The series a folder names: by tag, else by title and year.
fn series_of<'a>(
    series: &'a [Series],
    folder_name: &str,
) -> std::result::Result<&'a Series, String> {
    if let Some(id) = tag_id(folder_name, "tmdb") {
        return series
            .iter()
            .find(|s| s.external_ids.tmdb.as_ref().is_some_and(|t| t.0 == id))
            .ok_or_else(|| format!("no series in the library has TMDB id {id}"));
    }
    if let Some(id) = tag_id(folder_name, "tvdb") {
        return series
            .iter()
            .find(|s| s.external_ids.tvdb.as_ref().is_some_and(|t| t.0 == id))
            .ok_or_else(|| format!("no series in the library has TVDB id {id}"));
    }
    let name = plain_name(folder_name);
    let year = year_in(folder_name);
    let hits: Vec<&Series> = series
        .iter()
        .filter(|s| plain_name(&s.title) == name && (year.is_none() || s.year == year))
        .collect();
    match hits.as_slice() {
        [one] => Ok(one),
        [] => Err(format!(
            "no series in the library is named like {folder_name}"
        )),
        _ => Err(format!("more than one series is named like {folder_name}")),
    }
}

/// The season a folder under the series folder names: `Season_01`,
/// `Season 1`, `Specials`.
fn season_folder(folder: &Path, path: &Path) -> Option<u16> {
    let rel = path.strip_prefix(folder).ok()?;
    let comps: Vec<String> = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_ascii_lowercase())
        .collect();
    // series / season / file
    let season = comps.get(1).filter(|_| comps.len() >= 3)?;
    if season.starts_with("special") {
        return Some(0);
    }
    let digits: String = season
        .strip_prefix("season")?
        .trim_start_matches([' ', '_', '-', '.'])
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    digits.parse().ok()
}

fn type_word(t: SeriesType) -> &'static str {
    match t {
        SeriesType::Standard => "standard",
        SeriesType::Anime => "anime",
        SeriesType::Daily => "daily",
    }
}

fn resolve(
    series: &[Series],
    naming: &SeriesNaming,
    folder: &Path,
    path: &Path,
) -> std::result::Result<Resolved, String> {
    let folder_name =
        first_folder(folder, path).ok_or_else(|| "not in a series folder".to_string())?;
    let series = series_of(series, &folder_name)?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    let parsed = parse_tv(name);
    let matcher =
        EpisodeMatcher::with_naming(series.clone(), series.episodes.clone(), naming.clone());
    use skadi_importer::AcquirableMatcher as _;
    let matches = matcher.match_file(&parsed, path, &crate::import::import_completed());

    let (targets, naming_path): (Vec<&Episode>, PathBuf) = if matches.is_empty() {
        // By the season folder and the number in the name.
        let season = parsed.season.or_else(|| season_folder(folder, path));
        let numbers: Vec<u32> = if parsed.episodes.is_empty() {
            parsed.absolute.clone()
        } else {
            parsed.episodes.iter().map(|n| u32::from(*n)).collect()
        };
        if numbers.is_empty() {
            return Err("no episode number in the name".into());
        }
        let by_absolute: Vec<&Episode> = if parsed.episodes.is_empty() {
            series
                .episodes
                .iter()
                .filter(|e| e.absolute_number.is_some_and(|a| numbers.contains(&a)))
                .collect()
        } else {
            Vec::new()
        };
        let targets = if by_absolute.is_empty() {
            let Some(season) = season else {
                return Err("no season in the name or the folder".into());
            };
            series
                .episodes
                .iter()
                .filter(|e| e.season == season && numbers.contains(&u32::from(e.number)))
                .collect::<Vec<_>>()
        } else {
            by_absolute
        };
        let Some(first) = targets.first() else {
            return Err(format!("{} has no episode with that number", series.title));
        };
        let dest = matcher.dest_for(path, first, parsed.resolution.as_deref());
        (targets, dest)
    } else {
        let refs: Vec<String> = matches.iter().map(|m| m.acquirable.0.clone()).collect();
        let targets = series
            .episodes
            .iter()
            .filter(|e| refs.contains(&e.acquirable_ref().0))
            .collect();
        (targets, matches[0].dest.clone())
    };

    let code = |e: &Episode| format!("S{:02}E{:02}", e.season, e.number);
    if let Some(held) = targets.iter().find(|e| e.file.is_some()) {
        return Err(format!(
            "{} {} has a file already: {}",
            series.title,
            code(held),
            held.file
                .as_ref()
                .map(|f| f.path.display().to_string())
                .unwrap_or_default()
        ));
    }
    let label = format!(
        "{} {}",
        series.title,
        targets
            .iter()
            .map(|e| code(e))
            .collect::<Vec<_>>()
            .join("+")
    );
    Ok(Resolved {
        episodes: targets.iter().map(|e| e.id).collect(),
        item: MatchedItem {
            acquirable_refs: targets.iter().map(|e| e.acquirable_ref().0).collect(),
            label,
            naming_path,
            detail: Some(format!("{} series", type_word(series.series_type))),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use skadi_core::{
        AcquisitionStatus, ExternalIds, FailureReason, ProfileId, RootFolder, TmdbId, TvdbId,
    };
    use skadi_library_scan::storage::StorageSweepWorker;
    use skadi_store::{ConfigSource, LibraryFileRepo};
    use skadi_testsupport::TestDb;
    use std::sync::Arc;
    use std::time::Duration;

    const MIB: u64 = 1024 * 1024;

    struct Lib {
        db: TestDb,
        _dir: tempfile::TempDir,
        tv: PathBuf,
    }

    impl Lib {
        async fn new() -> Self {
            let db = TestDb::new(crate::SQLITE_MIGRATIONS, crate::POSTGRES_MIGRATIONS).await;
            let dir = tempfile::tempdir().unwrap();
            let tv = dir.path().join("television");
            std::fs::create_dir_all(&tv).unwrap();
            Self { db, _dir: dir, tv }
        }

        fn store(&self) -> &Store {
            &self.db.store
        }

        /// A file on disk and its orphan row, as the storage pass leaves it.
        async fn orphan(&self, rel: &str, bytes: u64) -> PathBuf {
            let path = self.tv.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::File::create(&path)
                .unwrap()
                .set_len(bytes)
                .unwrap();
            self.store()
                .record_library_orphan(
                    &path.to_string_lossy(),
                    i64::try_from(bytes).unwrap(),
                    Utc::now(),
                    Utc::now(),
                )
                .await
                .unwrap();
            path
        }

        fn worker(&self) -> StorageSweepWorker {
            StorageSweepWorker::new(
                Arc::new(crate::scan::EpisodeStorageSource::new(self.store().clone())),
                self.store().clone(),
            )
            .with_root(&self.tv)
            .with_pauses(Duration::ZERO, Duration::ZERO)
        }
    }

    /// Pluto (2023) as on 2026-11-29: a standard series whose episodes were
    /// Failed with no file, and no absolute numbers.
    async fn pluto(lib: &Lib) -> Series {
        let mut s = Series::new(
            ExternalIds {
                tvdb: Some(TvdbId(424_242)),
                tmdb: Some(TmdbId(91_997)),
                ..Default::default()
            },
            "Pluto",
            ProfileId::new(),
            RootFolder::new(lib.tv.to_string_lossy().as_ref()),
        );
        s.year = Some(2023);
        lib.store().upsert_series(&s).await.unwrap();
        for n in 1..=8u16 {
            let mut e = Episode::missing(s.id, 1, n);
            e.title = Some(format!("Episode {n}"));
            lib.store().upsert_episode(&e).await.unwrap();
            lib.store()
                .set_episode_status(
                    e.id,
                    AcquisitionStatus::Failed {
                        reason: FailureReason::NoSuitableRelease,
                        retry_at: None,
                        attempts: 3,
                        searched_for: None,
                    },
                )
                .await
                .unwrap();
        }
        lib.store().get_series(s.id).await.unwrap().unwrap()
    }

    #[tokio::test]
    async fn pluto_as_named_matches_its_episode_and_imports_in_place() {
        let lib = Lib::new().await;
        let series = pluto(&lib).await;
        let rel = "pluto_(2023)_{tmdb-91997}/Season_01/pluto_-_004_-_episode-4.mkv";
        let path = lib.orphan(rel, 12 * MIB).await;
        let worker = lib.worker();

        let list = worker.orphan_findings().await;
        assert_eq!(list.len(), 1, "{list:?}");
        let f = &list[0];
        let item = f
            .item
            .as_ref()
            .unwrap_or_else(|| panic!("no match: {:?}", f.why));
        assert_eq!(item.label, "Pluto S01E04");
        assert_eq!(item.detail.as_deref(), Some("standard series"));
        // A standard series is named SxxEyy: the naming path differs, and the
        // list says so.
        assert!(f.naming_differs(), "{}", item.naming_path.display());
        assert!(
            item.naming_path.to_string_lossy().contains("S01E04"),
            "{}",
            item.naming_path.display()
        );

        // Listing imports nothing.
        let e4 = series.episodes.iter().find(|e| e.number == 4).unwrap();
        let before = lib.store().get_episode(e4.id).await.unwrap().unwrap();
        assert!(matches!(before.status, AcquisitionStatus::Failed { .. }));

        let done = worker
            .confirm_orphans(&[path.to_string_lossy().into_owned()], false, "test")
            .await;
        assert_eq!(done.len(), 1);
        assert!(done[0].imported, "{done:?}");

        // Imported at the path where it is: nothing on disk moved.
        let after = lib.store().get_episode(e4.id).await.unwrap().unwrap();
        match &after.status {
            AcquisitionStatus::Imported { file, .. } => assert_eq!(file.path, path),
            other => panic!("expected Imported, got {other:?}"),
        }
        assert_eq!(
            after.file.as_ref().map(|f| f.path.clone()),
            Some(path.clone())
        );
        assert!(after.quality.is_some());
        assert!(after.media_info.is_some(), "media info is recorded");
        assert!(path.is_file(), "the file stays");
        assert!(
            !item.naming_path.exists(),
            "nothing was written at the naming path"
        );
        let row = lib
            .store()
            .library_file_by_path(&path.to_string_lossy())
            .await
            .unwrap()
            .expect("a library_files row");
        assert_eq!(row.acquirable_ref, e4.acquirable_ref().0);
        // Off the list now.
        assert!(worker.orphan_findings().await.is_empty());
        // The other episodes are untouched.
        let e5 = series.episodes.iter().find(|e| e.number == 5).unwrap();
        let e5 = lib.store().get_episode(e5.id).await.unwrap().unwrap();
        assert!(matches!(e5.status, AcquisitionStatus::Failed { .. }));
    }

    #[tokio::test]
    async fn an_anime_name_at_its_naming_path_matches_by_absolute_number() {
        let lib = Lib::new().await;
        let mut series = pluto(&lib).await;
        series.series_type = SeriesType::Anime;
        lib.store().upsert_series(&series).await.unwrap();
        for e in &series.episodes {
            let mut e = lib.store().get_episode(e.id).await.unwrap().unwrap();
            e.absolute_number = Some(u32::from(e.number));
            lib.store().upsert_episode(&e).await.unwrap();
        }
        let rel = "pluto_(2023)_{tmdb-91997}/Season_01/pluto_-_004_-_episode-4.mkv";
        lib.orphan(rel, 12 * MIB).await;
        let list = lib.worker().orphan_findings().await;
        let item = list[0].item.as_ref().expect("matched");
        assert_eq!(item.label, "Pluto S01E04");
        assert_eq!(item.detail.as_deref(), Some("anime series"));
        assert!(!list[0].naming_differs(), "{}", item.naming_path.display());
    }

    #[tokio::test]
    async fn a_file_with_no_series_or_episode_is_listed_with_no_match() {
        let lib = Lib::new().await;
        pluto(&lib).await;
        lib.orphan(
            "other-show_(2001)/Season_01/other-show_-_S01E01.mkv",
            12 * MIB,
        )
        .await;
        lib.orphan(
            "pluto_(2023)_{tmdb-91997}/Season_01/pluto_-_S01E09.mkv",
            12 * MIB,
        )
        .await;
        let list = lib.worker().orphan_findings().await;
        assert_eq!(list.len(), 2);
        for f in &list {
            assert!(f.item.is_none(), "{f:?}");
            assert!(f.why.is_some());
        }
        // A confirm of a file with no match imports nothing.
        let done = lib
            .worker()
            .confirm_orphans(&[list[0].path.clone()], false, "test")
            .await;
        assert!(!done[0].imported);
        assert!(done[0].reason.as_deref().unwrap().starts_with("no match"));
    }

    #[tokio::test]
    async fn confirm_all_imports_every_matched_file_and_only_those() {
        let lib = Lib::new().await;
        let series = pluto(&lib).await;
        for n in 4..=8 {
            lib.orphan(
                &format!("pluto_(2023)_{{tmdb-91997}}/Season_01/pluto_-_{n:03}_-_episode-{n}.mkv"),
                12 * MIB,
            )
            .await;
        }
        lib.orphan("unknown_(1999)/Season_01/x_-_S01E01.mkv", 12 * MIB)
            .await;
        let done = lib.worker().confirm_orphans(&[], true, "test").await;
        assert_eq!(done.iter().filter(|d| d.imported).count(), 5, "{done:?}");
        assert_eq!(done.len(), 5, "the file with no match is not tried");
        for e in &series.episodes {
            let e = lib.store().get_episode(e.id).await.unwrap().unwrap();
            let imported = matches!(e.status, AcquisitionStatus::Imported { .. });
            assert_eq!(imported, (4..=8).contains(&e.number), "S01E{:02}", e.number);
        }
    }

    #[tokio::test]
    async fn a_skipped_folder_is_neither_listed_nor_imported() {
        let lib = Lib::new().await;
        pluto(&lib).await;
        let path = lib
            .orphan(
                "pluto_(2023)_{tmdb-91997}/Season_01/pluto_-_004_-_episode-4.mkv",
                12 * MIB,
            )
            .await;
        lib.store()
            .set_config(
                skadi_library_scan::orphans::SKIP_FOLDERS_KEY,
                "television/pluto_(2023)_{tmdb-91997}",
                ConfigSource::Runtime,
            )
            .await
            .unwrap();
        assert!(lib.worker().orphan_findings().await.is_empty());
        let done = lib
            .worker()
            .confirm_orphans(&[path.to_string_lossy().into_owned()], true, "test")
            .await;
        assert!(done.is_empty());
    }
}
