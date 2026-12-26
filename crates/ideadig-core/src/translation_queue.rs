//! Pure in-memory priority queue for the background content translation track.
//!
//! Orders pending items across four priority tiers (P0 ActiveSearch > P1 RssPool >
//! P2 Bookmarks > P3 RssRest), deduplicates by `item_id` across queued and in-flight
//! entries, supports in-place reordering and upward-only tier promotion, batches
//! consecutive `title_only` entries within a tier, and tracks dynamic run totals.

use std::collections::{HashSet, VecDeque};

/// Maximum number of consecutive `title_only` entries grouped into one queue unit.
pub const QUEUE_TITLE_BATCH_MAX: usize = 12;

/// Priority tier; derived `Ord` ensures smaller numeric values have higher priority.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TranslationTier {
    ActiveSearch = 0,
    RssPool = 1,
    Bookmarks = 2,
    RssRest = 3,
}

impl TranslationTier {
    pub const ALL: [Self; 4] = [
        Self::ActiveSearch,
        Self::RssPool,
        Self::Bookmarks,
        Self::RssRest,
    ];

    pub fn source(self) -> TranslationSource {
        match self {
            Self::ActiveSearch => TranslationSource::ActiveSearch,
            Self::RssPool | Self::RssRest => TranslationSource::Rss,
            Self::Bookmarks => TranslationSource::Bookmarks,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::ActiveSearch => "主动搜索",
            Self::RssPool => "RSS 推荐",
            Self::Bookmarks => "外部收藏",
            Self::RssRest => "RSS 其余",
        }
    }
}

/// Logical collection source owning one or more priority tiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TranslationSource {
    ActiveSearch,
    Rss,
    Bookmarks,
}

impl TranslationSource {
    pub fn tiers(self) -> &'static [TranslationTier] {
        match self {
            Self::ActiveSearch => &[TranslationTier::ActiveSearch],
            Self::Rss => &[TranslationTier::RssPool, TranslationTier::RssRest],
            Self::Bookmarks => &[TranslationTier::Bookmarks],
        }
    }
}

/// Lightweight queued work item (intentionally omits `raw_text`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueEntry {
    pub id: String,
    pub tier: TranslationTier,
    pub title: String,
    pub title_only: bool,
}

/// Single unit popped for serial worker execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueUnit {
    pub tier: TranslationTier,
    pub entries: Vec<QueueEntry>,
    pub preempted_from: Option<TranslationTier>,
}

/// Pending (queued) item counts across all four tiers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TierCounts {
    pub active_search: u32,
    pub rss_pool: u32,
    pub bookmarks: u32,
    pub rss_rest: u32,
}

/// Progress counters for the active or most recently frozen translation run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunStats {
    pub completed: u32,
    pub total: u32,
    pub succeeded: u32,
    pub failed: u32,
}

/// Accounting outcome reported back to [`TranslationQueue::finish_unit`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnitItemOutcome {
    Translated,
    Failed,
    Skipped,
}

#[derive(Debug)]
struct InFlightUnit {
    tier: TranslationTier,
    entries: Vec<QueueEntry>,
}

/// Pure in-memory four-tier priority queue with deduplication, promotion, and dynamic totals.
#[derive(Debug, Default)]
pub struct TranslationQueue {
    tiers: [VecDeque<QueueEntry>; 4],
    in_flight: Option<InFlightUnit>,
    last_tier: Option<TranslationTier>,
    run_active: bool,
    stats: RunStats,
}

