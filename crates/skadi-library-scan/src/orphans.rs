//! The library check, part 2 (SKADI-T-0793, initiative COLLIERY-I-0693):
//! files in the library that no row holds are matched and listed, and a person
//! confirms each import.
//!
//! The storage pass lists the files under a domain's folder that no row holds
//! (`library_orphans`). Here each one is matched to the episode, film edition
//! or audiobook edition it belongs to, by the library's own folder and file
//! naming ([`StorageSource::match_orphans`]), and listed with that item, or
//! with "no match" and why.
//!
//! Nothing is imported without a person's confirmation. A confirmed file is
//! matched again, then imported **at the path where it is**
//! ([`StorageSource::import_orphan`]): no copy, no move, no rename, even when
//! the library's naming would put it elsewhere (Dylan, 2026-11-29, note n-1 on
//! COLLIERY-I-0693). The naming path is listed beside the current one, so a
//! difference can be seen before confirming.
//!
//! The folders of [`SKIP_FOLDERS_KEY`] are neither listed nor imported. An
//! audiobook edition of many files is one finding, by its folder.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use skadi_core::MediaKind;
use skadi_store::{LibraryFileRepo, LibraryOrphan};

use crate::check::registered;
use crate::storage::{MatchedItem, StorageSweepWorker, kind_name, record_file};

/// The config key: folders the check skips, relative to the library root,
/// separated by commas or new lines. Default `audiobook/_review`.
pub const SKIP_FOLDERS_KEY: &str = "library.check.skip_folders";

/// The orphans read per page from the store.
const PAGE: i64 = 500;

/// One file, or one audiobook folder, in the library that no row holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finding {
    /// `movie`, `series` or `audiobook`.
    pub kind: String,
    /// The file. For an audiobook of many files, the first of them; confirm
    /// this path.
    pub path: String,
    /// Every file of the finding, `path` first. One for a film or an episode.
    pub files: Vec<String>,
    pub size_bytes: i64,
    /// When the storage pass first met it.
    pub first_seen: DateTime<Utc>,
    /// The item it matches. `None` = no match; `why` says why.
    pub item: Option<MatchedItem>,
    pub why: Option<String>,
}

impl Finding {
    /// Where the naming would put it differs from where it is.
    #[must_use]
    pub fn naming_differs(&self) -> bool {
        self.item
            .as_ref()
            .is_some_and(|i| i.naming_path != Path::new(&self.path))
    }
}

/// What a confirm did with one path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfirmResult {
    pub path: String,
    /// The file is imported now.
    pub imported: bool,
    /// The item's name, when it matched.
    pub label: Option<String>,
    /// Why it was not imported.
    pub reason: Option<String>,
}

/// The place of the one M4B among `files`, when there is exactly one and
/// other files beside it.
fn lone_m4b(files: &[LibraryOrphan]) -> Option<usize> {
    let m4b: Vec<usize> = files
        .iter()
        .enumerate()
        .filter(|(_, f)| {
            Path::new(&f.path)
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("m4b"))
        })
        .map(|(i, _)| i)
        .collect();
    match m4b.as_slice() {
        [one] if files.len() > 1 => Some(*one),
        _ => None,
    }
}

/// The folders to skip, as absolute paths under `library_root`.
#[must_use]
pub fn skip_folders(value: &str, library_root: &Path) -> Vec<PathBuf> {
    value
        .split([',', '\n'])
        .map(str::trim)
        .map(|s| s.trim_matches('/'))
        .filter(|s| !s.is_empty())
        .map(|s| library_root.join(s))
        .collect()
}

fn skipped(path: &Path, skip: &[PathBuf]) -> bool {
    skip.iter().any(|s| path.starts_with(s))
}

/// Every finding of every registered domain, in domain then path order.
pub async fn findings() -> Vec<Finding> {
    let mut out = Vec::new();
    for worker in registered() {
        out.extend(worker.orphan_findings().await);
    }
    out
}

/// Import the findings named by `paths`, or every matched finding when `all`
/// is set. Each is matched again first: a path that is no longer a finding,
/// or that matches nothing, is not imported, and says why.
pub async fn confirm(paths: &[String], all: bool, by: &str) -> Vec<ConfirmResult> {
    let mut out = Vec::new();
    let mut wanted: Vec<String> = paths.to_vec();
    for worker in registered() {
        let done = worker.confirm_orphans(&wanted, all, by).await;
        wanted.retain(|p| !done.iter().any(|d| &d.path == p));
        out.extend(done);
    }
    out.extend(wanted.into_iter().map(not_listed));
    out
}

fn not_listed(path: String) -> ConfirmResult {
    ConfirmResult {
        path,
        imported: false,
        label: None,
        reason: Some(
            "not in the list of files waiting: imported already, gone, or in a skipped folder"
                .into(),
        ),
    }
}

