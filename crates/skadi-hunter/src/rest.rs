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
//! Only the sweeps (wanted, upgrade, RSS) honour it. A search a person starts
//! runs at once.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::{Mutex, OnceLock};

use chrono::{DateTime, Utc};
use skadi_core::{ProfileId, QualityId};

use crate::state::SearchSpec;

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
        "profile": profile,
        "quality": current_quality,
        "score": current_format_score,
        "unplayable": current_unplayable,
    });
    let mut h = DefaultHasher::new();
    parts.to_string().hash(&mut h);
    h.finish()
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
