//! `EpisodeMatcher` — `AcquirableMatcher` for the television domain (SKADI-T-0270).
//!
//! Constructed **per acquire run** with a snapshot of the run's [`Series`] + its
//! [`Episode`] rows. `match_file` re-parses each source filename with
//! [`parse_tv`] (the shared importer hands us the *movie* parse, which has no
//! episode info) and maps it to the episode(s) it satisfies:
//! - **single** `S01E05` → one episode,
//! - **season pack** → handled for free: the importer calls `match_file` once
//!   per file in the download, so each episode file matches independently,
//! - **multi-episode** `S01E05E06` (one file, several episodes) → one match per
//!   episode, same dest, `Overwrite` so each is recorded,
//! - **anime absolute** (`- 134`) → matched on `absolute_number`,
//! - **daily** (`2024-03-01`) → matched on `air_date`.
//!
//! With an [`UpgradeRule`] (SKADI-T-0805), an episode the library already holds
//! is replaced only when the file ranks above the held copy under the series'
//! quality profile; otherwise the file is kept out with a reason
//! ([`FileDisposition::Keep`]). Missing episodes are always placed.
//!
//! No async, no DB, no global state — exhaustively unit-testable.

use std::path::{Path, PathBuf};

use skadi_core::{AcquisitionStatus, EpisodeId, QualityId};
use skadi_importer::{
    AcquirableMatch, AcquirableMatcher, CollisionPolicy, CompletedDownload, FileDisposition,
};
use skadi_quality::{
    CustomFormat, ParsedRelease, QualityDefinition, QualityProfile, ReleaseMeta, parse, parse_tv,
};

/// Minimum title coverage for a file to be accepted as this series
/// (SKADI-T-0445); mirrors the hunter's decide-side threshold.
const MIN_TITLE_COVERAGE: f32 = 0.6;

use crate::episode::Episode;
use crate::naming::{EpisodeNaming, SeriesNaming};
use crate::series::Series;

/// How an import judges a file against the copy the library holds
/// (SKADI-T-0805): the series' quality profile, the quality definitions and the
/// custom formats the hunter ranks upgrades with.
#[derive(Clone, Debug)]
pub struct UpgradeRule {
    pub profile: QualityProfile,
    pub definitions: Vec<QualityDefinition>,
    pub formats: Vec<CustomFormat>,
    /// The episode the run is for, when it is one episode: the hunter already
    /// chose its release as an upgrade (or the operator picked it), so its file
    /// is not judged again.
    pub exempt: Option<EpisodeId>,
}

/// A file's quality and custom-format score, as an import reads them.
struct Candidate {
    quality: Option<QualityId>,
    score: i32,
}

impl UpgradeRule {
    /// The file's quality and score: from its own name, else from the
    /// download's folder (a pack's files often carry no quality tokens; the
    /// folder is the release name the hunter scored).
    fn candidate(&self, source: &Path, completed: &CompletedDownload) -> Candidate {
        let file_name = source
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_string();
        let folder = skadi_importer::download_root_name(completed);
        let names = std::iter::once(file_name).chain(folder);
        let meta = ReleaseMeta {
            size_bytes: None,
            indexer_flags: &[],
        };
        for name in names {
            let parsed = parse(&name);
            if let Some(q) = skadi_quality::to_quality(&parsed, &self.definitions) {
                let score = skadi_quality::aggregate_score(
                    &self.profile.formats,
                    &self.formats,
                    &name,
                    &parsed,
                    &meta,
                );
                return Candidate {
                    quality: Some(q.id),
                    score,
                };
            }
        }
        Candidate {
            quality: None,
            score: 0,
        }
    }

    fn quality_name(&self, id: Option<QualityId>) -> String {
        id.and_then(|id| self.definitions.iter().find(|d| d.id == id))
            .map_or_else(|| "unknown quality".to_string(), |d| d.name.clone())
    }

    /// Why `ep`'s held file stays, or `None` when `file` replaces it.
    fn keep_reason(&self, ep: &Episode, file: &Candidate) -> Option<String> {
        let (held, held_score) = held_quality(ep);
        let candidate = file.quality.unwrap_or(skadi_quality::UNKNOWN_QUALITY_ID);
        if self
            .profile
            .ranks_above(candidate, file.score, held, held_score)
        {
            return None;
        }
        let code = format!("S{:02}E{:02}", ep.season, ep.number);
        if !self.profile.upgrade_allowed {
            return Some(format!(
                "kept {code}: the library has it and the profile allows no upgrades"
            ));
        }
        let with_score = |name: String, score: i32| {
            if score == 0 {
                name
            } else {
                format!("{name}, score {score}")
            }
        };
        Some(format!(
            "kept {code}: the library copy ({}) is as good as or better than this file ({})",
            with_score(self.quality_name(held), held_score),
            with_score(self.quality_name(file.quality), file.score),
        ))
    }
}

/// The quality and format score recorded for an episode's file.
fn held_quality(ep: &Episode) -> (Option<QualityId>, i32) {
    match &ep.status {
        AcquisitionStatus::Imported { quality, score, .. } => (Some(*quality), *score),
        _ => (ep.quality, ep.format_score),
    }
}

/// Domain-supplied matcher built per acquire run.
pub struct EpisodeMatcher {
    series: Series,
    episodes: Vec<Episode>,
    naming: SeriesNaming,
    /// `None`: every held episode the file names is replaced (library import,
    /// orphan adoption).
    upgrade: Option<UpgradeRule>,
}

impl EpisodeMatcher {
    /// Build from a per-run snapshot with the **default** naming templates.
    #[must_use]
    pub fn new(series: Series, episodes: Vec<Episode>) -> Self {
        Self::with_naming(series, episodes, SeriesNaming::default())
    }

