//! The library check's match and in-place import for audiobooks
//! (SKADI-T-0793): a book's files in the library that no row holds are matched
//! to its edition by the library's own naming, and imported where they are
//! once a person confirms.
//!
//! An edition matches by its folder, not file by file: the check lists one
//! finding per folder, and `path` is its first file. The book is found by an
//! ASIN in the folder name (`{asin-…}` or `[B0…]`), else by its title, with
//! the author folder to choose between books of one title. Only a book in the
//! library with an edition that has no file is matched.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use skadi_core::{AppError, BookFileId, Result};
use skadi_library_scan::orphans::{first_folder, plain_name};
use skadi_library_scan::storage::{ImportedOrphan, MatchedItem, OrphanMatch};
use skadi_store::{ConfigRepo, Store};

use crate::book::Book;
use crate::book_file::DEFAULT_EDITION_KIND;
use crate::naming::AudiobookNaming;
use crate::repo::{AudiobooksRepo, BookFilter};

struct Library {
    books: Vec<Book>,
    naming: AudiobookNaming,
}

async fn library(store: &Store) -> Result<Library> {
    let naming = match store.list_config().await {
        Ok(entries) => AudiobookNaming::from_view(&skadi_config::ConfigView::from_pairs(
            entries.into_iter().map(|e| (e.key, e.value)),
        )),
        Err(_) => AudiobookNaming::default(),
    };
    Ok(Library {
        books: store.list_books(BookFilter::default()).await?,
        naming,
    })
}

/// Match each of `paths`, each the first file of a book folder under the
/// audiobook `folder`.
pub(crate) async fn match_orphans(
    store: &Store,
    folder: &Path,
    paths: &[PathBuf],
) -> Result<Vec<OrphanMatch>> {
    let lib = library(store).await?;
    let mut out = Vec::with_capacity(paths.len());
    for p in paths {
        let parts = parts_of(p).await;
        out.push(match resolve(&lib, folder, p, parts.len()) {
            Ok((item, _)) => OrphanMatch::found(item),
            Err(why) => OrphanMatch::none(why),
        });
    }
    Ok(out)
}

/// Import the book whose first file is `path` in place, after matching it
/// again.
pub(crate) async fn import_orphan(
    store: &Store,
    folder: &Path,
    path: &Path,
) -> Result<ImportedOrphan> {
    use skadi_hunter::StatusSink as _;
    use skadi_library_scan::Prober as _;
    let lib = library(store).await?;
    let parts = parts_of(path).await;
    let (item, file_id) = resolve(&lib, folder, path, parts.len()).map_err(AppError::Validation)?;
    crate::import::adopt_book_in_place(store, file_id, path).await?;
    let probe = path.to_path_buf();
    let info = tokio::task::spawn_blocking(move || skadi_library_scan::DefaultProber.probe(&probe))
        .await
        .unwrap_or(None);
    let s = Arc::new(store.clone());
    let sink = crate::status_sink::AudiobookStatusSink::new(s.clone(), s);
    let aref = skadi_importer::AcquirableRef(item.acquirable_refs[0].clone());
    if let Err(e) = sink.set_media_info(&aref, info.unwrap_or_default()).await {
        tracing::warn!(edition = %aref.0, error = %e, "library check: media info not stored");
    }
    // A book of several parts is joined into one M4B, as after a library
    // import (SKADI-T-0798). The record above moved nothing; the join follows
    // its own rules. A single file, or one M4B beside other audio (a whole
    // book with extras, left for a person), is not queued.
    if wants_join(&parts) {
        crate::convert::queue_join(file_id);
    }
    Ok(ImportedOrphan {
        label: item.label,
        files: parts,
    })
}

/// Whether a book of these parts is queued for the join: several parts, and
/// not one M4B beside other audio.
fn wants_join(parts: &[PathBuf]) -> bool {
    let m4bs = parts.iter().filter(|p| crate::convert::is_m4b(p)).count();
    parts.len() >= 2 && !(m4bs > 0 && m4bs < parts.len())
}