impl TranslationQueue {
    /// Submits an ordered batch for `tier` and returns the number of newly added (non-duplicate)
    /// entries. Re-submitted same-tier items are moved to the front in `ordered` sequence while
    /// preserving the relative order of unlisted items; lower-tier items are promoted without
    /// growing `stats.total`; higher-tier and in-flight items are ignored.
    pub fn submit(&mut self, tier: TranslationTier, ordered: Vec<QueueEntry>) -> u32 {
        let mut seen: HashSet<String> = HashSet::new();
        let mut front: Vec<QueueEntry> = Vec::with_capacity(ordered.len());
        let mut moved_ids: HashSet<String> = HashSet::new();
        let mut added = 0u32;

        for mut entry in ordered {
            if !seen.insert(entry.id.clone()) || self.is_in_flight(&entry.id) {
                continue;
            }
            let existing_tier = TranslationTier::ALL
                .into_iter()
                .find(|&t| self.tiers[t as usize].iter().any(|e| e.id == entry.id));
            match existing_tier {
                // Never downgrade priority within the same source (e.g., RssPool P1 -> RssRest P3).
                // Cross-source resubmission reflects updated DB ownership (e.g., ActiveSearch merged
                // into Bookmarks) and migrates the queued entry without growing `stats.total`.
                Some(t) if t < tier && t.source() == tier.source() => continue,
                Some(t) if t != tier => {
                    self.tiers[t as usize].retain(|e| e.id != entry.id);
                }
                Some(_) => {
                    moved_ids.insert(entry.id.clone());
                }
                None => {
                    added += 1;
                }
            }
            entry.tier = tier;
            front.push(entry);
        }

        if !front.is_empty() {
            let target = &mut self.tiers[tier as usize];
            let mut rebuilt = VecDeque::with_capacity(target.len() + front.len());
            rebuilt.extend(front);
            for existing in target.drain(..) {
                if !moved_ids.contains(&existing.id) {
                    rebuilt.push_back(existing);
                }
            }
            *target = rebuilt;
        }

        if self.run_active {
            self.stats.total = self.stats.total.saturating_add(added);
        }
        added
    }

    /// Pops the next unit from the highest non-empty tier and marks it in-flight.
    pub fn next_unit(&mut self) -> Option<QueueUnit> {
        let tier = TranslationTier::ALL
            .into_iter()
            .find(|&t| !self.tiers[t as usize].is_empty())?;
        let preempted_from = self
            .last_tier
            .filter(|&prev| tier < prev && !self.tiers[prev as usize].is_empty());

        let queue = &mut self.tiers[tier as usize];
        let first = queue.pop_front()?;
        let mut entries = vec![first];
        if entries[0].title_only {
            while entries.len() < QUEUE_TITLE_BATCH_MAX
                && queue.front().is_some_and(|e| e.title_only)
            {
                if let Some(next) = queue.pop_front() {
                    entries.push(next);
                }
            }
        }

        self.in_flight = Some(InFlightUnit {
            tier,
            entries: entries.clone(),
        });
        self.last_tier = Some(tier);
        Some(QueueUnit {
            tier,
            entries,
            preempted_from,
        })
    }

    /// Clears the in-flight unit and updates run counters from `outcomes`.
    pub fn finish_unit(&mut self, outcomes: &[UnitItemOutcome]) {
        self.in_flight = None;
        for outcome in outcomes {
            self.stats.completed = self.stats.completed.saturating_add(1);
            match outcome {
                UnitItemOutcome::Translated => {
                    self.stats.succeeded = self.stats.succeeded.saturating_add(1);
                }
                UnitItemOutcome::Failed => {
                    self.stats.failed = self.stats.failed.saturating_add(1);
                }
                UnitItemOutcome::Skipped => {}
            }
        }
    }

    /// Clears a source-evicted in-flight unit and subtracts its entry count from an active total.
    pub fn abort_unit(&mut self) {
        if let Some(unit) = self.in_flight.take()
            && self.run_active
        {
            self.stats.total = self.stats.total.saturating_sub(unit.entries.len() as u32);
        }
    }

    /// Removes all queued (non-in-flight) entries belonging to `source`.
    pub fn evict_source(&mut self, source: TranslationSource) -> u32 {
        let mut removed = 0u32;
        for &tier in source.tiers() {
            let queue = &mut self.tiers[tier as usize];
            removed += queue.len() as u32;
            queue.clear();
        }
        if self.run_active {
            self.stats.total = self.stats.total.saturating_sub(removed);
        }
        removed
    }

    /// Returns `(tier, first_title, entry_count)` for the currently executing unit.
    pub fn in_flight(&self) -> Option<(TranslationTier, &str, usize)> {
        self.in_flight
            .as_ref()
            .map(|u| (u.tier, u.entries[0].title.as_str(), u.entries.len()))
    }

    /// Starts a new run with `0 / (queued + in_flight)` counters and dynamic denominator tracking.
    pub fn begin_run(&mut self) {
        self.run_active = true;
        self.last_tier = None;
        let queued: u32 = self.tiers.iter().map(|q| q.len() as u32).sum();
        let inflight = self
            .in_flight
            .as_ref()
            .map_or(0, |u| u.entries.len() as u32);
        self.stats = RunStats {
            completed: 0,
            total: queued + inflight,
            succeeded: 0,
            failed: 0,
        };
    }

