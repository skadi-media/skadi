//! Search rest for runs whose status keeps no backoff (SKADI-T-0832).
//!
//! A first acquisition that finds nothing writes `Failed { retry_at }`, and the
//! domain's `wanted()` skips the item until then. Two kinds of run have no such
//! row:
//!
//! - an **upgrade** run: the item stays `Imported`, so `upgradable()` offered
//!   it again on every sweep (every 15 minutes);
//! - a **season-pack** run: the season ref has no row, so the pack was searched
//!   again whenever any episode of the season came due.
//!
//! This keeps their rest in memory, on the same ladder as `Failed`
//! (`not_found_backoff`). It is keyed by the acquirable ref and remembers a
//! fingerprint of what was searched for: when the item changes (titles, ids,
//! profile, the quality it holds) the fingerprint differs and the rest ends.
//! A restart forgets it, which costs one search per item.
//!
//! Items that do keep a `Failed { retry_at }` row follow the same rule
//! (SKADI-T-0834): the run stores [`fingerprint_text`] in the row, and the
//! sweep ends the wait when the item's fingerprint no longer matches
//! ([`search_changed`]).
//!
//! Only the sweeps (wanted, upgrade, RSS) honour it. A search a person starts
//! runs at once.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};
use skadi_core::{AcquisitionStatus, ProfileId, QualityId};

use crate::state::SearchSpec;
use crate::worker::AcquireSeed;

#[derive(Clone, Copy, Debug)]
struct Rest {
    attempts: u32,
    until: DateTime<Utc>,
    fingerprint: u64,
}

/// The in-memory rest of each resting acquirable.
#[derive(Default)]
pub struct SearchRest {
    map: Mutex<HashMap<String, Rest>>,
}

/// The process-wide [`SearchRest`].
pub fn search_rest() -> &'static SearchRest {
    static REST: OnceLock<SearchRest> = OnceLock::new();
    REST.get_or_init(SearchRest::default)
}

/// A fingerprint of what a run searches for. Leaves out the tags and the
/// trigger, which `search` fills in or a caller overrides.
///
/// SHA-256, not `DefaultHasher`: it is stored with `Failed` rows, and a hash
/// that changed with the toolchain would make every waiting item due at once.
/// For the same reason, a new input here ends every stored wait once.
#[must_use]
pub fn fingerprint(
    request: &SearchSpec,
    profile: ProfileId,
    current_quality: Option<QualityId>,
    current_format_score: Option<i32>,
    current_unplayable: bool,
) -> u64 {
    let parts = serde_json::json!({
        "kind": request.kind,
        "titles": request.titles,
        "year": request.year,
        "ids": request.external_ids,
        "tv": request.tv,
        "series": request.series,
        "language": request.original_language,
        "profile": profile,
        "quality": current_quality,
        "score": current_format_score,
        "unplayable": current_unplayable,
    });
    let digest = Sha256::digest(parts.to_string().as_bytes());
    let mut first = [0u8; 8];
    first.copy_from_slice(&digest[..8]);
    u64::from_be_bytes(first)
}

/// The form of a [`fingerprint`] stored in `Failed.searched_for`.
#[must_use]
pub fn fingerprint_text(fingerprint: u64) -> String {
    format!("{fingerprint:016x}")
}

/// Whether the item of `seed` changed since the run that wrote `status`
/// failed: the status is a `Failed` with a stored fingerprint that the seed no
/// longer matches (SKADI-T-0834). The sweep then searches it even though its
/// `retry_at` is ahead. `seed` is built only for such a row.
///
/// A row with no fingerprint (written before it existed), a `Failed` with no
/// `retry_at` (parked, never searched again by the sweep) and every other
/// status answer `false`.
pub fn search_changed(status: &AcquisitionStatus, seed: impl FnOnce() -> AcquireSeed) -> bool {
    match status {
        AcquisitionStatus::Failed {
            retry_at: Some(_),
            searched_for: Some(stored),
            ..
        } => *stored != fingerprint_text(seed().fingerprint()),
        _ => false,
    }
}

impl SearchRest {
    /// A search for `key` found nothing suitable: rest it on the not-found
    /// ladder, one rung further than last time when the item is unchanged.
    /// Returns when the rest ends.
    pub fn record_not_found(
        &self,
        key: &str,
        fingerprint: u64,
        now: DateTime<Utc>,
    ) -> DateTime<Utc> {
        let Ok(mut map) = self.map.lock() else {
            return now;
        };
        let attempts = match map.get(key) {
            Some(r) if r.fingerprint == fingerprint => r.attempts.saturating_add(1),
            _ => 1,
        };
        let until = now + crate::steps::not_found_backoff(attempts);
        map.insert(
            key.to_string(),
            Rest {
                attempts,
                until,
                fingerprint,
            },
        );
        until
    }

    /// A search for `key` failed (an error, not "nothing found"): rest it until
    /// `until` without climbing the ladder.
    pub fn record_error(&self, key: &str, fingerprint: u64, until: DateTime<Utc>) {
        let Ok(mut map) = self.map.lock() else {
            return;
        };
        let attempts = match map.get(key) {
            Some(r) if r.fingerprint == fingerprint => r.attempts,
            _ => 0,
        };
        map.insert(
            key.to_string(),
            Rest {
                attempts,
                until,
                fingerprint,
            },
        );
    }

    /// Until when `key` rests, or `None` when it may be searched. A changed
    /// fingerprint ends the rest.
    pub fn resting_until(
        &self,
        key: &str,
        fingerprint: u64,
        now: DateTime<Utc>,
    ) -> Option<DateTime<Utc>> {
        let Ok(mut map) = self.map.lock() else {
            return None;
        };
        let rest = *map.get(key)?;
        if rest.fingerprint != fingerprint {
            map.remove(key);
            return None;
        }
        (rest.until > now).then_some(rest.until)
    }

