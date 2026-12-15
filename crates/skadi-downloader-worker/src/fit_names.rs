//! Names that fit the file system (SKADI-T-0803).
//!
//! APFS, ext4 and btrfs cap one file or folder name at 255 bytes. A torrent
//! can hold longer names (long audiobook titles), and librqbit then fails the
//! add with "File name too long (os error 36)".
//!
//! The worker gives librqbit a storage ([`storage_factory`]) that writes each
//! file under a name that fits: a name over the limit is cut on a UTF-8
//! character boundary, keeps its extension, and gets ` ~N` when the cut name is
//! already taken in its folder. Names that fit are unchanged. The mapping is a
//! pure function of the torrent's file list, so the storage, a restart and the
//! file list the worker reports ([`fit_paths`]) all give the same names.

use std::collections::{HashMap, HashSet};
use std::io::IoSlice;
use std::path::{Component, Path, PathBuf};

use librqbit::storage::filesystem::FilesystemStorageFactory;
use librqbit::storage::{BoxStorageFactory, StorageFactory, StorageFactoryExt, TorrentStorage};
use librqbit::{ManagedTorrentShared, TorrentMetadata};

/// The longest name, in bytes, of one file or folder (APFS, ext4, btrfs).
pub const NAME_MAX_BYTES: usize = 255;

/// The longest extension (with its dot) kept as an extension. A longer tail
/// after the last dot is part of the name.
const MAX_EXT_BYTES: usize = 16;