    /// Ends the active run, freezing `stats` against subsequent `submit`/`evict_source` calls.
    pub fn end_run(&mut self) {
        self.run_active = false;
    }

    pub fn stats(&self) -> &RunStats {
        &self.stats
    }

    pub fn remaining(&self) -> TierCounts {
        TierCounts {
            active_search: self.tiers[TranslationTier::ActiveSearch as usize].len() as u32,
            rss_pool: self.tiers[TranslationTier::RssPool as usize].len() as u32,
            bookmarks: self.tiers[TranslationTier::Bookmarks as usize].len() as u32,
            rss_rest: self.tiers[TranslationTier::RssRest as usize].len() as u32,
        }
    }

    /// Clears all queued and in-flight entries without modifying frozen/current `stats`.
    pub fn clear(&mut self) {
        for queue in &mut self.tiers {
            queue.clear();
        }
        self.in_flight = None;
        self.last_tier = None;
    }

    pub fn is_empty(&self) -> bool {
        self.in_flight.is_none() && self.tiers.iter().all(VecDeque::is_empty)
    }

    fn is_in_flight(&self, id: &str) -> bool {
        self.in_flight
            .as_ref()
            .is_some_and(|u| u.entries.iter().any(|e| e.id == id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(id: &str, tier: TranslationTier) -> QueueEntry {
        QueueEntry {
            id: id.to_owned(),
            tier,
            title: format!("Title {id}"),
            title_only: false,
        }
    }

    fn title(id: &str, tier: TranslationTier) -> QueueEntry {
        QueueEntry {
            id: id.to_owned(),
            tier,
            title: format!("Title {id}"),
            title_only: true,
        }
    }

    fn unit_ids(unit: &QueueUnit) -> Vec<&str> {
        unit.entries.iter().map(|e| e.id.as_str()).collect()
    }

    #[test]
    fn tier_ordering_dequeues_p0_through_p3() {
        let mut q = TranslationQueue::default();
        q.submit(TranslationTier::RssRest, vec![body("p3", TranslationTier::RssRest)]);
        q.submit(TranslationTier::Bookmarks, vec![body("p2", TranslationTier::Bookmarks)]);
        q.submit(TranslationTier::RssPool, vec![body("p1", TranslationTier::RssPool)]);
        q.submit(TranslationTier::ActiveSearch, vec![body("p0", TranslationTier::ActiveSearch)]);

        let mut order = Vec::new();
        while let Some(unit) = q.next_unit() {
            order.push((unit.tier, unit.entries[0].id.clone()));
            q.finish_unit(&[UnitItemOutcome::Translated]);
        }

        assert_eq!(
            order,
            vec![
                (TranslationTier::ActiveSearch, "p0".to_owned()),
                (TranslationTier::RssPool, "p1".to_owned()),
                (TranslationTier::Bookmarks, "p2".to_owned()),
                (TranslationTier::RssRest, "p3".to_owned()),
            ]
        );
        assert_eq!(TranslationTier::ActiveSearch.source(), TranslationSource::ActiveSearch);
        assert_eq!(TranslationTier::RssPool.source(), TranslationSource::Rss);
        assert_eq!(TranslationTier::RssRest.source(), TranslationSource::Rss);
        assert_eq!(TranslationTier::Bookmarks.source(), TranslationSource::Bookmarks);
        assert_eq!(
            TranslationSource::Rss.tiers(),
            &[TranslationTier::RssPool, TranslationTier::RssRest]
        );
        assert_eq!(TranslationTier::ActiveSearch.label(), "主动搜索");
        assert_eq!(TranslationTier::RssPool.label(), "RSS 推荐");
        assert_eq!(TranslationTier::Bookmarks.label(), "外部收藏");
        assert_eq!(TranslationTier::RssRest.label(), "RSS 其余");
    }

    #[test]
    fn submit_dedupes_queued_ids_and_ignores_in_flight_ids() {
        let mut q = TranslationQueue::default();
        let added = q.submit(
            TranslationTier::RssRest,
            vec![
                body("a", TranslationTier::RssRest),
                body("b", TranslationTier::RssRest),
                body("a", TranslationTier::RssRest),
            ],
        );
        assert_eq!(added, 2);

        let unit = q.next_unit().unwrap();
        assert_eq!(unit_ids(&unit), vec!["a"]);

        // Re-submitting an in-flight item even at P0 must be ignored.
        let added_again = q.submit(
            TranslationTier::ActiveSearch,
            vec![body("a", TranslationTier::ActiveSearch)],
        );
        assert_eq!(added_again, 0);
        assert_eq!(
            q.remaining(),
            TierCounts {
                active_search: 0,
                rss_pool: 0,
                bookmarks: 0,
                rss_rest: 1,
            }
        );
    }

    #[test]
    fn submit_reorders_same_tier_preserving_unlisted_tail() {
        let mut q = TranslationQueue::default();
        q.submit(
            TranslationTier::RssPool,
            vec![
                body("a", TranslationTier::RssPool),
                body("b", TranslationTier::RssPool),
                body("c", TranslationTier::RssPool),
            ],
        );
        let added = q.submit(
            TranslationTier::RssPool,
            vec![
                body("c", TranslationTier::RssPool),
                body("d", TranslationTier::RssPool),
            ],
        );
        assert_eq!(added, 1);

        let mut order = Vec::new();
        while let Some(unit) = q.next_unit() {
            order.push(unit.entries[0].id.clone());
            q.finish_unit(&[UnitItemOutcome::Translated]);
        }
        assert_eq!(order, vec!["c", "d", "a", "b"]);
    }

    #[test]
    fn submit_promotes_p3_to_p1_without_growing_total() {
        let mut q = TranslationQueue::default();
        q.submit(
            TranslationTier::RssRest,
            vec![
                body("x", TranslationTier::RssRest),
                body("y", TranslationTier::RssRest),
            ],
        );
        q.begin_run();
        assert_eq!(q.stats().total, 2);

        let added = q.submit(
            TranslationTier::RssPool,
            vec![body("x", TranslationTier::RssPool)],
        );
        assert_eq!(added, 0);
        assert_eq!(q.stats().total, 2);
        assert_eq!(
            q.remaining(),
            TierCounts {
                active_search: 0,
                rss_pool: 1,
                bookmarks: 0,
                rss_rest: 1,
            }
        );

        let first = q.next_unit().unwrap();
        assert_eq!(first.tier, TranslationTier::RssPool);
        assert_eq!(unit_ids(&first), vec!["x"]);
    }

    #[test]
    fn submit_never_downgrades_same_source_but_migrates_cross_source_ownership() {
        let mut q = TranslationQueue::default();
        q.submit(
            TranslationTier::RssPool,
            vec![body("rss_1", TranslationTier::RssPool)],
        );
        let added = q.submit(
            TranslationTier::RssRest,
            vec![body("rss_1", TranslationTier::RssRest)],
        );
        assert_eq!(added, 0);
        assert_eq!(
            q.remaining(),
            TierCounts {
                active_search: 0,
                rss_pool: 1,
                bookmarks: 0,
                rss_rest: 0,
            }
        );

        // Cross-source ownership change (e.g., ActiveSearch item merged into Bookmarks):
        q.submit(
            TranslationTier::ActiveSearch,
            vec![body("a", TranslationTier::ActiveSearch)],
        );
        q.begin_run();
        assert_eq!(q.stats().total, 2);
        let migrated = q.submit(
            TranslationTier::Bookmarks,
            vec![body("a", TranslationTier::Bookmarks)],
        );
        assert_eq!(migrated, 0);
        assert_eq!(q.stats().total, 2);
        assert_eq!(
            q.remaining(),
            TierCounts {
                active_search: 0,
                rss_pool: 1,
                bookmarks: 1,
                rss_rest: 0,
            }
        );
    }

    #[test]
    fn next_unit_batches_consecutive_title_only_up_to_12_and_stops_at_body() {
        let mut q = TranslationQueue::default();
        let mut entries: Vec<QueueEntry> = (1..=14)
            .map(|i| title(&format!("t{i}"), TranslationTier::RssPool))
            .collect();
        entries.push(body("b1", TranslationTier::RssPool));
        entries.push(title("t15", TranslationTier::RssPool));
        q.submit(TranslationTier::RssPool, entries);

        let first = q.next_unit().unwrap();
        assert_eq!(first.entries.len(), QUEUE_TITLE_BATCH_MAX);
        assert_eq!(first.entries[0].id, "t1");
        assert_eq!(first.entries[11].id, "t12");
        q.finish_unit(&[]);

        let second = q.next_unit().unwrap();
        assert_eq!(unit_ids(&second), vec!["t13", "t14"]);
        q.finish_unit(&[]);

        let third = q.next_unit().unwrap();
        assert_eq!(unit_ids(&third), vec!["b1"]);
        q.finish_unit(&[]);

        let fourth = q.next_unit().unwrap();
        assert_eq!(unit_ids(&fourth), vec!["t15"]);
    }

    #[test]
    fn next_unit_never_merges_title_only_across_tiers() {
        let mut q = TranslationQueue::default();
        q.submit(TranslationTier::ActiveSearch, vec![title("p0_t", TranslationTier::ActiveSearch)]);
        q.submit(TranslationTier::RssPool, vec![title("p1_t", TranslationTier::RssPool)]);

        let first = q.next_unit().unwrap();
        assert_eq!(first.tier, TranslationTier::ActiveSearch);
        assert_eq!(unit_ids(&first), vec!["p0_t"]);
        q.finish_unit(&[]);

        let second = q.next_unit().unwrap();
        assert_eq!(second.tier, TranslationTier::RssPool);
        assert_eq!(unit_ids(&second), vec!["p1_t"]);
    }

    #[test]
    fn next_unit_sets_preempted_from_only_when_higher_tier_takes_over_nonempty_prev() {
        let mut q = TranslationQueue::default();
        q.submit(
            TranslationTier::RssRest,
            vec![
                body("r1", TranslationTier::RssRest),
                body("r2", TranslationTier::RssRest),
            ],
        );

        let u1 = q.next_unit().unwrap();
        assert_eq!(u1.preempted_from, None);
        q.finish_unit(&[UnitItemOutcome::Translated]);

        q.submit(
            TranslationTier::ActiveSearch,
            vec![body("a1", TranslationTier::ActiveSearch)],
        );
        let u2 = q.next_unit().unwrap();
        assert_eq!(u2.tier, TranslationTier::ActiveSearch);
        assert_eq!(u2.preempted_from, Some(TranslationTier::RssRest));
        q.finish_unit(&[UnitItemOutcome::Translated]);

        // Returning to the lower tier is not preemption.
        let u3 = q.next_unit().unwrap();
        assert_eq!(u3.tier, TranslationTier::RssRest);
        assert_eq!(u3.preempted_from, None);
        q.finish_unit(&[UnitItemOutcome::Translated]);

        // Previous tier is now empty, so a new higher-tier arrival does not preempt.
        q.submit(
            TranslationTier::ActiveSearch,
            vec![body("a2", TranslationTier::ActiveSearch)],
        );
        let u4 = q.next_unit().unwrap();
        assert_eq!(u4.preempted_from, None);
    }

    #[test]
    fn evict_source_clears_only_matching_queued_tiers_and_shrinks_active_total() {
        let mut q = TranslationQueue::default();
        q.submit(TranslationTier::ActiveSearch, vec![body("p0", TranslationTier::ActiveSearch)]);
        q.submit(
            TranslationTier::RssPool,
            vec![body("p1_a", TranslationTier::RssPool), body("p1_b", TranslationTier::RssPool)],
        );
        q.submit(TranslationTier::Bookmarks, vec![body("p2", TranslationTier::Bookmarks)]);
        q.submit(TranslationTier::RssRest, vec![body("p3", TranslationTier::RssRest)]);
        q.begin_run();

        // Put a P0 item in-flight, then evict RSS: in-flight P0 stays intact.
        let _ = q.next_unit().unwrap();
        let evicted = q.evict_source(TranslationSource::Rss);
        assert_eq!(evicted, 3);
        assert_eq!(q.stats().total, 2);
        assert_eq!(
            q.remaining(),
            TierCounts {
                active_search: 0,
                rss_pool: 0,
                bookmarks: 1,
                rss_rest: 0,
            }
        );
        assert!(q.in_flight().is_some());
    }

    #[test]
    fn abort_unit_clears_in_flight_and_shrinks_active_total() {
        let mut q = TranslationQueue::default();
        q.submit(
            TranslationTier::Bookmarks,
            vec![
                title("t1", TranslationTier::Bookmarks),
                title("t2", TranslationTier::Bookmarks),
                body("b1", TranslationTier::Bookmarks),
            ],
        );
        q.begin_run();
        assert_eq!(q.stats().total, 3);

        let u = q.next_unit().unwrap();
        assert_eq!(u.entries.len(), 2);
        q.abort_unit();
        assert!(q.in_flight().is_none());
        assert_eq!(q.stats().total, 1);
        assert_eq!(q.stats().completed, 0);
    }

    #[test]
    fn active_run_submit_grows_total_and_end_run_freezes_stats() {
        let mut q = TranslationQueue::default();
        q.submit(TranslationTier::RssPool, vec![body("a", TranslationTier::RssPool)]);
        q.begin_run();

        q.submit(
            TranslationTier::RssPool,
            vec![
                body("a", TranslationTier::RssPool),
                body("b", TranslationTier::RssPool),
            ],
        );
        assert_eq!(q.stats().total, 2);

        let _ = q.next_unit().unwrap();
        q.finish_unit(&[UnitItemOutcome::Translated]);
        let _ = q.next_unit().unwrap();
        q.finish_unit(&[UnitItemOutcome::Failed]);
        q.end_run();

        let frozen = q.stats().clone();
        assert_eq!(
            frozen,
            RunStats {
                completed: 2,
                total: 2,
                succeeded: 1,
                failed: 1,
            }
        );

        q.submit(
            TranslationTier::Bookmarks,
            vec![
                body("c", TranslationTier::Bookmarks),
                body("d", TranslationTier::Bookmarks),
            ],
        );
        assert_eq!(q.stats(), &frozen);
        q.evict_source(TranslationSource::Bookmarks);
        assert_eq!(q.stats(), &frozen);
    }

    #[test]
    fn begin_run_resets_stats_from_zero_over_current_len() {
        let mut q = TranslationQueue::default();
        q.submit(TranslationTier::RssPool, vec![body("a", TranslationTier::RssPool)]);
        q.begin_run();
        let _ = q.next_unit().unwrap();
        q.finish_unit(&[UnitItemOutcome::Translated]);
        q.end_run();

        q.submit(
            TranslationTier::ActiveSearch,
            vec![
                body("b", TranslationTier::ActiveSearch),
                body("c", TranslationTier::ActiveSearch),
            ],
        );
        q.begin_run();
        assert_eq!(
            q.stats(),
            &RunStats {
                completed: 0,
                total: 2,
                succeeded: 0,
                failed: 0,
            }
        );
    }

    #[test]
    fn finish_unit_counts_translated_failed_and_skipped() {
        let mut q = TranslationQueue::default();
        q.submit(
            TranslationTier::RssPool,
            vec![
                title("t1", TranslationTier::RssPool),
                title("t2", TranslationTier::RssPool),
                title("t3", TranslationTier::RssPool),
            ],
        );
        q.begin_run();
        let _ = q.next_unit().unwrap();
        q.finish_unit(&[
            UnitItemOutcome::Translated,
            UnitItemOutcome::Failed,
            UnitItemOutcome::Skipped,
        ]);
        assert!(q.in_flight().is_none());
        assert_eq!(
            q.stats(),
            &RunStats {
                completed: 3,
                total: 3,
                succeeded: 1,
                failed: 1,
            }
        );
    }

    #[test]
    fn in_flight_and_clear_preserve_stats_and_report_empty() {
        let mut q = TranslationQueue::default();
        assert!(q.is_empty());
        assert!(q.in_flight().is_none());

        q.submit(
            TranslationTier::RssRest,
            vec![
                title("t1", TranslationTier::RssRest),
                title("t2", TranslationTier::RssRest),
                body("b1", TranslationTier::RssRest),
            ],
        );
        q.begin_run();
        let _ = q.next_unit().unwrap();
        assert_eq!(
            q.in_flight(),
            Some((TranslationTier::RssRest, "Title t1", 2))
        );
        assert!(!q.is_empty());

        q.clear();
        assert!(q.is_empty());
        assert!(q.in_flight().is_none());
        assert_eq!(q.remaining(), TierCounts::default());
        assert_eq!(q.stats().total, 3);
    }
}
