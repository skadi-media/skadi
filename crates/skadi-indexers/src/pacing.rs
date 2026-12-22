//! Per-indexer pacing and back-off (SKADI-T-0831).
//!
//! One state per indexer, process-wide, so every search path (the hunter's
//! sweeps, RSS, the interactive search, `/search`) shares it:
//!
//! - **A minimum gap** between two requests to one indexer: the global default
//!   ([`set_default_gap`], config `indexer_min_gap_secs`), or the indexer's own
//!   `min_gap_secs` setting.
//! - **A rest after HTTP 429**: for the tracker's `Retry-After` when it sent
//!   one, else on a growing ladder (1, 2, 4 … minutes, at most an hour).
//! - **A rest after repeated failures** (403, TLS errors, timeouts):
//!   [`FAILURES_BEFORE_REST`] in a row rest the indexer on a growing ladder
//!   (5, 15, 45 minutes …, at most [`MAX_REST`]).
//! - **A success clears** the back-off.
//!
//! A resting indexer is skipped by the callers, which say so in the search
//! trace. The rest is written to the store by the daemon (see
//! [`IndexerPacing::take_dirty`]) so a restart does not end it.
//!
//! Live evidence: The Pirate Bay answered 429 and EZTV 403 through the VPN,
//! and the sweeps kept asking them.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tokio::time::{Duration, Instant};

use skadi_core::IndexerId;

/// The default minimum gap between two requests to one indexer, in seconds.
pub const DEFAULT_MIN_GAP_SECS: u64 = 2;
/// Failures in a row before an indexer rests.
pub const FAILURES_BEFORE_REST: u32 = 3;
/// The longest rest, whatever the ladder or `Retry-After` says.
pub const MAX_REST: chrono::Duration = chrono::Duration::hours(6);
/// The longest rest after a 429 without `Retry-After`.
pub const MAX_RATE_LIMIT_REST: chrono::Duration = chrono::Duration::hours(1);

/// Why an indexer rests.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RestReason {
    /// It answered HTTP 429.
    RateLimited,
    /// It failed [`FAILURES_BEFORE_REST`] or more times in a row.
    Failing,
}

impl RestReason {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            RestReason::RateLimited => "rate limited",
            RestReason::Failing => "failing",
        }
    }
}

/// An indexer's rest, as stored and as the API shows it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestRecord {
    pub until: DateTime<Utc>,
    pub reason: RestReason,
    /// How far up its ladder the indexer is (0 = first rest).
    pub step: u32,
    /// The error that started the rest.
    pub last_error: Option<String>,
}

#[derive(Debug, Default)]
struct PaceState {
    /// The time the last request was let through (or is booked for).
    next_slot: Option<Instant>,
    gap_override: Option<Duration>,
    consecutive_failures: u32,
    rate_limit_step: u32,
    failure_step: u32,
    rest: Option<RestRecord>,
    /// The last failure started the rest, so forgiving it lifts the rest.
    rest_from_last_failure: bool,
    /// A `Retry-After` the transport saw on the last 429.
    retry_after: Option<Duration>,
}

/// The process-wide pacing state of every indexer.
#[derive(Default)]
pub struct IndexerPacing {
    by_id: Mutex<HashMap<IndexerId, PaceState>>,
    /// Indexers whose rest changed since the last [`take_dirty`](Self::take_dirty).
    dirty: Mutex<Vec<IndexerId>>,
}

static DEFAULT_GAP_MS: AtomicU64 = AtomicU64::new(DEFAULT_MIN_GAP_SECS * 1000);

/// Set the default minimum gap (config `indexer_min_gap_secs`). `0` turns it
/// off for indexers without their own.
pub fn set_default_gap(secs: u64) {
    DEFAULT_GAP_MS.store(secs.saturating_mul(1000), Ordering::Relaxed);
}

fn default_gap() -> Duration {
    Duration::from_millis(DEFAULT_GAP_MS.load(Ordering::Relaxed))
}