impl StorageSweepWorker {
    /// The library root: the parent of the domain's folder.
    fn library_root(folder: &Path) -> PathBuf {
        folder
            .parent()
            .map_or_else(|| folder.to_path_buf(), Path::to_path_buf)
    }

    async fn skip_list(&self, folder: &Path) -> Vec<PathBuf> {
        let value = self
            .config(SKIP_FOLDERS_KEY)
            .await
            .unwrap_or_else(|| "audiobook/_review".into());
        skip_folders(&value, &Self::library_root(folder))
    }

    /// The orphans under this domain's folder, minus the skipped ones.
    async fn orphans_here(&self, folder: &Path) -> Vec<LibraryOrphan> {
        let skip = self.skip_list(folder).await;
        let mut out = Vec::new();
        let mut offset = 0;
        loop {
            let page = match self.store.list_library_orphans(PAGE, offset).await {
                Ok(page) => page,
                Err(e) => {
                    tracing::warn!(error = %e, "library check: orphans not read");
                    break;
                }
            };
            let n = page.len();
            out.extend(page.into_iter().filter(|o| {
                let p = Path::new(&o.path);
                p.starts_with(folder) && !skipped(p, &skip)
            }));
            if (n as i64) < PAGE {
                break;
            }
            offset += PAGE;
        }
        out
    }

    /// This domain's findings, matched now, in path order.
    pub async fn orphan_findings(&self) -> Vec<Finding> {
        let (folder, _) = self.folder().await;
        let kind = self.source.kind();
        let orphans = self.orphans_here(&folder).await;
        // An audiobook edition of many files is one finding, by its folder.
        let mut groups: BTreeMap<String, Vec<LibraryOrphan>> = BTreeMap::new();
        for o in orphans {
            let key = if kind == MediaKind::Audiobook {
                Path::new(&o.path)
                    .parent()
                    .map_or_else(|| o.path.clone(), |p| p.to_string_lossy().into_owned())
            } else {
                o.path.clone()
            };
            groups.entry(key).or_default().push(o);
        }
        let mut list: Vec<Finding> = groups
            .into_values()
            .map(|mut files| {
                files.sort_by(|a, b| a.path.cmp(&b.path));
                // An audiobook folder with one M4B beside other audio is that
                // M4B and its extras: record the M4B, so the book is the whole
                // book. The join of SKADI-T-0796 leaves such a folder alone,
                // and this keeps it so.
                if let Some(at) = lone_m4b(&files) {
                    let m4b = files.remove(at);
                    files.insert(0, m4b);
                }
                Finding {
                    kind: kind_name(kind).to_string(),
                    path: files[0].path.clone(),
                    size_bytes: files.iter().map(|f| f.size_bytes).sum(),
                    first_seen: files
                        .iter()
                        .map(|f| f.first_seen)
                        .min()
                        .unwrap_or_else(Utc::now),
                    files: files.into_iter().map(|f| f.path).collect(),
                    item: None,
                    why: None,
                }
            })
            .collect();
        let paths: Vec<PathBuf> = list.iter().map(|f| PathBuf::from(&f.path)).collect();
        match self.source.match_orphans(&folder, &paths).await {
            Ok(matches) => {
                for (f, m) in list.iter_mut().zip(matches) {
                    f.item = m.item;
                    f.why = m.why;
                }
            }
            Err(e) => {
                for f in &mut list {
                    f.why = Some(format!("could not match: {e}"));
                }
            }
        }
        list
    }

    /// Import this domain's findings named by `paths`, or each matched one
    /// when `all` is set, matching them again first. Paths that are not this
    /// domain's findings are left out of the answer.
    pub async fn confirm_orphans(
        &self,
        paths: &[String],
        all: bool,
        by: &str,
    ) -> Vec<ConfirmResult> {
        let mut out = Vec::new();
        for finding in self.orphan_findings().await {
            let asked = (all && finding.item.is_some()) || paths.contains(&finding.path);
            if asked {
                out.push(self.confirm_finding(&finding, by).await);
            }
        }
        out
    }

    async fn confirm_finding(&self, finding: &Finding, by: &str) -> ConfirmResult {
        let refused = |reason: String| ConfirmResult {
            path: finding.path.clone(),
            imported: false,
            label: finding.item.as_ref().map(|i| i.label.clone()),
            reason: Some(reason),
        };
        let Some(item) = &finding.item else {
            return refused(format!(
                "no match: {}",
                finding.why.as_deref().unwrap_or("no item")
            ));
        };
        let (folder, _) = self.folder().await;
        let path = Path::new(&finding.path);
        match self.source.import_orphan(&folder, path).await {
            Ok(done) => {
                // The storage row of each file: it also takes the file off the
                // list of orphans.
                for f in &done.files {
                    record_file(&self.store, self.source.kind(), &item.acquirable_refs[0], f).await;
                }
                tracing::info!(
                    kind = %finding.kind,
                    item = %done.label,
                    path = %finding.path,
                    naming_path = %item.naming_path.display(),
                    naming_differs = finding.naming_differs(),
                    by,
                    "library check: imported in place"
                );
                ConfirmResult {
                    path: finding.path.clone(),
                    imported: true,
                    label: Some(done.label),
                    reason: None,
                }
            }
            Err(e) => {
                tracing::warn!(kind = %finding.kind, path = %finding.path, error = %e,
                    "library check: import refused");
                refused(e.to_string())
            }
        }
    }
}