    /// Build with explicit (operator-configured) naming templates.
    #[must_use]
    pub fn with_naming(series: Series, episodes: Vec<Episode>, naming: SeriesNaming) -> Self {
        Self {
            series,
            episodes,
            naming,
            upgrade: None,
        }
    }

    /// Replace a held episode only when the file ranks above it (SKADI-T-0805).
    #[must_use]
    pub fn with_upgrade_rule(mut self, rule: UpgradeRule) -> Self {
        self.upgrade = Some(rule);
        self
    }

    /// Is this parsed file plausibly *this* series (SKADI-T-0445)?
    ///
    /// Sonarr matches a download to a series by title (or a series id in the
    /// name) before it looks at season/episode numbers; skadi only checked the
    /// numbers, so a file from another show whose SxxEyy happened to exist here
    /// was imported under it. A file whose name carries no title at all is
    /// accepted — the importer only reaches this matcher for a download this
    /// series requested, and manual imports of bare `S01E01.mkv` must still work.
    fn is_this_series(&self, p: &ParsedRelease) -> bool {
        let Some(title) = p.title.as_deref() else {
            return true;
        };
        let relevance =
            skadi_quality::title_relevance(std::slice::from_ref(&self.series.title), title);
        relevance.coverage >= MIN_TITLE_COVERAGE
    }

    /// Does the download's own top-level folder name this series
    /// (SKADI-T-0591)? The fallback for a file whose own name abbreviates the
    /// show. A folder with no parsable title does not vouch for anything.
    fn download_folder_is_this_series(&self, completed: &CompletedDownload) -> bool {
        let Some(folder) = skadi_importer::download_root_name(completed) else {
            return false;
        };
        let fp = parse_tv(&folder);
        fp.title.is_some() && self.is_this_series(&fp)
    }

    /// Which of this series' episodes does the parsed release satisfy?
    fn resolve<'a>(&'a self, p: &ParsedRelease) -> Vec<&'a Episode> {
        // Anime absolute numbering takes precedence when present.
        if !p.absolute.is_empty() {
            return self
                .episodes
                .iter()
                .filter(|e| e.absolute_number.is_some_and(|a| p.absolute.contains(&a)))
                .collect();
        }
        // Daily (date-keyed) when there's an air date and no SxxEyy.
        if p.episodes.is_empty()
            && let Some(date) = p
                .air_date
                .as_deref()
                .and_then(|s| chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").ok())
        {
            return self
                .episodes
                .iter()
                .filter(|e| e.air_date == Some(date))
                .collect();
        }
        // Standard seasonal numbering (single or multi-episode).
        if let Some(season) = p.season
            && !p.episodes.is_empty()
        {
            let canonical: Vec<&Episode> = self
                .episodes
                .iter()
                .filter(|e| e.season == season && p.episodes.contains(&e.number))
                .collect();
            if !canonical.is_empty() {
                return canonical;
            }
            // Scene numbering fallback (SKADI-T-0273). Some scene groups number
            // by their own scheme rather than the metadata provider's — a
            // two-part premiere aired as one episode is numbered S01E01+S01E02 by
            // the scene and S01E01 canonically, and long-running shows drift by
            // a whole episode after a special is counted differently.
            //
            // Tried **only after** canonical numbering finds nothing, never
            // before: where both would match, the provider's numbering is the
            // one the library is organised by, and preferring scene numbers
            // would file an episode under the wrong name. The scene numbers are
            // populated per episode by the metadata sync, so a series with none
            // simply falls through to the empty result it produced before.
            return self
                .episodes
                .iter()
                .filter(|e| {
                    e.scene_season == Some(season)
                        && e.scene_episode.is_some_and(|n| p.episodes.contains(&n))
                })
                .collect();
        }
        // A bare season pack name with no episode number can't map to one episode;
        // the individual files inside the pack match on their own calls.
        Vec::new()
    }

    /// Canonical destination for placing `source` as one **explicit** `episode`
    /// of this series — used by library-import's manual mapper (SKADI-T-0324),
    /// where the operator picks the (season, episode) directly instead of the
    /// matcher resolving it from the filename. `resolution` feeds the quality
    /// token in the name when known.
    pub fn dest_for(&self, source: &Path, episode: &Episode, resolution: Option<&str>) -> PathBuf {
        let nums = [episode.number];
        let air = episode.air_date.map(|d| d.format("%Y-%m-%d").to_string());
        let naming = EpisodeNaming {
            series_title: &self.series.title,
            year: self.series.year,
            tmdb: self.series.external_ids.tmdb.as_ref().map(|t| t.0),
            season: episode.season,
            episodes: &nums,
            absolute: episode.absolute_number,
            air_date: air.as_deref(),
            episode_title: episode.title.as_deref(),
            quality: resolution,
            series_type: self.series.series_type,
        };
        self.naming
            .path(&self.series.root_folder.path, &naming, source)
    }

    fn dest(&self, source: &Path, p: &ParsedRelease, targets: &[&Episode]) -> PathBuf {
        let first = targets[0];
        let nums: Vec<u16> = targets.iter().map(|e| e.number).collect();
        let air = first.air_date.map(|d| d.format("%Y-%m-%d").to_string());
        let naming = EpisodeNaming {
            series_title: &self.series.title,
            year: self.series.year,
            tmdb: self.series.external_ids.tmdb.as_ref().map(|t| t.0),
            season: first.season,
            episodes: &nums,
            absolute: first.absolute_number,
            air_date: air.as_deref(),
            episode_title: first.title.as_deref(),
            quality: p.resolution.as_deref(),
            series_type: self.series.series_type,
        };
        self.naming
            .path(&self.series.root_folder.path, &naming, source)
    }
}