/// The process-wide [`IndexerPacing`].
pub fn indexer_pacing() -> &'static IndexerPacing {
    static PACING: OnceLock<IndexerPacing> = OnceLock::new();
    PACING.get_or_init(IndexerPacing::default)
}

/// Whether an error message is an HTTP 429 (every client here puts the status
/// in its message: `HTTP 429 Too Many Requests`, or cardigann's `(HTTP 429)`).
#[must_use]
pub fn is_rate_limited(message: &str) -> bool {
    message.contains("HTTP 429")
}

/// Whether an error message is an HTTP 403 or a refusal by the tracker.
#[must_use]
pub fn is_refused(message: &str) -> bool {
    message.contains("HTTP 403") || message.contains("HTTP 429")
}

/// The 429 ladder without `Retry-After`: 1, 2, 4 … minutes, at most an hour.
fn rate_limit_rest(step: u32) -> chrono::Duration {
    let minutes = 1i64 << step.min(6);
    chrono::Duration::minutes(minutes).min(MAX_RATE_LIMIT_REST)
}

/// The failure ladder: 5, 15, 45 minutes …, at most [`MAX_REST`].
fn failure_rest(step: u32) -> chrono::Duration {
    let minutes = 5i64 * 3i64.pow(step.min(5));
    chrono::Duration::minutes(minutes).min(MAX_REST)
}

impl IndexerPacing {
    fn with<R>(&self, id: IndexerId, f: impl FnOnce(&mut PaceState) -> R) -> R {
        let mut map = self.by_id.lock().expect("pacing lock poisoned");
        f(map.entry(id).or_default())
    }

    fn mark_dirty(&self, id: IndexerId) {
        if let Ok(mut d) = self.dirty.lock()
            && !d.contains(&id)
        {
            d.push(id);
        }
    }

    /// The indexer's own minimum gap, from its settings; `None` uses the
    /// default.
    pub fn set_gap_override(&self, id: IndexerId, secs: Option<u32>) {
        self.with(id, |s| {
            s.gap_override = secs.map(|n| Duration::from_secs(u64::from(n)));
        });
    }

    /// Wait for this indexer's next turn: at least the gap after the last
    /// request. Concurrent callers book consecutive turns.
    pub async fn wait_turn(&self, id: IndexerId) {
        let now = Instant::now();
        let at = self.with(id, |s| {
            let gap = s.gap_override.unwrap_or_else(default_gap);
            let at = match s.next_slot {
                Some(last) if last + gap > now => last + gap,
                _ => now,
            };
            s.next_slot = Some(at);
            at
        });
        if at > now {
            tokio::time::sleep_until(at).await;
        }
    }

    /// The transport saw HTTP 429 with a `Retry-After`; the next
    /// [`record_failure`](Self::record_failure) rests for that long.
    pub fn note_retry_after(&self, id: IndexerId, wait: Duration) {
        self.with(id, |s| s.retry_after = Some(wait));
    }

    /// A call succeeded: the back-off is over.
    pub fn record_success(&self, id: IndexerId) {
        let changed = self.with(id, |s| {
            let had_rest = s.rest.is_some();
            s.consecutive_failures = 0;
            s.rate_limit_step = 0;
            s.failure_step = 0;
            s.rest = None;
            s.rest_from_last_failure = false;
            s.retry_after = None;
            had_rest
        });
        if changed {
            self.mark_dirty(id);
        }
    }