/// The longest prefix of `s` that is at most `max` bytes and ends on a
/// character boundary.
fn cut(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// `name` split into its stem and its extension (with the dot). A folder has
/// no extension.
fn split_ext(name: &str, is_dir: bool) -> (&str, &str) {
    if is_dir {
        return (name, "");
    }
    match name.rfind('.') {
        Some(i) if i > 0 && name.len() - i <= MAX_EXT_BYTES && name.len() - i > 1 => {
            (&name[..i], &name[i..])
        }
        _ => (name, ""),
    }
}

/// `stem` cut so that `stem + suffix + ext` fits in `max` bytes.
fn build(stem: &str, suffix: &str, ext: &str, max: usize) -> String {
    let room = max.saturating_sub(suffix.len() + ext.len());
    let mut s = cut(stem, room).trim_end().to_string();
    if s.is_empty() {
        s = cut(stem, room).to_string();
    }
    format!("{s}{suffix}{ext}")
}

/// `name` shortened to at most `max` bytes, keeping the extension of a file.
/// A name that fits is returned unchanged.
#[must_use]
pub fn fit_name(name: &str, max: usize, is_dir: bool) -> String {
    if name.len() <= max {
        return name.to_string();
    }
    let (stem, ext) = split_ext(name, is_dir);
    build(stem, "", ext, max)
}

/// Each path (its components, as the torrent lists them) with every name over
/// `max` bytes shortened, and names kept unique within each folder. Paths whose
/// names all fit are unchanged. Deterministic: the same list gives the same
/// result.
#[must_use]
pub fn fit_paths(paths: &[Vec<String>], max: usize) -> Vec<Vec<String>> {
    // The children of each folder (by its original path), in first-seen order,
    // and whether each one is a folder.
    let mut children: HashMap<&[String], Vec<(&str, bool)>> = HashMap::new();
    let mut seen: HashSet<(&[String], &str)> = HashSet::new();
    for p in paths {
        for (depth, name) in p.iter().enumerate() {
            let parent = &p[..depth];
            if seen.insert((parent, name.as_str())) {
                let is_dir = depth + 1 < p.len();
                children
                    .entry(parent)
                    .or_default()
                    .push((name.as_str(), is_dir));
            }
        }
    }

    // The new name of each child of each folder.
    let mut renamed: HashMap<(&[String], &str), String> = HashMap::new();
    for (parent, kids) in &children {
        // Names that fit keep their name, so they are taken first.
        let mut taken: HashSet<String> = kids
            .iter()
            .filter(|(n, _)| n.len() <= max)
            .map(|(n, _)| n.to_lowercase())
            .collect();
        for (name, is_dir) in kids.iter().filter(|(n, _)| n.len() > max) {
            let (stem, ext) = split_ext(name, *is_dir);
            let mut candidate = build(stem, "", ext, max);
            let mut n = 1;
            while taken.contains(&candidate.to_lowercase()) {
                candidate = build(stem, &format!(" ~{n}"), ext, max);
                n += 1;
            }
            taken.insert(candidate.to_lowercase());
            renamed.insert((parent, name), candidate);
        }
    }

    paths
        .iter()
        .map(|p| {
            p.iter()
                .enumerate()
                .map(|(depth, name)| {
                    renamed
                        .get(&(&p[..depth], name.as_str()))
                        .cloned()
                        .unwrap_or_else(|| name.clone())
                })
                .collect()
        })
        .collect()
}

fn components_of(p: &Path) -> Vec<String> {
    p.components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect()
}

fn path_of(components: &[String]) -> PathBuf {
    components.iter().collect()
}

/// The storage factory the worker's session uses: librqbit's file system
/// storage, with names that fit. Session persistence accepts it, because it
/// reports itself as the file system storage it wraps.
#[must_use]
pub fn storage_factory() -> BoxStorageFactory {
    FitNamesStorageFactory.boxed()
}

#[derive(Clone, Copy, Default)]
struct FitNamesStorageFactory;

impl StorageFactory for FitNamesStorageFactory {
    type Storage = FitNamesStorage;

    fn create(
        &self,
        shared: &ManagedTorrentShared,
        metadata: &TorrentMetadata,
    ) -> anyhow::Result<FitNamesStorage> {
        let inner: Box<dyn TorrentStorage> =
            Box::new(FilesystemStorageFactory::default().create(shared, metadata)?);
        Ok(FitNamesStorage {
            inner,
            files: Vec::new(),
            dirs: HashMap::new(),
        })
    }

    fn is_type_id(&self, type_id: std::any::TypeId) -> bool {
        type_id == std::any::TypeId::of::<Self>()
            || FilesystemStorageFactory::default().is_type_id(type_id)
    }

    fn clone_box(&self) -> BoxStorageFactory {
        self.boxed()
    }
}

/// librqbit's file system storage, given the torrent's file list with names
/// that fit. librqbit names files by their original names only when it removes
/// them; those names are mapped here.
struct FitNamesStorage {
    inner: Box<dyn TorrentStorage>,
    /// The name on disk of each file, by file id.
    files: Vec<PathBuf>,
    /// The name on disk of each folder, by its original name.
    dirs: HashMap<PathBuf, PathBuf>,
}

impl TorrentStorage for FitNamesStorage {
    fn init(
        &mut self,
        shared: &ManagedTorrentShared,
        metadata: &TorrentMetadata,
    ) -> anyhow::Result<()> {
        let original: Vec<Vec<String>> = metadata
            .file_infos
            .iter()
            .map(|fi| components_of(&fi.relative_filename))
            .collect();
        let fitted = fit_paths(&original, NAME_MAX_BYTES);
        let mut dirs = HashMap::new();
        for (o, f) in original.iter().zip(&fitted) {
            for depth in 1..o.len() {
                dirs.insert(path_of(&o[..depth]), path_of(&f[..depth]));
            }
        }
        let files: Vec<PathBuf> = fitted.iter().map(|f| path_of(f)).collect();
        if original != fitted {
            tracing::info!(
                info_hash = ?shared.info_hash,
                renamed = original.iter().zip(&fitted).filter(|(o, f)| o != f).count(),
                "file names too long for the file system are shortened on disk"
            );
        }
        let mapped = TorrentMetadata {
            info: metadata.info.clone(),
            torrent_bytes: metadata.torrent_bytes.clone(),
            info_bytes: metadata.info_bytes.clone(),
            file_infos: metadata
                .file_infos
                .iter()
                .zip(&files)
                .map(|(fi, name)| {
                    let mut fi = fi.clone();
                    fi.relative_filename = name.clone();
                    fi
                })
                .collect(),
        };
        self.inner.init(shared, &mapped)?;
        self.files = files;
        self.dirs = dirs;
        Ok(())
    }

    fn pread_exact(&self, file_id: usize, offset: u64, buf: &mut [u8]) -> anyhow::Result<()> {
        self.inner.pread_exact(file_id, offset, buf)
    }

    fn pwrite_all(&self, file_id: usize, offset: u64, buf: &[u8]) -> anyhow::Result<()> {
        self.inner.pwrite_all(file_id, offset, buf)
    }

    fn pwrite_all_vectored(
        &self,
        file_id: usize,
        offset: u64,
        bufs: [IoSlice<'_>; 2],
    ) -> anyhow::Result<usize> {
        self.inner.pwrite_all_vectored(file_id, offset, bufs)
    }

    fn remove_file(&self, file_id: usize, filename: &Path) -> anyhow::Result<()> {
        let name = self.files.get(file_id).map_or(filename, PathBuf::as_path);
        self.inner.remove_file(file_id, name)
    }

    fn remove_directory_if_empty(&self, path: &Path) -> anyhow::Result<()> {
        let name = self.dirs.get(path).map_or(path, PathBuf::as_path);
        self.inner.remove_directory_if_empty(name)
    }

    fn ensure_file_length(&self, file_id: usize, length: u64) -> anyhow::Result<()> {
        self.inner.ensure_file_length(file_id, length)
    }

    fn take(&self) -> anyhow::Result<Box<dyn TorrentStorage>> {
        Ok(Box::new(Self {
            inner: self.inner.take()?,
            files: self.files.clone(),
            dirs: self.dirs.clone(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn a_name_that_fits_is_unchanged() {
        let name = format!("{}.m4b", "a".repeat(251));
        assert_eq!(name.len(), 255);
        assert_eq!(fit_name(&name, NAME_MAX_BYTES, false), name);
        let paths = vec![p(&["Book", "Chapter 01.mp3"])];
        assert_eq!(fit_paths(&paths, NAME_MAX_BYTES), paths);
    }

    #[test]
    fn a_long_name_is_cut_and_keeps_its_extension() {
        let name = format!("{}.m4b", "a".repeat(296));
        assert_eq!(name.len(), 300);
        let fitted = fit_name(&name, NAME_MAX_BYTES, false);
        assert_eq!(fitted.len(), NAME_MAX_BYTES);
        assert!(fitted.ends_with(".m4b"));
        assert!(fitted.starts_with("aaaa"));
    }

    #[test]
    fn a_folder_name_is_cut_without_an_extension() {
        let name = format!("{}.Vol. 1", "a".repeat(300));
        let fitted = fit_name(&name, NAME_MAX_BYTES, true);
        assert_eq!(fitted, "a".repeat(NAME_MAX_BYTES));
    }

    #[test]
    fn a_multi_byte_name_is_cut_on_a_character_boundary() {
        // "é" is 2 bytes, "語" is 3: no cut point lines up with 255 - 4.
        let name = format!("{}.mp3", "語é".repeat(70));
        assert!(name.len() > NAME_MAX_BYTES);
        let fitted = fit_name(&name, NAME_MAX_BYTES, false);
        assert!(fitted.len() <= NAME_MAX_BYTES);
        assert!(fitted.ends_with(".mp3"));
        // A valid String, and a prefix of the original stem.
        let stem = fitted.trim_end_matches(".mp3");
        assert!(name.starts_with(stem));
        assert!(fitted.len() > NAME_MAX_BYTES - 5, "cut no more than needed");
    }

    #[test]
    fn two_names_that_cut_the_same_stay_distinct() {
        let a = format!("{} part one.mp3", "x".repeat(300));
        let b = format!("{} part two.mp3", "x".repeat(300));
        let paths = vec![p(&["Book", &a]), p(&["Book", &b])];
        let fitted = fit_paths(&paths, NAME_MAX_BYTES);
        let (fa, fb) = (&fitted[0][1], &fitted[1][1]);
        assert_ne!(fa, fb);
        for f in [fa, fb] {
            assert!(f.len() <= NAME_MAX_BYTES);
            assert!(f.ends_with(".mp3"));
        }
        assert_eq!(fitted[0][0], "Book");
        // Same input, same names.
        assert_eq!(fit_paths(&paths, NAME_MAX_BYTES), fitted);
    }

    #[test]
    fn a_cut_name_does_not_take_the_name_of_a_file_that_fits() {
        let long = format!("{}.mp3", "y".repeat(300));
        let short = fit_name(&long, NAME_MAX_BYTES, false);
        let paths = vec![p(&[&long]), p(&[&short])];
        let fitted = fit_paths(&paths, NAME_MAX_BYTES);
        assert_eq!(fitted[1][0], short, "the name that fits keeps it");
        assert_ne!(fitted[0][0], short);
        assert!(fitted[0][0].len() <= NAME_MAX_BYTES);
    }

    #[test]
    fn a_long_folder_is_renamed_the_same_for_each_file_in_it() {
        let dir = "d".repeat(300);
        let paths = vec![p(&[&dir, "01.mp3"]), p(&[&dir, "02.mp3"])];
        let fitted = fit_paths(&paths, NAME_MAX_BYTES);
        assert_eq!(fitted[0][0], fitted[1][0]);
        assert_eq!(fitted[0][0].len(), NAME_MAX_BYTES);
        assert_eq!(fitted[0][1], "01.mp3");
        assert_eq!(fitted[1][1], "02.mp3");
    }
}