impl EpisodeMatcher {
    /// The matches for `source`, or why there are none (SKADI-T-0588). One
    /// function for both, so the reason a rejection gives is the rule that
    /// rejected it.
    fn decide(
        &self,
        source: &Path,
        completed: &CompletedDownload,
    ) -> Result<FileDisposition, String> {
        if skadi_importer::looks_like_sample(source) {
            return Err("a sample, not an episode".into());
        }
        // Only a video container can be an episode (SKADI-T-0591). A pack's
        // per-episode PNG screencaps (`s13e01 ….png`) parsed to a valid episode
        // code, were placed as the episodes, and superseded — deleted — the
        // real files already in the library.
        if !skadi_importer::is_video_file(source) {
            return Err("not a video file".into());
        }
        let name = source
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        let mut p = parse_tv(name);
        // The file must actually belong to this series (SKADI-T-0445). Sonarr
        // checks the series title before importing; without this a mis-grabbed
        // `The.Wire.S01E01` was placed as Game of Thrones S01E01, because the
        // season/episode numbers matched an episode row and nothing else was
        // checked. Season/episode identity is `resolve`'s job; this is identity of
        // the *show*.
        //
        // A file that names the show by an abbreviation the title check cannot
        // score (`MST3K s13e01 ….mkv`) is judged by its download's own folder
        // instead (SKADI-T-0591): the release folder carries the full title, and
        // the download was already accepted for this series by the identity gate.
        if !self.is_this_series(&p) && !self.download_folder_is_this_series(completed) {
            return Err(format!(
                "the title does not match the series {}",
                self.series.title
            ));
        }
        // A file whose name carries no episode at all (`info[EZTVx.to].mkv`, the
        // Rick and Morty S09E05 download of 2026-09-14) takes its episode from
        // the download's folder, but only when the download holds no other
        // video: in a pack, one folder name cannot say which file is which
        // (SKADI-T-0588).
        if names_no_episode(&p)
            && let Some(fp) = self.single_video_folder_parse(completed)
        {
            p = fp;
        }
        let targets = self.resolve(&p);
        if targets.is_empty() {
            return Err(match (p.season, p.episodes.as_slice()) {
                _ if names_no_episode(&p) => "no episode number in the name".to_string(),
                (Some(s), eps) => format!(
                    "{} has no episode {}",
                    self.series.title,
                    eps.iter()
                        .map(|e| format!("S{s:02}E{e:02}"))
                        .collect::<Vec<_>>()
                        .join("+")
                ),
                _ => format!("{} has no episode with that number", self.series.title),
            });
        }
        let dest = self.dest(source, &p, &targets);
        // A multi-episode file satisfies several acquirables at one path; Overwrite
        // so each placement (a hardlink to the same inode) records its episode.
        let multi = targets.len() > 1;
        // Keep each held episode the file does not beat (SKADI-T-0805). The
        // rest are placed: missing ones always, held ones as upgrades.
        let mut kept = Vec::new();
        let placed: Vec<&Episode> = match &self.upgrade {
            None => targets.clone(),
            Some(rule) => {
                let file = rule.candidate(source, completed);
                targets
                    .iter()
                    .copied()
                    .filter(|ep| {
                        if ep.file.is_none() || rule.exempt == Some(ep.id) {
                            return true;
                        }
                        match rule.keep_reason(ep, &file) {
                            Some(why) => {
                                kept.push(why);
                                false
                            }
                            None => true,
                        }
                    })
                    .collect()
            }
        };
        if placed.is_empty() {
            return Ok(FileDisposition::Keep(kept.join("; ")));
        }
        if !kept.is_empty() {
            tracing::info!(src = ?source, kept = %kept.join("; "), "placing the file for some of its episodes only");
        }
        Ok(FileDisposition::Place(
            placed
                .iter()
                .map(|ep| {
                    let mut m = AcquirableMatch::new(ep.acquirable_ref(), dest.clone());
                    if multi {
                        m = m.with_collision(CollisionPolicy::Overwrite);
                    }
                    // Not a file another episode still points at (SKADI-T-0782): a
                    // multi-episode file, or one read as a range, is the file of
                    // several episodes, and replacing one of them must not delete it
                    // from under the rest.
                    if let Some(existing) = ep.file.as_ref() {
                        if !self.held_by_other_episode(&existing.path, &placed) {
                            m = m.superseding(vec![existing.path.clone()]);
                        } else if existing.path != dest {
                            // Still an upgrade at its own path; only the removal
                            // is dropped. At the shared path itself the default
                            // Skip stays, so the shared file is not overwritten.
                            m = m.superseding(Vec::new());
                        }
                    }
                    m
                })
                .collect(),
        ))
    }

    /// Does an episode outside `targets` (the episodes this file is placed
    /// for; a kept one is outside) point at `path`? Those episodes keep their
    /// file through this import, so it must not be removed.
    fn held_by_other_episode(&self, path: &Path, targets: &[&Episode]) -> bool {
        self.episodes.iter().any(|e| {
            !targets.iter().any(|t| t.id == e.id) && e.file.as_ref().is_some_and(|f| f.path == path)
        })
    }

    /// The download folder's parse, when the download holds exactly one video
    /// file and the folder names an episode of this series (SKADI-T-0588).
    fn single_video_folder_parse(&self, completed: &CompletedDownload) -> Option<ParsedRelease> {
        let videos = completed
            .files
            .iter()
            .filter(|f| skadi_importer::is_video_file(f) && !skadi_importer::looks_like_sample(f))
            .count();
        if videos != 1 {
            return None;
        }
        let fp = parse_tv(&skadi_importer::download_root_name(completed)?);
        (fp.title.is_some() && self.is_this_series(&fp) && !names_no_episode(&fp)).then_some(fp)
    }
}

