//! The library check's match and in-place import for films (SKADI-T-0793):
//! a film file in the library that no row holds is matched to its edition by
//! the library's own naming, and imported where it is once a person confirms.
//!
//! The film is found by its folder (the first folder under the film folder):
//! its `{tmdb-…}` tag, else its title and year. The edition by the folder
//! below it (`theatrical`, `extended`, …); a file directly in the film folder
//! is the Theatrical edition. Only an edition the film already has, and that
//! has no file, is matched: the check creates no films and no editions.

use std::path::{Path, PathBuf};

use skadi_core::{AppError, MovieEditionId, Result, TmdbId};
use skadi_library_scan::orphans::{first_folder, plain_name, tag_id, year_in};
use skadi_library_scan::storage::{ImportedOrphan, MatchedItem, OrphanMatch};
use skadi_store::{ConfigRepo, Store};

use crate::THEATRICAL_KIND_ID;
use crate::edition::EditionKind;
use crate::movie::Movie;
use crate::naming::MovieNaming;
use crate::repo::{MovieFilter, MoviesRepo};

struct Library {
    movies: Vec<Movie>,
    kinds: Vec<EditionKind>,
    naming: MovieNaming,
}

async fn library(store: &Store) -> Result<Library> {
    let naming = match store.list_config().await {
        Ok(entries) => MovieNaming::from_view(&skadi_config::ConfigView::from_pairs(
            entries.into_iter().map(|e| (e.key, e.value)),
        )),
        Err(_) => MovieNaming::default(),
    };
    Ok(Library {
        movies: store.list_movies(MovieFilter::default()).await?,
        kinds: store.list_edition_kinds().await?,
        naming,
    })
}

/// Match each of `paths`, files under the film `folder`.
pub(crate) async fn match_orphans(
    store: &Store,
    folder: &Path,
    paths: &[PathBuf],
) -> Result<Vec<OrphanMatch>> {
    let lib = library(store).await?;
    Ok(paths
        .iter()
        .map(|p| match resolve(&lib, folder, p) {
            Ok((item, _)) => OrphanMatch::found(item),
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
    let lib = library(store).await?;
    let (item, edition) = resolve(&lib, folder, path).map_err(AppError::Validation)?;
    crate::import::adopt_edition_in_place(store, edition, path).await?;
    let probe = path.to_path_buf();
    let info = tokio::task::spawn_blocking(move || skadi_library_scan::DefaultProber.probe(&probe))
        .await
        .unwrap_or(None);
    // A file a person put in the library gets the playable sound track as an
    // import does (SKADI-T-0835).
    if let Some(info) = &info {
        skadi_api::audio_track::queue_if_needed(
            store,
            skadi_core::MediaKind::Movie,
            &edition.to_string(),
            info,
        )
        .await;
    }
    if let Err(e) = crate::scan::MovieScanSource::new(store.clone())
        .store(&edition.to_string(), info)
        .await
    {
        tracing::warn!(edition = %edition, error = %e, "library check: media info not stored");
    }
    Ok(ImportedOrphan {
        label: item.label,
        files: vec![path.to_path_buf()],
    })
}

fn movie_of<'a>(movies: &'a [Movie], folder_name: &str) -> std::result::Result<&'a Movie, String> {
    if let Some(id) = tag_id(folder_name, "tmdb") {
        return movies
            .iter()
            .find(|m| m.external_ids.tmdb == Some(TmdbId(id)))
            .ok_or_else(|| format!("no film in the library has TMDB id {id}"));
    }
    let name = plain_name(folder_name);
    let year = year_in(folder_name);
    let hits: Vec<&Movie> = movies
        .iter()
        .filter(|m| plain_name(&m.title) == name && (year.is_none() || m.year == year))
        .collect();
    match hits.as_slice() {
        [one] => Ok(one),
        [] => Err(format!(
            "no film in the library is named like {folder_name}"
        )),
        _ => Err(format!("more than one film is named like {folder_name}")),
    }
}

/// The edition kind a folder names, by its name or its tag.
fn kind_of<'a>(kinds: &'a [EditionKind], folder_name: Option<&str>) -> Option<&'a EditionKind> {
    match folder_name {
        None => kinds
            .iter()
            .find(|k| k.id.into_uuid() == THEATRICAL_KIND_ID),
        Some(f) => {
            let want = plain_name(f);
            kinds
                .iter()
                .find(|k| plain_name(&k.name) == want || plain_name(&k.normalized_tag) == want)
        }
    }
}