    /// A call failed with `message`. Returns the rest it started, if any.
    pub fn record_failure(
        &self,
        id: IndexerId,
        message: &str,
        now: DateTime<Utc>,
    ) -> Option<RestRecord> {
        let rest = self.with(id, |s| {
            s.consecutive_failures = s.consecutive_failures.saturating_add(1);
            s.rest_from_last_failure = false;
            let retry_after = s.retry_after.take();
            let rest = if is_rate_limited(message) {
                let wait = match retry_after {
                    Some(d) => chrono::Duration::from_std(d)
                        .unwrap_or(MAX_REST)
                        .min(MAX_REST),
                    None => rate_limit_rest(s.rate_limit_step),
                };
                s.rate_limit_step = s.rate_limit_step.saturating_add(1);
                Some((wait, RestReason::RateLimited, s.rate_limit_step - 1))
            } else if s.consecutive_failures >= FAILURES_BEFORE_REST {
                let wait = failure_rest(s.failure_step);
                s.failure_step = s.failure_step.saturating_add(1);
                s.rest_from_last_failure = true;
                Some((wait, RestReason::Failing, s.failure_step - 1))
            } else {
                None
            };
            rest.map(|(wait, reason, step)| {
                let record = RestRecord {
                    until: now + wait,
                    reason,
                    step,
                    last_error: Some(message.chars().take(300).collect()),
                };
                s.rest = Some(record.clone());
                record
            })
        });
        if rest.is_some() {
            self.mark_dirty(id);
        }
        rest
    }

    /// Undo the last failure when it was a shared outage (every indexer
    /// failed at once: the VPN, not the trackers), as the health registry's
    /// `forgive` does. A rest that failure started is lifted; a 429 rest stays,
    /// since the tracker itself asked for it.
    pub fn forgive(&self, id: IndexerId) {
        let lifted = self.with(id, |s| {
            s.consecutive_failures = s.consecutive_failures.saturating_sub(1);
            if s.rest_from_last_failure {
                s.rest = None;
                s.rest_from_last_failure = false;
                s.failure_step = s.failure_step.saturating_sub(1);
                true
            } else {
                false
            }
        });
        if lifted {
            self.mark_dirty(id);
        }
    }

    /// The indexer's rest, when it is resting at `now`.
    #[must_use]
    pub fn resting(&self, id: IndexerId, now: DateTime<Utc>) -> Option<RestRecord> {
        let map = self.by_id.lock().ok()?;
        map.get(&id)
            .and_then(|s| s.rest.clone())
            .filter(|r| r.until > now)
    }