/// Whether a parse names no episode by any scheme: no SxxEyy, no absolute
/// number, no air date.
fn names_no_episode(p: &ParsedRelease) -> bool {
    p.episodes.is_empty() && p.absolute.is_empty() && p.air_date.is_none()
}

impl AcquirableMatcher for EpisodeMatcher {
    fn match_file(
        &self,
        _parsed: &ParsedRelease,
        source: &Path,
        completed: &CompletedDownload,
    ) -> Vec<AcquirableMatch> {
        match self.decide(source, completed) {
            Ok(FileDisposition::Place(m)) => m,
            _ => Vec::new(),
        }
    }

    fn explain_ignore(
        &self,
        _parsed: &ParsedRelease,
        source: &Path,
        completed: &CompletedDownload,
    ) -> Option<String> {
        self.decide(source, completed).err()
    }

    fn disposition(
        &self,
        _parsed: &ParsedRelease,
        source: &Path,
        completed: &CompletedDownload,
    ) -> FileDisposition {
        self.decide(source, completed)
            .unwrap_or(FileDisposition::Ignore)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use chrono::NaiveDate;
    use skadi_core::{ExternalIds, ProfileId, RootFolder, TmdbId, TvdbId};
    use skadi_downloaders::DownloadHandle;
    use skadi_importer::CompletedDownload;

    pub(super) fn series(kind: crate::SeriesType) -> Series {
        let mut s = Series::new(
            ExternalIds {
                tvdb: Some(TvdbId(121361)),
                tmdb: Some(TmdbId(1399)),
                ..Default::default()
            },
            "Game of Thrones",
            ProfileId::new(),
            RootFolder::new("/tv"),
        );
        s.year = Some(2011);
        s.series_type = kind;
        s
    }

    pub(super) fn ep(series: &Series, season: u16, number: u16) -> Episode {
        let mut e = Episode::missing(series.id, season, number);
        e.title = Some(format!("Episode {number}"));
        e
    }

    pub(super) fn completed() -> CompletedDownload {
        CompletedDownload {
            handle: DownloadHandle {
                native_id: "hash".into(),
                category: "tv".into(),
            },
            files: vec![],
            category: "tv".into(),
        }
    }

    fn match_one(m: &EpisodeMatcher, file: &str) -> Vec<AcquirableMatch> {
        let src = PathBuf::from(format!("/dl/{file}"));
        m.match_file(&ParsedRelease::default(), &src, &completed())
    }

    /// SKADI-T-0588: the Rick and Morty S09E05 download of 2026-09-14 held one
    /// file, `info[EZTVx.to].mkv`. The folder names the episode, so it places;
    /// the same file in a pack does not, and says why.
    #[test]
    fn a_lone_file_with_no_episode_code_takes_it_from_the_folder() {
        let mut s = series(crate::SeriesType::Standard);
        s.title = "Rick and Morty".into();
        s.year = Some(2013);
        let e = ep(&s, 9, 5);
        let m = EpisodeMatcher::new(s, vec![e.clone()]);
        let folder =
            "/dl/complete/Rick and Morty S09E05 Jer Bud 1080p AMZN WEB-DL DDP5 1 H 264-FLUX [eztv]";
        let file = PathBuf::from(format!("{folder}/info[EZTVx.to].mkv"));
        let mut c = completed();
        c.files = vec![file.clone()];
        let got = m.match_file(&ParsedRelease::default(), &file, &c);
        assert_eq!(got.len(), 1, "the folder names S09E05");
        assert_eq!(got[0].acquirable, e.acquirable_ref());

        c.files.push(PathBuf::from(format!("{folder}/other.mkv")));
        assert!(
            m.match_file(&ParsedRelease::default(), &file, &c)
                .is_empty()
        );
        let why = m
            .explain_ignore(&ParsedRelease::default(), &file, &c)
            .expect("a reason");
        assert_eq!(why, "no episode number in the name");
    }

    /// SKADI-T-0588: a rejection says why.
    #[test]
    fn a_rejection_names_its_reason() {
        let s = series(crate::SeriesType::Standard);
        let e = ep(&s, 1, 1);
        let m = EpisodeMatcher::new(s, vec![e]);
        let why = |file: &str| {
            m.explain_ignore(
                &ParsedRelease::default(),
                &PathBuf::from(format!("/dl/{file}")),
                &completed(),
            )
        };
        assert_eq!(why("Game.of.Thrones.S01E01.1080p.mkv"), None);
        assert_eq!(
            why("Game.of.Thrones.S01E01.1080p.srt").as_deref(),
            Some("not a video file")
        );
        assert_eq!(
            why("The.Wire.S01E01.1080p.mkv").as_deref(),
            Some("the title does not match the series Game of Thrones")
        );
        assert_eq!(
            why("Game.of.Thrones.S01E09.1080p.mkv").as_deref(),
            Some("Game of Thrones has no episode S01E09")
        );
    }

    /// The MST3K season 13 pack (SKADI-T-0591): a per-episode screencap is not
    /// an episode, whatever its name parses to.
    #[test]
    fn non_video_files_are_never_episodes() {
        let s = series(crate::SeriesType::Standard);
        let e = ep(&s, 13, 1);
        let m = EpisodeMatcher::new(s, vec![e]);
        assert!(
            match_one(
                &m,
                "s13e01 Santo in the Treasure of Dracula top-original.png"
            )
            .is_empty()
        );
        assert!(match_one(&m, "Game.of.Thrones.S13E01.1080p.mka").is_empty());
        assert!(match_one(&m, "Game.of.Thrones.S13E01.1080p.srt").is_empty());
        assert_eq!(match_one(&m, "Game.of.Thrones.S13E01.1080p.mkv").len(), 1);
    }

    /// A file that abbreviates the show is vouched for by its download folder
    /// (SKADI-T-0591) — and not when the folder names something else.
    #[test]
    fn download_folder_vouches_for_an_abbreviated_file_name() {
        let s = series(crate::SeriesType::Standard);
        let e = ep(&s, 1, 5);
        let m = EpisodeMatcher::new(s, vec![e.clone()]);
        let file = "/dl/complete/Game of Thrones GoT S01 Pack/GoT s01e05 The Wolf and the Lion.mkv";
        let mut c = completed();
        c.files = vec![
            PathBuf::from(file),
            PathBuf::from("/dl/complete/Game of Thrones GoT S01 Pack/extras/GoT s01e05.nfo"),
        ];
        let got = m.match_file(&ParsedRelease::default(), Path::new(file), &c);
        assert_eq!(got.len(), 1, "the pack folder names the series");
        assert_eq!(got[0].acquirable, e.acquirable_ref());

        let other = "/dl/complete/The Wire S01 Pack/GoT s01e05.mkv";
        c.files = vec![PathBuf::from(other)];
        assert!(
            m.match_file(&ParsedRelease::default(), Path::new(other), &c)
                .is_empty(),
            "a folder naming another show does not vouch"
        );
    }

    #[test]
    fn single_episode_matches_and_names() {
        let s = series(crate::SeriesType::Standard);
        let e = ep(&s, 1, 5);
        let m = EpisodeMatcher::new(s.clone(), vec![e.clone()]);
        let got = match_one(&m, "Game.of.Thrones.S01E05.1080p.WEB-DL.x265-GRP.mkv");
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].acquirable, e.acquirable_ref());
        let dest = got[0].dest.to_string_lossy();
        assert!(
            dest.contains("Season_01") && dest.contains("S01E05"),
            "{dest}"
        );
    }

    #[test]
    fn season_pack_matches_each_file_independently() {
        let s = series(crate::SeriesType::Standard);
        let eps: Vec<Episode> = (1..=3).map(|n| ep(&s, 1, n)).collect();
        let m = EpisodeMatcher::new(s.clone(), eps.clone());
        // Each file in the pack is a separate match_file call.
        for n in 1..=3u16 {
            let got = match_one(
                &m,
                &format!("Game.of.Thrones.S01E0{n}.1080p.BluRay.x264-GRP.mkv"),
            );
            assert_eq!(got.len(), 1, "file {n} matches one episode");
            assert_eq!(got[0].acquirable, eps[(n - 1) as usize].acquirable_ref());
        }
    }

    #[test]
    fn multi_episode_file_matches_both_with_overwrite() {
        let s = series(crate::SeriesType::Standard);
        let (e5, e6) = (ep(&s, 1, 5), ep(&s, 1, 6));
        let m = EpisodeMatcher::new(s.clone(), vec![e5.clone(), e6.clone()]);
        let got = match_one(&m, "Game.of.Thrones.S01E05E06.1080p.WEB.mkv");
        assert_eq!(got.len(), 2);
        assert!(
            got.iter()
                .all(|x| x.on_collision == CollisionPolicy::Overwrite)
        );
        let refs: Vec<_> = got.iter().map(|x| &x.acquirable).collect();
        assert!(refs.contains(&&e5.acquirable_ref()) && refs.contains(&&e6.acquirable_ref()));
        assert!(got[0].dest.to_string_lossy().contains("S01E05-E06"));
    }

    /// SKADI-T-0782: E05 and E06 both point at one file. E06's own file must
    /// not supersede it, because E05 still uses it; an episode alone on its old
    /// file still supersedes that file.
    #[test]
    fn a_file_another_episode_uses_is_not_superseded() {
        let s = series(crate::SeriesType::Standard);
        let shared = PathBuf::from("/tv/Game_of_Thrones/S01E05-E06.mkv");
        let own = PathBuf::from("/tv/Game_of_Thrones/S01E07-old.mkv");
        let (mut e5, mut e6, mut e7) = (ep(&s, 1, 5), ep(&s, 1, 6), ep(&s, 1, 7));
        e5.file = Some(skadi_core::FileRef {
            path: shared.clone(),
        });
        e6.file = Some(skadi_core::FileRef {
            path: shared.clone(),
        });
        e7.file = Some(skadi_core::FileRef { path: own.clone() });
        let m = EpisodeMatcher::new(s, vec![e5, e6.clone(), e7.clone()]);

        let got = match_one(&m, "Game.of.Thrones.S01E06.1080p.WEB.mkv");
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].acquirable, e6.acquirable_ref());
        assert!(got[0].supersedes.is_empty(), "{:?}", got[0].supersedes);
        assert_eq!(
            got[0].on_collision,
            CollisionPolicy::Overwrite,
            "still an upgrade at its own path"
        );

        let got = match_one(&m, "Game.of.Thrones.S01E07.1080p.WEB.mkv");
        assert_eq!(got[0].acquirable, e7.acquirable_ref());
        assert_eq!(got[0].supersedes, vec![own]);

        // A file that holds both episodes replaces the shared file: no other
        // episode uses it.
        let got = match_one(&m, "Game.of.Thrones.S01E05E06.2160p.WEB.mkv");
        assert_eq!(got.len(), 2);
        assert!(got.iter().all(|x| x.supersedes == vec![shared.clone()]));
    }

    /// SKADI-T-0782, on disk: two episodes on one file; importing one
    /// episode's own file keeps the shared file, and the preview does not list
    /// it as replaced.
    #[tokio::test]
    async fn replacing_one_episode_keeps_the_file_the_other_still_uses() {
        use skadi_importer::{DefaultImporter, Importer};
        let tmp = tempfile::tempdir().unwrap();
        let mut s = series(crate::SeriesType::Standard);
        s.root_folder = RootFolder::new(tmp.path().join("tv").to_string_lossy().as_ref());
        let shared = tmp.path().join("tv/Game_of_Thrones/S01E05-E06.mkv");
        std::fs::create_dir_all(shared.parent().unwrap()).unwrap();
        std::fs::write(&shared, b"episodes five and six").unwrap();
        let src = tmp.path().join("dl/Game.of.Thrones.S01E06.1080p.WEB.mkv");
        std::fs::create_dir_all(src.parent().unwrap()).unwrap();
        std::fs::write(&src, b"episode six").unwrap();
        let (mut e5, mut e6) = (ep(&s, 1, 5), ep(&s, 1, 6));
        e5.file = Some(skadi_core::FileRef {
            path: shared.clone(),
        });
        e6.file = Some(skadi_core::FileRef {
            path: shared.clone(),
        });
        let importer = DefaultImporter::new(EpisodeMatcher::new(s, vec![e5, e6]));
        let mut c = completed();
        c.files = vec![src.clone()];

        let plan = importer.preview(c.clone()).await.unwrap();
        assert_eq!(plan.would_import.len(), 1);
        assert!(plan.would_replace.is_empty(), "{:?}", plan.would_replace);

        let outcome = importer.import(c).await.unwrap();
        assert_eq!(outcome.imported.len(), 1, "{outcome:?}");
        assert!(outcome.replaced.is_empty(), "{:?}", outcome.replaced);
        assert_ne!(outcome.imported[0].file.path, shared);
        assert!(outcome.imported[0].file.path.exists());
        assert_eq!(std::fs::read(&shared).unwrap(), b"episodes five and six");
    }

    #[test]
    fn anime_matches_on_absolute_number() {
        let s = series(crate::SeriesType::Anime);
        let mut e = ep(&s, 1, 28);
        e.absolute_number = Some(28);
        let m = EpisodeMatcher::new(s.clone(), vec![e.clone()]);
        let got = match_one(&m, "[SubsPlease] Game of Thrones - 28 (1080p) [ABCD].mkv");
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].acquirable, e.acquirable_ref());
    }

    #[test]
    fn daily_matches_on_air_date() {
        let s = series(crate::SeriesType::Daily);
        let mut e = ep(&s, 2024, 42);
        e.air_date = Some(NaiveDate::from_ymd_opt(2024, 3, 1).unwrap());
        let m = EpisodeMatcher::new(s.clone(), vec![e.clone()]);
        let got = match_one(&m, "Game.of.Thrones.2024.03.01.1080p.WEB.h264-GRP.mkv");
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].acquirable, e.acquirable_ref());
    }

    #[test]
    fn wrong_season_and_samples_do_not_match() {
        let s = series(crate::SeriesType::Standard);
        let e = ep(&s, 1, 5);
        let m = EpisodeMatcher::new(s.clone(), vec![e]);
        assert!(
            match_one(&m, "Game.of.Thrones.S02E05.1080p.mkv").is_empty(),
            "wrong season"
        );
        assert!(
            match_one(&m, "Game.of.Thrones.S01E05.sample.mkv").is_empty(),
            "sample rejected"
        );
    }
}