    /// End the rest of `key`: a release was chosen, or the item changed in a
    /// way the fingerprint does not see (a new episode aired in a season).
    pub fn clear(&self, key: &str) {
        if let Ok(mut map) = self.map.lock() {
            map.remove(key);
        }
    }

    /// How many not-found searches in a row `key` has had, for tests.
    #[must_use]
    pub fn attempts(&self, key: &str) -> u32 {
        self.map
            .lock()
            .ok()
            .and_then(|m| m.get(key).map(|r| r.attempts))
            .unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use skadi_core::{ExternalIds, FailureReason, MediaKind};
    use skadi_importer::AcquirableRef;

    fn spec() -> SearchSpec {
        SearchSpec {
            kind: MediaKind::Movie,
            trigger: crate::SearchTrigger::Automatic,
            titles: vec!["The Matrix".into()],
            year: Some(1999),
            external_ids: ExternalIds::default(),
            categories: vec![skadi_indexers::Category(2000)],
            tv: None,
            series: None,
            tags: None,
            original_language: None,
        }
    }

    fn seed(request: SearchSpec, profile: ProfileId) -> AcquireSeed {
        AcquireSeed {
            acquirable: AcquirableRef("ed-1".into()),
            request,
            profile,
            current_quality: None,
            current_format_score: None,
            current_unplayable: false,
        }
    }

    fn failed(searched_for: Option<String>, retry_at: Option<DateTime<Utc>>) -> AcquisitionStatus {
        AcquisitionStatus::Failed {
            reason: FailureReason::NoSuitableRelease,
            retry_at,
            attempts: 2,
            searched_for,
        }
    }

    /// The fingerprint is stored with `Failed` rows, so it must not move
    /// between builds: a different value ends every stored wait at once.
    #[test]
    fn the_fingerprint_is_the_same_in_every_build() {
        let profile = ProfileId::from(uuid::Uuid::nil());
        let fp = fingerprint(&spec(), profile, None, None, false);
        assert_eq!(fingerprint_text(fp), "87919c9f16fd0927", "pinned value");
    }

    #[test]
    fn a_failed_row_is_changed_only_when_its_fingerprint_differs() {
        let profile = ProfileId::new();
        let ahead = Some(Utc::now() + chrono::Duration::hours(24));
        let stored = fingerprint_text(seed(spec(), profile).fingerprint());

        // Unchanged; the tags and the trigger are not part of it.
        let mut tagged = spec();
        tagged.tags = Some(vec!["t".into()]);
        tagged.trigger = crate::SearchTrigger::Interactive;
        assert!(!search_changed(
            &failed(Some(stored.clone()), ahead),
            || { seed(tagged, profile) }
        ));

        type Edit = (&'static str, Box<dyn Fn(&mut SearchSpec)>);
        let edits: Vec<Edit> = vec![
            ("title", Box::new(|s| s.titles[0] = "Matrix".into())),
            ("alias", Box::new(|s| s.titles.push("Matrix 1999".into()))),
            ("year", Box::new(|s| s.year = Some(2000))),
            (
                "id",
                Box::new(|s| s.external_ids.imdb = Some(skadi_core::ImdbId("tt1".into()))),
            ),
            (
                "language",
                Box::new(|s| s.original_language = Some("en".into())),
            ),
        ];
        for (what, edit) in edits {
            let mut changed = spec();
            edit(&mut changed);
            assert!(
                search_changed(&failed(Some(stored.clone()), ahead), || seed(
                    changed, profile
                )),
                "{what}"
            );
        }
        assert!(
            search_changed(&failed(Some(stored.clone()), ahead), || seed(
                spec(),
                ProfileId::new()
            )),
            "profile"
        );
        let mut held = seed(spec(), profile);
        held.current_quality = Some(QualityId::new());
        assert!(
            search_changed(&failed(Some(stored.clone()), ahead), || held),
            "held quality"
        );

        // No fingerprint (an old row), parked with no retry, or not failed.
        let other = || seed(spec(), ProfileId::new());
        assert!(!search_changed(&failed(None, ahead), other));
        assert!(!search_changed(&failed(Some(stored), None), other));
        assert!(!search_changed(&AcquisitionStatus::Missing, other));
    }

    #[test]
    fn rest_grows_on_the_not_found_ladder_and_ends_on_change() {
        let rest = SearchRest::default();
        let now = Utc::now();
        let h = |d: DateTime<Utc>| (d - now).num_hours();

        assert_eq!(h(rest.record_not_found("k", 1, now)), 6);
        assert_eq!(h(rest.record_not_found("k", 1, now)), 12);
        assert_eq!(h(rest.record_not_found("k", 1, now)), 24);
        assert_eq!(h(rest.record_not_found("k", 1, now)), 72);
        assert!(rest.resting_until("k", 1, now).is_some());
        assert!(
            rest.resting_until("k", 1, now + chrono::Duration::hours(73))
                .is_none()
        );

        // The item changed: the rest ends and the ladder starts again.
        assert!(rest.resting_until("k", 2, now).is_none());
        assert_eq!(h(rest.record_not_found("k", 2, now)), 6);

        // An error rests without climbing.
        rest.record_error("k", 2, now + chrono::Duration::hours(2));
        assert_eq!(rest.attempts("k"), 1);

        rest.clear("k");
        assert!(rest.resting_until("k", 2, now).is_none());
    }
}