/// The number of a `{tag-123}` style id in a folder name: `{tmdb-91997}`,
/// `[tvdbid-1]`, `tmdb-603`. `None` when there is none.
#[must_use]
pub fn tag_id(name: &str, tag: &str) -> Option<u64> {
    let lower = name.to_ascii_lowercase();
    let mut rest = lower.as_str();
    while let Some(at) = rest.find(tag) {
        let after = &rest[at + tag.len()..];
        let after = after.strip_prefix("id").unwrap_or(after);
        let after = after.trim_start_matches(['-', '_', ':', ' ']);
        let digits: String = after.chars().take_while(char::is_ascii_digit).collect();
        if let Ok(n) = digits.parse() {
            return Some(n);
        }
        rest = &rest[at + tag.len()..];
    }
    None
}

/// The year in a folder name, `(2023)` or `_(2023)_`.
#[must_use]
pub fn year_in(name: &str) -> Option<u16> {
    let bytes = name.as_bytes();
    (0..bytes.len().saturating_sub(5)).find_map(|i| {
        if bytes[i] != b'(' || bytes[i + 5] != b')' {
            return None;
        }
        name[i + 1..i + 5].parse().ok()
    })
}

/// A name for comparing: tags (`{…}`, `[…]`) and the year dropped, every run
/// of non-letters and non-digits made one space, lower case. Both
/// `pluto_(2023)_{tmdb-91997}` and `Pluto` give `pluto`.
#[must_use]
pub fn plain_name(name: &str) -> String {
    let mut out = String::new();
    let mut depth = 0usize;
    let year = year_in(name).map(|y| format!("({y})"));
    let name = match &year {
        Some(y) => name.replace(y.as_str(), " "),
        None => name.to_string(),
    };
    for c in name.chars() {
        match c {
            '{' | '[' => depth += 1,
            '}' | ']' => depth = depth.saturating_sub(1),
            _ if depth > 0 => {}
            c if c.is_alphanumeric() => out.extend(c.to_lowercase()),
            _ => {
                if !out.ends_with(' ') {
                    out.push(' ');
                }
            }
        }
    }
    out.trim().to_string()
}

/// The first folder of `path` under `folder`: the series, film or author
/// folder. `None` for a file directly in `folder`.
#[must_use]
pub fn first_folder(folder: &Path, path: &Path) -> Option<String> {
    let rel = path.strip_prefix(folder).ok()?;
    let mut parts = rel.components();
    let first = parts.next()?;
    // A file directly under the folder has no folder of its own.
    parts.next()?;
    Some(first.as_os_str().to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_compared_without_tags_year_or_separators() {
        assert_eq!(plain_name("pluto_(2023)_{tmdb-91997}"), "pluto");
        assert_eq!(plain_name("Pluto"), "pluto");
        assert_eq!(plain_name("12-monkeys_(2015)_{tmdb-60948}"), "12 monkeys");
        assert_eq!(
            plain_name("The Way of Kings [B003ZWFO7E]"),
            "the way of kings"
        );
        assert_eq!(year_in("pluto_(2023)_{tmdb-91997}"), Some(2023));
        assert_eq!(year_in("pluto"), None);
        assert_eq!(tag_id("pluto_(2023)_{tmdb-91997}", "tmdb"), Some(91997));
        assert_eq!(tag_id("x [tvdbid-42]", "tvdb"), Some(42));
        assert_eq!(tag_id("x (2023)", "tmdb"), None);
    }

    #[test]
    fn skip_folders_are_read_from_the_setting() {
        let root = Path::new("/library");
        assert_eq!(
            skip_folders("audiobook/_review, movie/_tmp/,\n", root),
            vec![
                PathBuf::from("/library/audiobook/_review"),
                PathBuf::from("/library/movie/_tmp")
            ]
        );
        assert!(skip_folders("", root).is_empty());
        let skip = skip_folders("audiobook/_review", root);
        assert!(skipped(
            Path::new("/library/audiobook/_review/a/b.mp3"),
            &skip
        ));
        assert!(!skipped(
            Path::new("/library/audiobook/_reviewed/b.mp3"),
            &skip
        ));
    }

    #[test]
    fn the_first_folder_under_the_domain_folder() {
        let f = Path::new("/library/television");
        assert_eq!(
            first_folder(
                f,
                Path::new("/library/television/pluto_(2023)/Season_01/a.mkv")
            ),
            Some("pluto_(2023)".into())
        );
        assert_eq!(
            first_folder(f, Path::new("/library/television/a.mkv")),
            None
        );
    }
}