#[cfg(test)]
mod numbering_tests {
    use super::tests::{completed, ep, series};
    use super::*;

    fn match_one(m: &EpisodeMatcher, file: &str) -> Vec<AcquirableMatch> {
        let src = PathBuf::from(format!("/dl/{file}"));
        m.match_file(&ParsedRelease::default(), &src, &completed())
    }

    /// SKADI-T-0272: an absolute-numbered anime release resolves to the episode
    /// carrying that absolute number, not to whatever S01E28 would mean.
    #[test]
    fn an_absolute_numbered_release_resolves_by_absolute_number() {
        let s = series(crate::SeriesType::Anime);
        let mut e = ep(&s, 2, 4);
        e.absolute_number = Some(28);
        let m = EpisodeMatcher::new(s.clone(), vec![e.clone()]);

        let got = match_one(
            &m,
            "[SubsPlease] Game of Thrones - 28 (1080p) [ABCD1234].mkv",
        );
        assert_eq!(got.len(), 1, "matched by absolute number");
        assert_eq!(got[0].acquirable, e.acquirable_ref());
    }

    #[test]
    fn an_absolute_number_that_matches_nothing_matches_nothing() {
        // Absolute numbering takes precedence when present, so a release naming
        // an absolute the series does not have must not silently fall through to
        // seasonal numbering and match the wrong episode.
        let s = series(crate::SeriesType::Anime);
        let mut e = ep(&s, 1, 1);
        e.absolute_number = Some(1);
        let m = EpisodeMatcher::new(s, vec![e]);
        assert!(
            match_one(
                &m,
                "[SubsPlease] Game of Thrones - 99 (1080p) [ABCD1234].mkv"
            )
            .is_empty()
        );
    }