    /// Every indexer's rest, current or past, for the API.
    #[must_use]
    pub fn snapshot(&self) -> HashMap<IndexerId, RestRecord> {
        self.by_id
            .lock()
            .map(|m| {
                m.iter()
                    .filter_map(|(id, s)| s.rest.clone().map(|r| (*id, r)))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The rests that changed since the last call, for the daemon to store:
    /// `None` means the indexer no longer rests.
    pub fn take_dirty(&self) -> Vec<(IndexerId, Option<RestRecord>)> {
        let ids: Vec<IndexerId> = self
            .dirty
            .lock()
            .map(|mut d| std::mem::take(&mut *d))
            .unwrap_or_default();
        ids.into_iter()
            .map(|id| (id, self.with(id, |s| s.rest.clone())))
            .collect()
    }

    /// Restore stored rests after a restart. A rest already over is dropped.
    pub fn restore(&self, records: Vec<(IndexerId, RestRecord)>, now: DateTime<Utc>) {
        for (id, record) in records {
            if record.until <= now {
                continue;
            }
            self.with(id, |s| {
                match record.reason {
                    RestReason::RateLimited => s.rate_limit_step = record.step.saturating_add(1),
                    RestReason::Failing => {
                        s.failure_step = record.step.saturating_add(1);
                        s.consecutive_failures = FAILURES_BEFORE_REST;
                    }
                }
                s.rest = Some(record);
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn requests_keep_the_minimum_gap() {
        let p = IndexerPacing::default();
        let id = IndexerId::new();
        p.set_gap_override(id, Some(3));
        let t0 = Instant::now();
        p.wait_turn(id).await;
        p.wait_turn(id).await;
        p.wait_turn(id).await;
        assert_eq!(t0.elapsed().as_secs(), 6, "three turns, two gaps of 3 s");
        // Another indexer is not held back.
        let other = IndexerId::new();
        let t1 = Instant::now();
        p.wait_turn(other).await;
        assert_eq!(t1.elapsed().as_secs(), 0);
    }

    #[test]
    fn a_429_honours_retry_after() {
        let p = IndexerPacing::default();
        let id = IndexerId::new();
        let now = Utc::now();
        p.note_retry_after(id, Duration::from_secs(120));
        let r = p
            .record_failure(id, "HTTP 429 Too Many Requests", now)
            .unwrap();
        assert_eq!(r.reason, RestReason::RateLimited);
        assert_eq!((r.until - now).num_seconds(), 120);
        assert!(p.resting(id, now).is_some());
        assert!(
            p.resting(id, now + chrono::Duration::seconds(121))
                .is_none()
        );
    }

    #[test]
    fn a_429_without_retry_after_backs_off_on_a_growing_ladder() {
        let p = IndexerPacing::default();
        let id = IndexerId::new();
        let now = Utc::now();
        let mins = |p: &IndexerPacing| {
            (p.record_failure(id, "every search path was refused (HTTP 429)", now)
                .unwrap()
                .until
                - now)
                .num_minutes()
        };
        assert_eq!(mins(&p), 1);
        assert_eq!(mins(&p), 2);
        assert_eq!(mins(&p), 4);
        for _ in 0..10 {
            mins(&p);
        }
        assert_eq!(mins(&p), 60, "capped at an hour");
    }

    #[test]
    fn repeated_failures_rest_on_a_growing_capped_ladder() {
        let p = IndexerPacing::default();
        let id = IndexerId::new();
        let now = Utc::now();
        assert!(p.record_failure(id, "HTTP 403 Forbidden", now).is_none());
        assert!(p.record_failure(id, "tls handshake eof", now).is_none());
        let first = p.record_failure(id, "timed out", now).unwrap();
        assert_eq!(first.reason, RestReason::Failing);
        assert_eq!((first.until - now).num_minutes(), 5);
        assert_eq!(first.last_error.as_deref(), Some("timed out"));
        let second = p.record_failure(id, "timed out", now).unwrap();
        assert_eq!((second.until - now).num_minutes(), 15);
        for _ in 0..10 {
            p.record_failure(id, "timed out", now);
        }
        let capped = p.record_failure(id, "timed out", now).unwrap();
        assert_eq!(capped.until - now, MAX_REST);
    }

    #[test]
    fn a_success_clears_the_back_off() {
        let p = IndexerPacing::default();
        let id = IndexerId::new();
        let now = Utc::now();
        p.record_failure(id, "HTTP 429", now);
        p.record_failure(id, "HTTP 429", now);
        p.record_success(id);
        assert!(p.resting(id, now).is_none());
        let again = p.record_failure(id, "HTTP 429", now).unwrap();
        assert_eq!(
            (again.until - now).num_minutes(),
            1,
            "back to the first rung"
        );
    }

    #[test]
    fn a_shared_outage_lifts_a_failure_rest_but_not_a_429() {
        let p = IndexerPacing::default();
        let id = IndexerId::new();
        let now = Utc::now();
        for _ in 0..3 {
            p.record_failure(id, "connect error", now);
        }
        assert!(p.resting(id, now).is_some());
        p.forgive(id);
        assert!(p.resting(id, now).is_none());

        let limited = IndexerId::new();
        p.record_failure(limited, "HTTP 429", now);
        p.forgive(limited);
        assert!(p.resting(limited, now).is_some());
    }

    #[test]
    fn rests_are_stored_and_restored() {
        let p = IndexerPacing::default();
        let id = IndexerId::new();
        let now = Utc::now();
        p.record_failure(id, "HTTP 429", now);
        let dirty = p.take_dirty();
        assert_eq!(dirty.len(), 1);
        let record = dirty[0].1.clone().unwrap();
        assert!(p.take_dirty().is_empty(), "taken once");

        let after_restart = IndexerPacing::default();
        after_restart.restore(vec![(id, record.clone())], now);
        assert_eq!(after_restart.resting(id, now), Some(record));
        // A rest already over is not restored.
        let late = IndexerPacing::default();
        late.restore(
            vec![(id, p.resting(id, now).unwrap())],
            now + chrono::Duration::hours(2),
        );
        assert!(late.snapshot().is_empty());

        p.record_success(id);
        assert_eq!(p.take_dirty(), vec![(id, None)]);
    }
}