/// The audio parts of the folder of `primary`, `primary` among them.
async fn parts_of(primary: &Path) -> Vec<PathBuf> {
    let p = primary.to_path_buf();
    tokio::task::spawn_blocking(move || crate::parts::book_parts(&p))
        .await
        .unwrap_or_else(|_| vec![primary.to_path_buf()])
}

/// A book folder's name without a leading position (`01 `, `1._`).
fn without_position(name: &str) -> &str {
    let rest = name.trim_start_matches(|c: char| c.is_ascii_digit());
    if rest.len() == name.len() {
        return name;
    }
    rest.trim_start_matches(['.', ' ', '_', '-'])
}

fn book_of<'a>(
    books: &'a [Book],
    author_folder: Option<&str>,
    book_folder: &str,
) -> std::result::Result<&'a Book, String> {
    if let Some(asin) = crate::import::parse_asin(book_folder) {
        return books
            .iter()
            .find(|b| b.external_ids.asin.as_ref() == Some(&asin))
            .ok_or_else(|| format!("no book in the library has ASIN {}", asin.0));
    }
    let name = plain_name(without_position(book_folder));
    let hits: Vec<&Book> = books
        .iter()
        .filter(|b| plain_name(&b.title) == name)
        .collect();
    let hits: Vec<&Book> = if hits.len() > 1
        && let Some(author) = author_folder
    {
        let author = plain_name(author);
        hits.into_iter()
            .filter(|b| b.authors.iter().any(|a| plain_name(a) == author))
            .collect()
    } else {
        hits
    };
    match hits.as_slice() {
        [one] => Ok(one),
        [] => Err(format!(
            "no book in the library is named like {book_folder}"
        )),
        _ => Err(format!("more than one book is named like {book_folder}")),
    }
}