    /// SKADI-T-0273: scene numbering bridges to the canonical episode when
    /// canonical numbering finds nothing.
    #[test]
    fn a_scene_numbered_release_bridges_to_the_canonical_episode() {
        let s = series(crate::SeriesType::Standard);
        // Canonically S01E01, but the scene numbers it S01E02 — the shape a
        // two-part premiere counted as one episode produces.
        let mut e = ep(&s, 1, 1);
        e.scene_season = Some(1);
        e.scene_episode = Some(2);
        let m = EpisodeMatcher::new(s.clone(), vec![e.clone()]);

        let got = match_one(&m, "Game.of.Thrones.S01E02.1080p.WEB-DL.x264-GRP.mkv");
        assert_eq!(got.len(), 1, "S01E02 bridges to the canonical S01E01");
        assert_eq!(got[0].acquirable, e.acquirable_ref());
        // Named canonically, not by the scene number — the library is organised
        // by the provider's numbering.
        let dest = got[0].dest.to_string_lossy();
        assert!(dest.contains("S01E01"), "{dest}");
    }

    #[test]
    fn canonical_numbering_wins_when_both_would_match() {
        // The one that matters: if a release's numbers match one episode
        // canonically and a *different* one by scene, canonical takes it.
        // Preferring scene would file the episode under the wrong name.
        let s = series(crate::SeriesType::Standard);
        let mut canonical = ep(&s, 1, 2);
        canonical.scene_season = Some(1);
        canonical.scene_episode = Some(9);
        let mut scened = ep(&s, 1, 5);
        scened.scene_season = Some(1);
        scened.scene_episode = Some(2);
        let m = EpisodeMatcher::new(s, vec![canonical.clone(), scened]);

        let got = match_one(&m, "Game.of.Thrones.S01E02.1080p.WEB-DL.x264-GRP.mkv");
        assert_eq!(got.len(), 1);
        assert_eq!(
            got[0].acquirable,
            canonical.acquirable_ref(),
            "canonical S01E02 must win over the episode whose *scene* number is 2"
        );
    }