fn resolve(
    lib: &Library,
    folder: &Path,
    path: &Path,
) -> std::result::Result<(MatchedItem, MovieEditionId), String> {
    let film_folder =
        first_folder(folder, path).ok_or_else(|| "not in a film folder".to_string())?;
    let movie = movie_of(&lib.movies, &film_folder)?;
    // `<film>/<edition>/<file>`: the edition folder; `<film>/<file>`: none.
    let rel = path.strip_prefix(folder).map_err(|e| e.to_string())?;
    let comps: Vec<String> = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    let edition_folder = (comps.len() >= 3).then(|| comps[1].as_str());
    let kind = kind_of(&lib.kinds, edition_folder).ok_or_else(|| {
        format!(
            "no edition kind is named like {}",
            edition_folder.unwrap_or_default()
        )
    })?;
    let year = movie.year.map(|y| format!(" ({y})")).unwrap_or_default();
    let label = format!("{}{year}, {}", movie.title, kind.name);
    let edition = movie
        .editions
        .iter()
        .find(|e| e.kind == kind.id)
        .ok_or_else(|| format!("{}{year} has no {} edition", movie.title, kind.name))?;
    if let Some(file) = &edition.file {
        return Err(format!(
            "{label} has a file already: {}",
            file.path.display()
        ));
    }
    let edition_tag =
        (kind.id.into_uuid() != THEATRICAL_KIND_ID).then_some(kind.normalized_tag.as_str());
    let naming_path = lib.naming.path(
        &movie.root_folder.path,
        &movie.title,
        movie.year,
        movie.external_ids.tmdb.as_ref().map(|t| t.0),
        movie.external_ids.imdb.as_ref().map(|i| i.0.as_str()),
        edition_tag,
        path,
    );
    Ok((
        MatchedItem {
            acquirable_refs: vec![edition.acquirable_ref().0],
            label,
            naming_path,
            detail: None,
        },
        edition.id,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use skadi_core::{AcquisitionStatus, ExternalIds, ProfileId, RootFolder};
    use skadi_library_scan::storage::StorageSweepWorker;
    use skadi_store::LibraryFileRepo;
    use std::sync::Arc;
    use std::time::Duration;

    use crate::edition::MovieEdition;
    use skadi_core::EditionKindId;

    const MIB: u64 = 1024 * 1024;

    async fn setup() -> (skadi_testsupport::TestDb, tempfile::TempDir, PathBuf, Movie) {
        let db =
            skadi_testsupport::TestDb::new(crate::SQLITE_MIGRATIONS, crate::POSTGRES_MIGRATIONS)
                .await;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("movie");
        std::fs::create_dir_all(&root).unwrap();
        let movie = Movie {
            content_rating: None,
            original_language: None,
            genres: Vec::new(),
            id: skadi_core::MovieId::new(),
            external_ids: ExternalIds {
                tmdb: Some(TmdbId(603)),
                ..Default::default()
            },
            title: "The Matrix".into(),
            original_title: None,
            year: Some(1999),
            overview: None,
            runtime_minutes: None,
            poster_url: None,
            backdrop_url: None,
            collection: None,
            monitored: true,
            profile: ProfileId::new(),
            root_folder: RootFolder::new(root.to_string_lossy().as_ref()),
            added_at: Utc::now(),
            last_metadata_refresh: None,
            editions: Vec::new(),
        };
        db.store.upsert_movie(&movie).await.unwrap();
        let edition = MovieEdition::missing(movie.id, EditionKindId::from(THEATRICAL_KIND_ID));
        db.store.upsert_edition(&edition).await.unwrap();
        let movie = db.store.get_movie(movie.id).await.unwrap().unwrap();
        (db, dir, root, movie)
    }

    async fn orphan(store: &Store, root: &Path, rel: &str) -> PathBuf {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::File::create(&path)
            .unwrap()
            .set_len(60 * MIB)
            .unwrap();
        store
            .record_library_orphan(
                &path.to_string_lossy(),
                60 * 1024 * 1024,
                Utc::now(),
                Utc::now(),
            )
            .await
            .unwrap();
        path
    }

    fn worker(store: &Store, root: &Path) -> StorageSweepWorker {
        StorageSweepWorker::new(
            Arc::new(crate::scan::MovieStorageSource::new(store.clone())),
            store.clone(),
        )
        .with_root(root)
        .with_pauses(Duration::ZERO, Duration::ZERO)
    }

    #[tokio::test]
    async fn a_film_file_matches_its_edition_and_imports_where_it_is() {
        let (db, _dir, root, movie) = setup().await;
        let store = &db.store;
        let path = orphan(
            store,
            &root,
            "the-matrix_(1999)_{tmdb-603}/theatrical/The.Matrix.1999.1080p.BluRay.x264.mkv",
        )
        .await;
        let w = worker(store, &root);
        let list = w.orphan_findings().await;
        let item = list[0]
            .item
            .as_ref()
            .unwrap_or_else(|| panic!("{:?}", list[0].why));
        assert_eq!(item.label, "The Matrix (1999), Theatrical");
        assert!(list[0].naming_differs());

        let done = w
            .confirm_orphans(&[path.to_string_lossy().into_owned()], false, "test")
            .await;
        assert!(done[0].imported, "{done:?}");
        let edition = store
            .get_edition(movie.editions[0].id)
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(edition.status, AcquisitionStatus::Imported { .. }));
        assert_eq!(edition.file.map(|f| f.path), Some(path.clone()));
        assert!(edition.quality.is_some());
        assert!(edition.media_info.is_some());
        assert!(path.is_file());
        assert!(!item.naming_path.exists());
        assert!(
            store
                .library_file_by_path(&path.to_string_lossy())
                .await
                .unwrap()
                .is_some()
        );
        assert!(w.orphan_findings().await.is_empty());
    }

    #[tokio::test]
    async fn an_edition_the_film_does_not_have_is_no_match() {
        let (db, _dir, root, _movie) = setup().await;
        orphan(
            &db.store,
            &root,
            "the-matrix_(1999)_{tmdb-603}/extended/the-matrix.mkv",
        )
        .await;
        orphan(
            &db.store,
            &root,
            "heat_(1995)_{tmdb-949}/theatrical/heat.mkv",
        )
        .await;
        let list = worker(&db.store, &root).orphan_findings().await;
        assert_eq!(list.len(), 2);
        assert!(list.iter().all(|f| f.item.is_none()), "{list:?}");
        let why: Vec<&str> = list.iter().filter_map(|f| f.why.as_deref()).collect();
        assert!(
            why.iter().any(|w| w.contains("no Extended edition")),
            "{why:?}"
        );
        assert!(why.iter().any(|w| w.contains("TMDB id 949")), "{why:?}");
    }
}