fn resolve(
    lib: &Library,
    folder: &Path,
    path: &Path,
    parts: usize,
) -> std::result::Result<(MatchedItem, BookFileId), String> {
    let book_folder = path
        .parent()
        .filter(|p| *p != folder)
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .ok_or_else(|| "not in a book folder".to_string())?;
    let author_folder = first_folder(folder, path).filter(|a| *a != book_folder);
    let book = book_of(&lib.books, author_folder.as_deref(), &book_folder)?;
    let open: Vec<_> = book.files.iter().filter(|f| f.file.is_none()).collect();
    let edition = open
        .iter()
        .find(|f| f.kind == DEFAULT_EDITION_KIND)
        .or(open.first())
        .ok_or_else(|| {
            format!(
                "{} has no edition without a file{}",
                book.title,
                book.files
                    .iter()
                    .find_map(|f| f.file.as_ref())
                    .map(|f| format!(": it holds {}", f.path.display()))
                    .unwrap_or_default()
            )
        })?;
    let naming_path = lib.naming.path(
        &book.root_folder.path,
        book.authors.first().map(String::as_str),
        book.series.as_ref().map(|s| s.name.as_str()),
        book.series.as_ref().and_then(|s| s.position.as_deref()),
        &book.title,
        book.external_ids.asin.as_ref().map(|a| a.0.as_str()),
        path,
        parts <= 1,
    );
    let files = if parts > 1 {
        format!(", {parts} files")
    } else {
        String::new()
    };
    Ok((
        MatchedItem {
            acquirable_refs: vec![edition.acquirable_ref().0],
            label: format!("{} ({}{files})", book.title, edition.kind),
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
    use skadi_core::{AcquisitionStatus, AsinId, ExternalIds, ProfileId, RootFolder};
    use skadi_library_scan::storage::StorageSweepWorker;
    use skadi_store::LibraryFileRepo;
    use std::time::Duration;

    use crate::book_file::BookFile;

    struct Lib {
        db: skadi_testsupport::TestDb,
        _dir: tempfile::TempDir,
        root: PathBuf,
    }

    impl Lib {
        async fn new() -> Self {
            let db = skadi_testsupport::TestDb::new(
                crate::SQLITE_MIGRATIONS,
                crate::POSTGRES_MIGRATIONS,
            )
            .await;
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().join("audiobook");
            std::fs::create_dir_all(&root).unwrap();
            Self {
                db,
                _dir: dir,
                root,
            }
        }

        async fn book(&self, title: &str, asin: &str) -> (Book, BookFile) {
            let mut book = Book::new(
                ExternalIds {
                    asin: Some(AsinId(asin.into())),
                    ..Default::default()
                },
                title,
                ProfileId::new(),
                RootFolder::new(self.root.to_string_lossy().as_ref()),
            );
            book.authors = vec!["Robin Writer".into()];
            self.db.store.upsert_book(&book).await.unwrap();
            let file = BookFile::missing(book.id);
            self.db.store.upsert_book_file(&file).await.unwrap();
            (book, file)
        }

        async fn orphan(&self, rel: &str) -> PathBuf {
            let path = self.root.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, vec![0u8; 4096]).unwrap();
            self.db
                .store
                .record_library_orphan(&path.to_string_lossy(), 4096, Utc::now(), Utc::now())
                .await
                .unwrap();
            path
        }

        fn worker(&self) -> StorageSweepWorker {
            StorageSweepWorker::new(
                Arc::new(crate::storage::BookStorageSource::new(
                    self.db.store.clone(),
                )),
                self.db.store.clone(),
            )
            .with_root(&self.root)
            .with_pauses(Duration::ZERO, Duration::ZERO)
        }
    }

    #[tokio::test]
    async fn a_book_of_parts_is_one_finding_by_its_folder_and_imports_in_place() {
        let lib = Lib::new().await;
        let (book, file) = lib.book("The Way of Kings", "B003ZWFO7E").await;
        let p1 = lib
            .orphan("Robin_Writer/the-way-of-kings_{asin-B003ZWFO7E}/Part 1.mp3")
            .await;
        let p2 = lib
            .orphan("Robin_Writer/the-way-of-kings_{asin-B003ZWFO7E}/Part 2.mp3")
            .await;
        let w = lib.worker();
        let list = w.orphan_findings().await;
        assert_eq!(list.len(), 1, "{list:?}");
        assert_eq!(list[0].path, p1.to_string_lossy());
        assert_eq!(list[0].files.len(), 2);
        let item = list[0]
            .item
            .as_ref()
            .unwrap_or_else(|| panic!("{:?}", list[0].why));
        assert_eq!(item.label, "The Way of Kings (unabridged, 2 files)");

        let done = w
            .confirm_orphans(&[p1.to_string_lossy().into_owned()], false, "test")
            .await;
        assert!(done[0].imported, "{done:?}");
        let files = lib.db.store.list_book_files(book.id).await.unwrap();
        let edition = files.iter().find(|f| f.id == file.id).unwrap();
        assert!(matches!(edition.status, AcquisitionStatus::Imported { .. }));
        assert_eq!(
            edition.file.as_ref().map(|f| f.path.clone()),
            Some(p1.clone())
        );
        assert!(edition.quality.is_some());
        assert!(edition.media_info.is_some());
        for p in [&p1, &p2] {
            assert!(p.is_file(), "nothing moved");
            assert!(
                lib.db
                    .store
                    .library_file_by_path(&p.to_string_lossy())
                    .await
                    .unwrap()
                    .is_some(),
                "a library_files row for {}",
                p.display()
            );
        }
        assert!(w.orphan_findings().await.is_empty());
        // Several parts: queued for the join once, after the record.
        assert_eq!(crate::convert::times_queued(file.id), 1);
    }

    #[tokio::test]
    async fn the_review_folder_is_skipped_by_default() {
        let lib = Lib::new().await;
        lib.book("Mistborn", "B002GYI9C4").await;
        let path = lib
            .orphan("_review/mistborn_{asin-B002GYI9C4}/mistborn.m4b")
            .await;
        let w = lib.worker();
        assert!(w.orphan_findings().await.is_empty());
        let done = w
            .confirm_orphans(&[path.to_string_lossy().into_owned()], true, "test")
            .await;
        assert!(done.is_empty(), "nothing in a skipped folder is imported");
        let book = lib
            .db
            .store
            .get_book_by_asin(&AsinId("B002GYI9C4".into()))
            .await
            .unwrap()
            .unwrap();
        assert!(book.files.iter().all(|f| f.file.is_none()));
    }

    #[tokio::test]
    async fn a_book_folder_matches_by_title_when_it_has_no_asin() {
        let lib = Lib::new().await;
        lib.book("Elantris", "B000UZQHFK").await;
        lib.orphan("Robin_Writer/01_Elantris/elantris.m4b").await;
        lib.orphan("Robin_Writer/Unknown_Book/unknown.m4b").await;
        let list = lib.worker().orphan_findings().await;
        assert_eq!(list.len(), 2);
        let matched: Vec<&str> = list
            .iter()
            .filter_map(|f| f.item.as_ref().map(|i| i.label.as_str()))
            .collect();
        assert_eq!(matched, ["Elantris (unabridged)"]);
    }

    /// A folder with one M4B beside other audio (SKADI-T-0796 leaves it for a
    /// person): the M4B is the file recorded, whatever the names sort to.
    #[tokio::test]
    async fn one_m4b_beside_other_audio_is_recorded_as_the_book() {
        let lib = Lib::new().await;
        let (book, file) = lib.book("Warbreaker", "B002GYIA9K").await;
        let extra = lib
            .orphan("Robin_Writer/warbreaker_{asin-B002GYIA9K}/Bonus.mp3")
            .await;
        let m4b = lib
            .orphan("Robin_Writer/warbreaker_{asin-B002GYIA9K}/Book.m4b")
            .await;
        // By name, Bonus.mp3 comes first.
        let w = lib.worker();
        let list = w.orphan_findings().await;
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].path, m4b.to_string_lossy(), "the M4B first");
        let done = w
            .confirm_orphans(&[list[0].path.clone()], false, "test")
            .await;
        assert!(done[0].imported, "{done:?}");
        let files = lib.db.store.list_book_files(book.id).await.unwrap();
        let edition = files.iter().find(|f| f.id == file.id).unwrap();
        assert_eq!(
            edition.file.as_ref().map(|f| f.path.clone()),
            Some(m4b.clone())
        );
        assert!(extra.is_file() && m4b.is_file(), "nothing moved");
        // A whole book with extras is left for a person: not queued.
        assert_eq!(crate::convert::times_queued(file.id), 0);
    }

    /// SKADI-T-0798: a single-file book is not queued; confirm all queues each
    /// book of several parts once; nothing is moved by the confirm.
    #[tokio::test]
    async fn confirm_all_queues_each_book_of_parts_once_and_no_single_file() {
        let lib = Lib::new().await;
        let (_, single) = lib.book("Elantris", "B000UZQHFK").await;
        let (_, parts_a) = lib.book("Mistborn", "B002GYI9C4").await;
        let (_, parts_b) = lib.book("Warbreaker", "B002GYIA9K").await;
        lib.orphan("Robin_Writer/elantris_{asin-B000UZQHFK}/elantris.m4b")
            .await;
        let mut on_disk = Vec::new();
        for (folder, asin) in [("mistborn", "B002GYI9C4"), ("warbreaker", "B002GYIA9K")] {
            for part in ["Part 1.mp3", "Part 2.mp3", "Part 3.mp3"] {
                on_disk.push(
                    lib.orphan(&format!("Robin_Writer/{folder}_{{asin-{asin}}}/{part}"))
                        .await,
                );
            }
        }
        let done = lib.worker().confirm_orphans(&[], true, "test").await;
        assert_eq!(done.iter().filter(|d| d.imported).count(), 3, "{done:?}");
        assert_eq!(crate::convert::times_queued(single.id), 0);
        assert_eq!(crate::convert::times_queued(parts_a.id), 1);
        assert_eq!(crate::convert::times_queued(parts_b.id), 1);
        assert!(
            on_disk.iter().all(|p| p.is_file()),
            "the record moved nothing"
        );
    }
}