    #[test]
    fn a_series_with_no_scene_numbers_is_unaffected() {
        // The fallback must not change behaviour for the overwhelming majority
        // of series, which carry no scene numbering at all.
        let s = series(crate::SeriesType::Standard);
        let m = EpisodeMatcher::new(s.clone(), vec![ep(&s, 1, 1)]);
        assert!(match_one(&m, "Game.of.Thrones.S01E07.1080p.WEB-DL.x264-GRP.mkv").is_empty());
    }
}

/// SKADI-T-0805: a pack import places the missing episodes and replaces a held
/// one only when the pack's copy ranks above it under the series' profile.
#[cfg(test)]
mod pack_upgrade_tests {
    use super::tests::{completed, ep, series};
    use super::*;
    use chrono::Utc;
    use skadi_core::{FileRef, RootFolder};
    use skadi_importer::{DefaultImporter, Importer, PlannedAction};
    use skadi_quality::{default_definitions, standard_profile};

    fn qid(name: &str) -> QualityId {
        default_definitions()
            .into_iter()
            .find(|d| d.name == name)
            .unwrap()
            .id
    }

    fn rule() -> UpgradeRule {
        let definitions = default_definitions();
        UpgradeRule {
            profile: standard_profile(&definitions),
            definitions,
            formats: Vec::new(),
            exempt: None,
        }
    }

    /// `e` holds `path`, recorded at `quality` with `score`.
    fn hold(e: &mut Episode, path: &Path, quality: QualityId, score: i32) {
        let file = FileRef {
            path: path.to_path_buf(),
        };
        e.file = Some(file.clone());
        e.quality = Some(quality);
        e.format_score = score;
        e.status = AcquisitionStatus::Imported {
            file,
            quality,
            score,
            at: Utc::now(),
        };
    }

    fn disposition(m: &EpisodeMatcher, file: &str) -> FileDisposition {
        let src = PathBuf::from(format!("/dl/{file}"));
        m.disposition(&ParsedRelease::default(), &src, &completed())
    }

    /// A WEBDL-1080p pack over E01 missing, E02 held at Bluray-1080p (better)
    /// and E03 held at HDTV-720p (worse): E01 is placed, E02 kept with a
    /// reason, E03 replaced. The preview says the same before the import.
    #[tokio::test]
    async fn a_pack_places_missing_keeps_better_and_replaces_worse() {
        let tmp = tempfile::tempdir().unwrap();
        let mut s = series(crate::SeriesType::Standard);
        s.root_folder = RootFolder::new(tmp.path().join("tv").to_string_lossy().as_ref());
        let lib = tmp.path().join("tv/Game_of_Thrones/Season_01");
        std::fs::create_dir_all(&lib).unwrap();
        let old2 = lib.join("held-e02.mkv");
        let old3 = lib.join("held-e03.mkv");
        std::fs::write(&old2, b"bluray e02").unwrap();
        std::fs::write(&old3, b"hdtv e03").unwrap();
        let (e1, mut e2, mut e3) = (ep(&s, 1, 1), ep(&s, 1, 2), ep(&s, 1, 3));
        hold(&mut e2, &old2, qid("Bluray-1080p"), 0);
        hold(&mut e3, &old3, qid("HDTV-720p"), 0);

        let pack = tmp
            .path()
            .join("dl/Game.of.Thrones.S01.1080p.WEB-DL.x264-GRP");
        std::fs::create_dir_all(&pack).unwrap();
        let files: Vec<PathBuf> = (1..=3)
            .map(|n| {
                let f = pack.join(format!(
                    "Game.of.Thrones.S01E0{n}.1080p.WEB-DL.x264-GRP.mkv"
                ));
                std::fs::write(&f, format!("pack e0{n}")).unwrap();
                f
            })
            .collect();
        let mut c = completed();
        c.files = files.clone();

        let m = EpisodeMatcher::new(s, vec![e1.clone(), e2.clone(), e3.clone()])
            .with_upgrade_rule(rule());
        let importer = DefaultImporter::new(m);

        let plan = importer.preview(c.clone()).await.unwrap();
        let action = |e: &Episode| {
            plan.would_import
                .iter()
                .find(|p| p.acquirable == e.acquirable_ref())
                .map(|p| p.action.clone())
        };
        assert_eq!(action(&e1), Some(PlannedAction::Place), "{plan:?}");
        assert_eq!(action(&e2), None, "{plan:?}");
        assert_eq!(plan.would_import.len(), 2, "{plan:?}");
        assert!(plan.would_replace.contains(&old3), "{plan:?}");
        assert!(!plan.would_replace.contains(&old2), "{plan:?}");
        assert_eq!(plan.would_keep.len(), 1, "{plan:?}");
        assert_eq!(plan.would_keep[0].0, files[1]);
        assert_eq!(
            plan.would_keep[0].1,
            "kept S01E02: the library copy (Bluray-1080p) is as good as or better than this file (WEBDL-1080p)"
        );

        let outcome = importer.import(c).await.unwrap();
        // The import does what the preview said.
        assert_eq!(outcome.kept, plan.would_keep);
        let placed: Vec<_> = outcome.imported.iter().map(|f| &f.acquirable).collect();
        assert_eq!(placed, vec![&e1.acquirable_ref(), &e3.acquirable_ref()]);
        assert!(!outcome.imported[0].replaced);
        assert!(outcome.imported[1].replaced);
        assert_eq!(outcome.replaced, vec![old3.clone()]);
        assert_eq!(
            std::fs::read(&old2).unwrap(),
            b"bluray e02",
            "kept as it is"
        );
        assert!(!old3.exists(), "the worse copy is gone");
        assert!(outcome.rejected.is_empty(), "{:?}", outcome.rejected);
    }

    #[test]
    fn an_equal_copy_keeps_and_a_higher_format_score_replaces() {
        let s = series(crate::SeriesType::Standard);
        let mut e = ep(&s, 1, 4);
        hold(&mut e, Path::new("/tv/held-e04.mkv"), qid("WEBDL-1080p"), 0);
        let m = EpisodeMatcher::new(s.clone(), vec![e.clone()]).with_upgrade_rule(rule());
        match disposition(&m, "Game.of.Thrones.S01E04.1080p.WEB-DL.x264-GRP.mkv") {
            FileDisposition::Keep(why) => assert!(why.starts_with("kept S01E04"), "{why}"),
            other => panic!("expected keep, got {other:?}"),
        }

        // The same quality with a better custom-format score is an upgrade.
        let repack = skadi_quality::default_formats()
            .into_iter()
            .find(|f| f.name == "Repack/Proper")
            .unwrap();
        let mut r = rule();
        r.profile.formats = vec![skadi_quality::CustomFormatScore {
            format: repack.id,
            score: 10,
            mode: Default::default(),
        }];
        r.formats = vec![repack];
        let m = EpisodeMatcher::new(s, vec![e]).with_upgrade_rule(r);
        assert!(
            matches!(
                disposition(
                    &m,
                    "Game.of.Thrones.S01E04.REPACK.1080p.WEB-DL.x264-GRP.mkv"
                ),
                FileDisposition::Place(_)
            ),
            "same quality, higher score"
        );
    }

    #[test]
    fn an_episode_with_no_recorded_quality_is_replaceable() {
        let s = series(crate::SeriesType::Standard);
        let mut e = ep(&s, 1, 5);
        hold(
            &mut e,
            Path::new("/tv/held-e05.mkv"),
            skadi_quality::UNKNOWN_QUALITY_ID,
            0,
        );
        let m = EpisodeMatcher::new(s, vec![e]).with_upgrade_rule(rule());
        // Even a file whose name carries no quality at all.
        assert!(matches!(
            disposition(&m, "Game.of.Thrones.S01E05.mkv"),
            FileDisposition::Place(_)
        ));
    }

    /// The file's own name has no quality: the pack folder's name is read.
    #[test]
    fn a_file_with_no_quality_in_its_name_takes_the_folders() {
        let s = series(crate::SeriesType::Standard);
        let mut e = ep(&s, 1, 6);
        hold(&mut e, Path::new("/tv/held-e06.mkv"), qid("HDTV-720p"), 0);
        let m = EpisodeMatcher::new(s, vec![e]).with_upgrade_rule(rule());
        let folder = "/dl/Game.of.Thrones.S01.2160p.BluRay.x265-GRP";
        let src = PathBuf::from(format!("{folder}/S01E06.mkv"));
        let mut c = completed();
        c.files = vec![src.clone(), PathBuf::from(format!("{folder}/S01E07.mkv"))];
        assert!(matches!(
            m.disposition(&ParsedRelease::default(), &src, &c),
            FileDisposition::Place(_)
        ));
    }

    /// The episode a one-episode run is for: the hunter chose its release as
    /// an upgrade, so the import does not judge it again.
    #[test]
    fn the_runs_own_episode_is_not_judged_again() {
        let s = series(crate::SeriesType::Standard);
        let mut e = ep(&s, 1, 8);
        hold(
            &mut e,
            Path::new("/tv/held-e08.mkv"),
            qid("Bluray-1080p"),
            0,
        );
        let mut r = rule();
        r.exempt = Some(e.id);
        let m = EpisodeMatcher::new(s, vec![e]).with_upgrade_rule(r);
        assert!(matches!(
            disposition(&m, "Game.of.Thrones.S01E08.720p.HDTV.x264-GRP.mkv"),
            FileDisposition::Place(_)
        ));
    }

    /// Without the rule (library import, orphan adoption) a held episode is
    /// replaced as before.
    #[test]
    fn without_the_rule_a_held_episode_is_replaced() {
        let s = series(crate::SeriesType::Standard);
        let mut e = ep(&s, 1, 9);
        hold(
            &mut e,
            Path::new("/tv/held-e09.mkv"),
            qid("Bluray-1080p"),
            0,
        );
        let m = EpisodeMatcher::new(s, vec![e]);
        assert!(matches!(
            disposition(&m, "Game.of.Thrones.S01E09.720p.HDTV.x264-GRP.mkv"),
            FileDisposition::Place(_)
        ));
    }
}
