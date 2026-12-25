use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use free_translate::error::EngineError;
use free_translate::ports::{Clock, RngSource};
use free_translate::scheduler::hedge_runner::{
    HedgeAttemptOptions, HedgeCandidate, HedgeConfig, HedgeRunner,
};
use free_translate::scheduler::request_scheduler::{
    BucketKey, BucketLimit, RequestScheduler, ScheduleKey, SchedulerConfig, SchedulerError,
};
use free_translate::scheduler::routing_policy::{
    DECAY_WINDOW_MS, FreeRoutingPolicy, MAX_COOLDOWN_MS, ProviderPerf, WeightedCandidate,
    dynamic_weight, effective_weight, hedge_delay_ms, largest_remainder_tenths,
    observe_performance, select_weighted,
};
use free_translate::scheduler::strategy_memory::{
    ALIGNMENT_TTLS_MS, FreeStrategyMemory, MAX_STRATEGY_AGE_MS, MAX_STRATEGY_ENTRIES,
    StrategyFailureKind, StrategyState, TIMEOUT_TTLS_MS,
};
use free_translate::types::{
    FailureCategory, PersistedMetrics, PersistedStrategyEntry, PoolRoutingMode, Priority,
    TransportLease,
};
use proptest::prelude::*;
use tokio_util::sync::CancellationToken;

#[derive(Clone, Default)]
struct FakeClock {
    now_ms: Arc<AtomicU64>,
}

impl FakeClock {
    fn new(initial_ms: u64) -> Self {
        Self {
            now_ms: Arc::new(AtomicU64::new(initial_ms)),
        }
    }

    fn advance(&self, delta_ms: u64) {
        self.now_ms.fetch_add(delta_ms, Ordering::SeqCst);
    }
}

impl Clock for FakeClock {
    fn now_ms(&self) -> u64 {
        self.now_ms.load(Ordering::SeqCst)
    }
}

#[test]
fn routing_ema_slowdown_immediate_recovery_smooth_and_24h_decay() {
    // Cold start uses first observed latency directly.
    let first = observe_performance(None, true, 400.0, 1_000);
    assert!((first.reliability - 1.0).abs() < 1e-9);
    assert!((first.latency_ms - 400.0).abs() < 1e-9);

    // Slowdown is reflected immediately (obs > EMA).
    let slow = observe_performance(Some(first), true, 2_000.0, 2_000);
    assert!((slow.latency_ms - 2_000.0).abs() < 1e-9);
    assert!((slow.reliability - 1.0).abs() < 1e-9);

    // Speedup recovers smoothly via 0.75 * prev + 0.25 * obs = 1600.
    let faster = observe_performance(Some(slow), true, 400.0, 3_000);
    assert!((faster.latency_ms - 1_600.0).abs() < 1e-9);

    // Failure drops reliability by 0.25 factor (0.75 * 1.0) and preserves previous latency.
    let failed = observe_performance(Some(faster), false, 5_000.0, 4_000);
    assert!((failed.reliability - 0.75).abs() < 1e-9);
    assert!((failed.latency_ms - 1_600.0).abs() < 1e-9);

    // Half-way (12h) decays linearly toward prior (reliability=1.0, latency=1000.0).
    let w_now = dynamic_weight(4.0, Some(failed), 4_000);
    let w_half = dynamic_weight(4.0, Some(failed), 4_000 + DECAY_WINDOW_MS / 2);
    let w_full = dynamic_weight(4.0, Some(failed), 4_000 + DECAY_WINDOW_MS);
    assert!(w_now < w_half && w_half < w_full);
    assert!((w_full - 4.0).abs() < 1e-9);

    // Hedge delay formula: clamp(lat * 1.5, 800, 2000), cold start 1500ms.
    assert_eq!(hedge_delay_ms(None), 1_500);
    assert_eq!(
        hedge_delay_ms(Some(ProviderPerf {
            reliability: 1.0,
            latency_ms: 300.0,
            observed_at_ms: 0,
        })),
        800
    );
    assert_eq!(
        hedge_delay_ms(Some(ProviderPerf {
            reliability: 1.0,
            latency_ms: 1_200.0,
            observed_at_ms: 0,
        })),
        1_800
    );
    assert_eq!(
        hedge_delay_ms(Some(ProviderPerf {
            reliability: 1.0,
            latency_ms: 5_000.0,
            observed_at_ms: 0,
        })),
        2_000
    );
}

#[test]
fn routing_five_category_backoff_and_retry_after() {
    let policy = FreeRoutingPolicy::new();

    // Request failure never cools down.
    let req = policy.failure_cooldown(FailureCategory::Request, None, 3, 0.9);
    assert_eq!(req.duration_ms, 0);

    // RateLimit: 5m base, 6h cap, positive jitter [1.0, 1.2].
    let rl_min = policy.failure_cooldown(FailureCategory::RateLimit, None, 1, 0.0);
    let rl_max = policy.failure_cooldown(FailureCategory::RateLimit, None, 1, 1.0);
    assert_eq!(rl_min.duration_ms, 300_000);
    assert_eq!(rl_max.duration_ms, 360_000);
    let rl_cap = policy.failure_cooldown(FailureCategory::RateLimit, None, 20, 0.0);
    assert_eq!(rl_cap.duration_ms, 6 * 3_600_000);

    // Quota: 24h base/cap.
    let q = policy.failure_cooldown(FailureCategory::Quota, None, 1, 0.0);
    assert_eq!(q.duration_ms, 86_400_000);

    // Blocked: 6h base, 24h cap.
    let b1 = policy.failure_cooldown(FailureCategory::Blocked, None, 1, 0.0);
    let b4 = policy.failure_cooldown(FailureCategory::Blocked, None, 4, 0.0);
    assert_eq!(b1.duration_ms, 6 * 3_600_000);
    assert_eq!(b4.duration_ms, 24 * 3_600_000);

    // Unavailable: 60s base, 30m cap.
    let u1 = policy.failure_cooldown(FailureCategory::Unavailable, None, 1, 0.0);
    let u10 = policy.failure_cooldown(FailureCategory::Unavailable, None, 10, 0.0);
    assert_eq!(u1.duration_ms, 60_000);
    assert_eq!(u10.duration_ms, 30 * 60_000);

    // Explicit Retry-After is clamped to [1_000ms, 7d].
    let ra_low = policy.failure_cooldown(
        FailureCategory::RateLimit,
        Some(Duration::from_millis(200)),
        1,
        1.0,
    );
    let ra_high = policy.failure_cooldown(
        FailureCategory::RateLimit,
        Some(Duration::from_secs(30 * 86_400)),
        1,
        1.0,
    );
    assert_eq!(ra_low.duration_ms, 1_000);
    assert_eq!(ra_high.duration_ms, MAX_COOLDOWN_MS);
}

#[test]
fn routing_weighted_selection_accounts_for_inflight_load() {
    let w_idle = effective_weight(4.0, 0);
    let w_busy = effective_weight(4.0, 3);
    assert!((w_idle - 4.0).abs() < 1e-9);
    assert!((w_busy - 1.0).abs() < 1e-9);

    let candidates = [
        WeightedCandidate {
            id: "fast",
            weight: w_idle,
        },
        WeightedCandidate {
            id: "busy",
            weight: w_busy,
        },
    ];
    assert_eq!(select_weighted(&candidates, 0.0), Some("fast"));
    assert_eq!(select_weighted(&candidates, 0.79), Some("fast"));
    assert_eq!(select_weighted(&candidates, 0.81), Some("busy"));

    let _clock = FakeClock::new(0);
}

proptest! {
    #[test]
    fn largest_remainder_tenths_always_sums_to_1000(
        weights in proptest::collection::vec(0.01f64..1000.0, 1..32)
    ) {
        let tenths = largest_remainder_tenths(&weights);
        prop_assert_eq!(tenths.len(), weights.len());
        let sum: u32 = tenths.iter().map(|&v| u32::from(v)).sum();
        prop_assert_eq!(sum, 1000);
    }

    #[test]
    fn failure_cooldown_jitter_never_shortens_base_window(
        failures in 1u32..100,
        rng in 0.0f64..=1.0,
    ) {
        let policy = FreeRoutingPolicy::new();
        let base_rl = policy.failure_cooldown(FailureCategory::RateLimit, None, failures, 0.0).duration_ms;
        let jittered_rl = policy.failure_cooldown(FailureCategory::RateLimit, None, failures, rng).duration_ms;
        prop_assert!(jittered_rl >= base_rl);
        prop_assert!(jittered_rl <= MAX_COOLDOWN_MS);
    }
}

#[test]
fn strategy_memory_transitions_ttl_single_probe_and_recovery() {
    let clock = FakeClock::new(10_000);
    let mem = FreeStrategyMemory::with_clock(Arc::new(clock.clone()));

    assert_eq!(mem.peek_state("google"), StrategyState::Normal);
    let lease0 = mem.acquire_strategy("google");
    assert_eq!(lease0.state(), StrategyState::Normal);
    assert!(!lease0.is_probing());
    assert_eq!(lease0.batch_limits(10, 1_000), (10, 1_000));
    drop(lease0);

    // 1st timeout -> Reduced (30m TTL, halved limits)
    mem.record_failure("google", StrategyFailureKind::Timeout);
    assert_eq!(mem.peek_state("google"), StrategyState::Reduced);
    let lease1 = mem.acquire_strategy("google");
    assert_eq!(lease1.state(), StrategyState::Reduced);
    assert!(!lease1.is_probing());
    assert_eq!(lease1.batch_limits(10, 1_000), (5, 500));
    assert_eq!(lease1.batch_limits(1, 1), (1, 1));
    // Success while in Reduced mode must NOT clear degradation.
    mem.record_success("google", lease1.state());
    assert_eq!(mem.peek_state("google"), StrategyState::Reduced);
    drop(lease1);

    let snap1 = mem.snapshot();
    assert_eq!(snap1["google"].failures, 1);
    assert_eq!(snap1["google"].retry_at_ms, 10_000 + TIMEOUT_TTLS_MS[0]);

    // 2nd timeout -> still Reduced (2h TTL)
    clock.advance(1_000);
    mem.record_failure("google", StrategyFailureKind::Timeout);
    assert_eq!(mem.peek_state("google"), StrategyState::Reduced);
    assert_eq!(
        mem.snapshot()["google"].retry_at_ms,
        11_000 + TIMEOUT_TTLS_MS[1]
    );

    // 3rd timeout -> Disabled (6h TTL)
    clock.advance(1_000);
    mem.record_failure("google", StrategyFailureKind::Timeout);
    assert_eq!(mem.peek_state("google"), StrategyState::Disabled);
    assert_eq!(
        mem.snapshot()["google"].retry_at_ms,
        12_000 + ALIGNMENT_TTLS_MS[0]
    );
    let lease_dis = mem.acquire_strategy("google");
    assert_eq!(lease_dis.batch_limits(10, 1_000), (0, 0));
    drop(lease_dis);

    // After TTL expires, exactly one caller enters Probing; concurrent caller sees Disabled.
    clock.advance(ALIGNMENT_TTLS_MS[0]);
    assert_eq!(mem.peek_state("google"), StrategyState::Probing);
    let probe = mem.acquire_strategy("google");
    assert_eq!(probe.state(), StrategyState::Probing);
    assert!(probe.is_probing());
    let concurrent = mem.acquire_strategy("google");
    assert_eq!(concurrent.state(), StrategyState::Disabled);
    assert!(!concurrent.is_probing());
    drop(concurrent);

    // Dropping probe without recording outcome releases the probing lock.
    drop(probe);
    assert_eq!(mem.peek_state("google"), StrategyState::Probing);
    let probe2 = mem.acquire_strategy("google");
    assert_eq!(probe2.state(), StrategyState::Probing);
    assert!(probe2.is_probing());
    mem.record_success("google", probe2.state());
    drop(probe2);
    assert_eq!(mem.peek_state("google"), StrategyState::Normal);
    assert!(mem.snapshot().is_empty());
}

#[test]
fn strategy_memory_alignment_protocol_disable_immediately_and_cap_64_age_7d() {
    let clock = FakeClock::new(0);
    let mem = FreeStrategyMemory::with_clock(Arc::new(clock.clone()));

    mem.record_failure("microsoft", StrategyFailureKind::Alignment);
    assert_eq!(mem.peek_state("microsoft"), StrategyState::Disabled);
    assert_eq!(
        mem.snapshot()["microsoft"].retry_at_ms,
        ALIGNMENT_TTLS_MS[0]
    );

    mem.record_failure("microsoft", StrategyFailureKind::Protocol);
    assert_eq!(mem.snapshot()["microsoft"].failures, 2);
    assert_eq!(
        mem.snapshot()["microsoft"].retry_at_ms,
        ALIGNMENT_TTLS_MS[1]
    );

    mem.record_failure("microsoft", StrategyFailureKind::Alignment);
    assert_eq!(mem.snapshot()["microsoft"].failures, 3);
    assert_eq!(
        mem.snapshot()["microsoft"].retry_at_ms,
        ALIGNMENT_TTLS_MS[2]
    );

    // Insert 70 distinct keys; only most recent 64 remain.
    for i in 0..70u32 {
        clock.advance(10);
        mem.record_failure(&format!("p{i}"), StrategyFailureKind::Timeout);
    }
    let snap = mem.snapshot();
    assert_eq!(snap.len(), MAX_STRATEGY_ENTRIES);
    assert!(!snap.contains_key("microsoft"));
    assert!(!snap.contains_key("p0"));
    assert!(snap.contains_key("p69"));

    // Entries older than 7 days are pruned.
    clock.advance(MAX_STRATEGY_AGE_MS + 1);
    assert!(mem.snapshot().is_empty());

    // Invalid persisted entries (Normal / 0 failures / stale) are ignored on load.
    let mut loaded = std::collections::BTreeMap::new();
    loaded.insert(
        "valid".to_string(),
        PersistedStrategyEntry {
            state: StrategyState::Reduced,
            failures: 1,
            retry_at_ms: clock.now_ms() + 60_000,
            updated_at_ms: clock.now_ms(),
        },
    );
    loaded.insert(
        "bad_state".to_string(),
        PersistedStrategyEntry {
            state: StrategyState::Normal,
            failures: 1,
            retry_at_ms: clock.now_ms() + 60_000,
            updated_at_ms: clock.now_ms(),
        },
    );
    loaded.insert(
        "bad_fail".to_string(),
        PersistedStrategyEntry {
            state: StrategyState::Disabled,
            failures: 0,
            retry_at_ms: clock.now_ms() + 60_000,
            updated_at_ms: clock.now_ms(),
        },
    );
    mem.load_snapshot(loaded);
    assert_eq!(mem.snapshot().len(), 1);
    assert_eq!(mem.peek_state("valid"), StrategyState::Reduced);
    mem.reset(Some("valid"));
    assert!(mem.snapshot().is_empty());
}

#[tokio::test]
async fn scheduler_enforces_strict_4_to_1_anti_starvation() {
    let clock = FakeClock::new(1_000);
    let scheduler = RequestScheduler::with_clock(
        SchedulerConfig {
            global_max_concurrency: 1,
            global_rps: 1_000,
            global_rpm: 10_000,
            quota_recovery_window: Duration::from_millis(60_000),
            interactive_streak_limit: 4,
        },
        Arc::new(clock.clone()),
    );

    let key = ScheduleKey::new("google");
    let cancel = CancellationToken::new();
    let blocker = scheduler
        .acquire(key.clone(), Priority::Interactive, 60_000, &cancel)
        .await
        .expect("blocker permit");

    let log = Arc::new(parking_lot::Mutex::new(Vec::<String>::new()));
    let mut handles = Vec::new();

    for i in 1..=9 {
        let s = scheduler.clone();
        let k = key.clone();
        let c = cancel.clone();
        let log = Arc::clone(&log);
        handles.push(tokio::spawn(async move {
            let permit = s
                .acquire(k, Priority::Interactive, 60_000, &c)
                .await
                .expect("interactive permit");
            log.lock().push(format!("I{i}"));
            tokio::task::yield_now().await;
            drop(permit);
        }));
        tokio::task::yield_now().await;
    }

    for j in 1..=2 {
        let s = scheduler.clone();
        let k = key.clone();
        let c = cancel.clone();
        let log = Arc::clone(&log);
        handles.push(tokio::spawn(async move {
            let permit = s
                .acquire(k, Priority::Batch, 60_000, &c)
                .await
                .expect("batch permit");
            log.lock().push(format!("B{j}"));
            tokio::task::yield_now().await;
            drop(permit);
        }));
        tokio::task::yield_now().await;
    }

    assert_eq!(scheduler.pending_count(), 11);
    drop(blocker);

    for h in handles {
        h.await.expect("task joined");
    }

    let order = log.lock().clone();
    assert_eq!(
        order,
        vec![
            "I1", "I2", "I3", "I4", "B1", "I5", "I6", "I7", "I8", "B2", "I9"
        ]
    );
}

#[tokio::test]
async fn scheduler_enforces_service_and_model_buckets_and_deadline_heap() {
    let clock = FakeClock::new(10_000);
    let scheduler = RequestScheduler::with_clock(
        SchedulerConfig {
            global_max_concurrency: 10,
            global_rps: 100,
            global_rpm: 1_000,
            quota_recovery_window: Duration::from_millis(60_000),
            interactive_streak_limit: 4,
        },
        Arc::new(clock.clone()),
    );
    scheduler.set_bucket_limit(
        BucketKey::service("lindat"),
        BucketLimit {
            concurrency: 2,
            per_second: 10,
            per_minute: 100,
        },
    );
    scheduler.set_bucket_limit(
        BucketKey::model("lindat", "en-cs"),
        BucketLimit {
            concurrency: 1,
            per_second: 1,
            per_minute: 10,
        },
    );

    let cancel = CancellationToken::new();
    let model_key = ScheduleKey::new("lindat").with_model("en-cs");
    let p1 = scheduler
        .acquire(model_key.clone(), Priority::Interactive, 30_000, &cancel)
        .await
        .expect("first model permit");

    // Different model under same service shares service concurrency (2).
    let other_key = ScheduleKey::new("lindat").with_model("en-de");
    let p2 = scheduler
        .acquire(other_key, Priority::Interactive, 30_000, &cancel)
        .await
        .expect("second service permit");

    // Spawn a cancelled waiter and an expiring waiter behind the blocked model slot.
    let cancel_token = CancellationToken::new();
    let s_cancel = scheduler.clone();
    let k_cancel = model_key.clone();
    let c_clone = cancel_token.clone();
    let h_cancel = tokio::spawn(async move {
        s_cancel
            .acquire(k_cancel, Priority::Interactive, 20_000, &c_clone)
            .await
    });
    let s_exp = scheduler.clone();
    let k_exp = model_key.clone();
    let c_exp = cancel.clone();
    let h_exp = tokio::spawn(async move {
        s_exp
            .acquire(k_exp, Priority::Interactive, 10_050, &c_exp)
            .await
    });
    tokio::task::yield_now().await;
    cancel_token.cancel();
    let cancel_res = h_cancel.await.expect("cancel task joined");
    assert!(matches!(cancel_res, Err(SchedulerError::Cancelled)));

    clock.advance(50);
    scheduler.poll();
    let exp_res = h_exp.await.expect("exp task joined");
    assert!(matches!(exp_res, Err(SchedulerError::DeadlineExceeded)));

    // Dropping p1 opens model slot, but 1 RPS still gates the next permit until +1000ms.
    drop(p1);
    let s_rps = scheduler.clone();
    let k_rps = model_key.clone();
    let c_rps = cancel.clone();
    let h_rps = tokio::spawn(async move {
        s_rps
            .acquire(k_rps, Priority::Interactive, 20_000, &c_rps)
            .await
    });
    tokio::task::yield_now().await;
    assert!(!h_rps.is_finished());
    clock.advance(950);
    scheduler.poll();
    let p3 = h_rps
        .await
        .expect("rps task joined")
        .expect("rps permit acquired");
    drop(p3);
    drop(p2);
}

#[tokio::test]
async fn scheduler_quota_scope_cooldown_fast_fails_and_recovers_after_60s() {
    let clock = FakeClock::new(100_000);
    let scheduler =
        RequestScheduler::with_clock(SchedulerConfig::default(), Arc::new(clock.clone()));
    let key = ScheduleKey::new("free_ai").with_quota_scope("scope-a");
    let cancel = CancellationToken::new();

    // 429 cooldown with explicit 5s Retry-After.
    scheduler.record_cooldown("scope-a", 429, Some(Duration::from_secs(5)));

    let err = scheduler
        .acquire(key.clone(), Priority::Interactive, 104_000, &cancel)
        .await
        .expect_err("deadline before cooldown must fast-fail");
    assert!(matches!(
        err,
        SchedulerError::Cooldown {
            status: 429,
            retry_after_ms: 5_000
        }
    ));

    // Advance past cooldown end (105_000), still inside 60s recovery window.
    clock.advance(5_000);
    let mut probe = scheduler
        .acquire(key.clone(), Priority::Interactive, 200_000, &cancel)
        .await
        .expect("single probe admitted after cooldown expires");
    probe.finish_ok();
    drop(probe);
    assert!(!scheduler.has_cooldown("scope-a"));

    // 503 with explicit 2s Retry-After is reclaimed after until + 60_000ms.
    scheduler.record_cooldown("scope-a", 503, Some(Duration::from_secs(2)));
    assert!(scheduler.has_cooldown("scope-a"));
    clock.advance(2_000 + 59_999);
    assert!(scheduler.has_cooldown("scope-a"));
    clock.advance(1);
    assert!(!scheduler.has_cooldown("scope-a"));
}

#[derive(Clone)]
struct DeterministicRng {
    value: f64,
}

impl RngSource for DeterministicRng {
    fn next_f64(&self) -> f64 {
        self.value
    }
}

#[tokio::test]
async fn hedge_credit_conservation_cancel_slow_and_delayed_lease_release() {
    let clock = FakeClock::new(10_000);
    let rng = DeterministicRng { value: 0.0 };
    let runner = HedgeRunner::with_deps(
        HedgeConfig {
            pool_concurrency: 2,
        },
        FreeRoutingPolicy::new(),
        Arc::new(clock.clone()),
        Arc::new(rng),
    );
    assert_eq!(runner.hedge_credit_tenths(), 10);
    assert!(!runner.is_hedge_active());

    let candidates = vec![
        HedgeCandidate {
            id: "slow",
            label: "Slow",
            base_weight: 10.0,
            max_concurrency: 1,
            min_interval: Duration::ZERO,
        },
        HedgeCandidate {
            id: "fast",
            label: "Fast",
            base_weight: 1.0,
            max_concurrency: 1,
            min_interval: Duration::ZERO,
        },
    ];

    let slow_cancelled = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let held_stream_lease = Arc::new(parking_lot::Mutex::new(None::<TransportLease>));
    let (slow_started_tx, slow_started_rx) = tokio::sync::oneshot::channel();
    let slow_started_tx = Arc::new(parking_lot::Mutex::new(Some(slow_started_tx)));

    let slow_cancelled_cb = Arc::clone(&slow_cancelled);
    let held_stream_lease_cb = Arc::clone(&held_stream_lease);
    let slow_started_tx_cb = Arc::clone(&slow_started_tx);

    // Seed "slow" with low latency (400ms) -> hedge_delay clamps to 800ms.
    let mut metrics = std::collections::BTreeMap::new();
    metrics.insert(
        "slow".to_string(),
        PersistedMetrics {
            reliability: Some(1.0),
            latency_ms: Some(400.0),
            observed_at_ms: 10_000,
            last_used_ms: 10_000,
            failures: 0,
            generation: 1,
            retry_at_ms: 0,
        },
    );
    runner.load_persisted_metrics(metrics);

    let (release_slow_tx, release_slow_rx) = tokio::sync::oneshot::channel::<()>();
    let release_slow_rx = Arc::new(tokio::sync::Mutex::new(Some(release_slow_rx)));

    let opts = HedgeAttemptOptions {
        mode: PoolRoutingMode::Balanced,
        attempt_timeout: Duration::from_secs(5),
        deadline_at_ms: 30_000,
        cancel: CancellationToken::new(),
        outer_lease: None,
    };

    let res = runner
        .execute(&candidates, opts, move |id, cancel, lease, _timeout| {
            let slow_cancelled_cb = Arc::clone(&slow_cancelled_cb);
            let held_stream_lease_cb = Arc::clone(&held_stream_lease_cb);
            let slow_started_tx_cb = Arc::clone(&slow_started_tx_cb);
            let release_slow_rx = Arc::clone(&release_slow_rx);
            Box::pin(async move {
                if id == "slow" {
                    *held_stream_lease_cb.lock() = Some(lease);
                    if let Some(tx) = slow_started_tx_cb.lock().take() {
                        let _ = tx.send(());
                    }
                    let rx_opt = release_slow_rx.lock().await.take();
                    tokio::select! {
                        _ = cancel.cancelled() => {
                            slow_cancelled_cb.store(true, Ordering::SeqCst);
                            Err(EngineError::Cancelled)
                        }
                        _ = async move {
                            if let Some(rx) = rx_opt {
                                let _ = rx.await;
                            }
                        } => Ok("slow-val".to_string()),
                    }
                } else {
                    let _ = lease;
                    Ok("fast-val".to_string())
                }
            })
        })
        .await
        .expect("backup hedge should succeed");

    let _ = slow_started_rx.await;
    assert_eq!(res.provider_id, "fast");
    assert_eq!(res.value, "fast-val");
    // Credit was deducted 10 -> 0 on hedge launch, then refilled +2 on success -> 2.
    assert_eq!(runner.hedge_credit_tenths(), 2);

    // Wait briefly for slow cancellation signal to be observed.
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(slow_cancelled.load(Ordering::SeqCst));
    // TransportLease held by simulated response stream keeps hedge_active and pool slot alive.
    assert!(runner.is_hedge_active());
    assert!(runner.active_permits() >= 1);

    // Releasing the simulated response stream frees both the slot and hedge_active.
    *held_stream_lease.lock() = None;
    drop(release_slow_tx);
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(!runner.is_hedge_active());
    assert_eq!(runner.active_permits(), 0);
}

#[tokio::test]
async fn hedge_generation_prevents_stale_success_from_clearing_new_cooldown() {
    let clock = FakeClock::new(50_000);
    let runner = HedgeRunner::with_deps(
        HedgeConfig {
            pool_concurrency: 4,
        },
        FreeRoutingPolicy::new(),
        Arc::new(clock.clone()),
        Arc::new(DeterministicRng { value: 0.0 }),
    );

    let candidates = vec![HedgeCandidate {
        id: "p1",
        label: "P1",
        base_weight: 5.0,
        max_concurrency: 2,
        min_interval: Duration::ZERO,
    }];

    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (finish_tx, finish_rx) = tokio::sync::oneshot::channel::<()>();
    let started_tx = Arc::new(parking_lot::Mutex::new(Some(started_tx)));
    let finish_rx = Arc::new(tokio::sync::Mutex::new(Some(finish_rx)));

    let r1 = runner.clone();
    let c1 = candidates.clone();
    let h_stale = tokio::spawn(async move {
        r1.execute(
            &c1,
            HedgeAttemptOptions {
                mode: PoolRoutingMode::Sequential,
                attempt_timeout: Duration::from_secs(5),
                deadline_at_ms: 80_000,
                cancel: CancellationToken::new(),
                outer_lease: None,
            },
            move |_id, _cancel, _lease, _timeout| {
                let started_tx = Arc::clone(&started_tx);
                let finish_rx = Arc::clone(&finish_rx);
                Box::pin(async move {
                    if let Some(tx) = started_tx.lock().take() {
                        let _ = tx.send(());
                    }
                    if let Some(rx) = finish_rx.lock().await.take() {
                        let _ = rx.await;
                    }
                    Ok("stale-ok".to_string())
                })
            },
        )
        .await
    });

    started_rx.await.expect("stale attempt started");

    // While attempt 1 is in flight, attempt 2 hits HTTP 429, bumping generation & setting cooldown.
    let err = runner
        .execute::<String, _>(
            &candidates,
            HedgeAttemptOptions {
                mode: PoolRoutingMode::Sequential,
                attempt_timeout: Duration::from_secs(5),
                deadline_at_ms: 80_000,
                cancel: CancellationToken::new(),
                outer_lease: None,
            },
            |_id, _cancel, _lease, _timeout| {
                Box::pin(async {
                    Err(EngineError::classified(
                        "p1",
                        FailureCategory::RateLimit,
                        Some(429),
                        None,
                        "rate limited",
                    ))
                })
            },
        )
        .await;
    assert!(err.is_err());
    let before = runner.export_persisted_metrics()["p1"].clone();
    assert_eq!(before.failures, 1);
    assert_eq!(before.retry_at_ms, 50_000 + 300_000);

    // Late success still delivers its value, but MUST NOT clear the new 429 cooldown or failures.
    let _ = finish_tx.send(());
    let stale_res = h_stale
        .await
        .expect("stale task joined")
        .expect("late success still delivered");
    assert_eq!(stale_res.value, "stale-ok");

    let after = runner.export_persisted_metrics()["p1"].clone();
    assert_eq!(after.failures, 1);
    assert_eq!(after.retry_at_ms, 50_000 + 300_000);
}

#[tokio::test]
async fn hedge_releases_pool_permit_while_waiting_on_min_interval() {
    let clock = FakeClock::new(1_000);
    let runner = HedgeRunner::with_deps(
        HedgeConfig {
            pool_concurrency: 1,
        },
        FreeRoutingPolicy::new(),
        Arc::new(clock.clone()),
        Arc::new(DeterministicRng { value: 0.0 }),
    );

    let p1 = vec![HedgeCandidate {
        id: "p1",
        label: "P1",
        base_weight: 1.0,
        max_concurrency: 1,
        min_interval: Duration::from_millis(5_000),
    }];
    let p2 = vec![HedgeCandidate {
        id: "p2",
        label: "P2",
        base_weight: 1.0,
        max_concurrency: 1,
        min_interval: Duration::ZERO,
    }];

    // First call sets p1.next_attempt_at = 6_000ms.
    let ok1 = runner
        .execute(
            &p1,
            HedgeAttemptOptions {
                mode: PoolRoutingMode::Sequential,
                attempt_timeout: Duration::from_secs(5),
                deadline_at_ms: 20_000,
                cancel: CancellationToken::new(),
                outer_lease: None,
            },
            |_id, _c, _l, _t| Box::pin(async { Ok("first".to_string()) }),
        )
        .await
        .expect("first p1 ok");
    assert_eq!(ok1.value, "first");

    // Task A wants p1 (blocked only by min_interval); it must NOT occupy the single pool slot.
    let r_a = runner.clone();
    let p1_clone = p1.clone();
    let cancel_a = CancellationToken::new();
    let c_a = cancel_a.clone();
    let h_a = tokio::spawn(async move {
        r_a.execute(
            &p1_clone,
            HedgeAttemptOptions {
                mode: PoolRoutingMode::Sequential,
                attempt_timeout: Duration::from_secs(5),
                deadline_at_ms: 20_000,
                cancel: c_a,
                outer_lease: None,
            },
            |_id, _c, _l, _t| Box::pin(async { Ok("second".to_string()) }),
        )
        .await
    });
    tokio::time::sleep(Duration::from_millis(15)).await;
    assert_eq!(runner.active_permits(), 0);

    // Task B on p2 succeeds immediately despite pool_concurrency == 1.
    let ok2 = runner
        .execute(
            &p2,
            HedgeAttemptOptions {
                mode: PoolRoutingMode::Sequential,
                attempt_timeout: Duration::from_secs(5),
                deadline_at_ms: 20_000,
                cancel: CancellationToken::new(),
                outer_lease: None,
            },
            |_id, _c, _l, _t| Box::pin(async { Ok("p2-ok".to_string()) }),
        )
        .await
        .expect("p2 must not be starved by p1 min_interval wait");
    assert_eq!(ok2.value, "p2-ok");

    cancel_a.cancel();
    assert!(h_a.await.expect("task A joined").is_err());
}

#[tokio::test]
async fn hedge_wait_queue_wakes_in_ascending_deadline_order() {
    let clock = FakeClock::new(1_000);
    let runner = HedgeRunner::with_deps(
        HedgeConfig {
            pool_concurrency: 1,
        },
        FreeRoutingPolicy::new(),
        Arc::new(clock.clone()),
        Arc::new(DeterministicRng { value: 0.0 }),
    );
    let cands = vec![HedgeCandidate {
        id: "shared",
        label: "Shared",
        base_weight: 1.0,
        max_concurrency: 4,
        min_interval: Duration::ZERO,
    }];

    let (block_tx, block_rx) = tokio::sync::oneshot::channel::<()>();
    let (started_tx, started_rx) = tokio::sync::oneshot::channel::<()>();
    let block_rx = Arc::new(tokio::sync::Mutex::new(Some(block_rx)));
    let started_tx = Arc::new(parking_lot::Mutex::new(Some(started_tx)));

    let r0 = runner.clone();
    let c0 = cands.clone();
    let h0 = tokio::spawn(async move {
        r0.execute(
            &c0,
            HedgeAttemptOptions {
                mode: PoolRoutingMode::Sequential,
                attempt_timeout: Duration::from_secs(5),
                deadline_at_ms: 50_000,
                cancel: CancellationToken::new(),
                outer_lease: None,
            },
            move |_id, _c, _l, _t| {
                let block_rx = Arc::clone(&block_rx);
                let started_tx = Arc::clone(&started_tx);
                Box::pin(async move {
                    if let Some(tx) = started_tx.lock().take() {
                        let _ = tx.send(());
                    }
                    if let Some(rx) = block_rx.lock().await.take() {
                        let _ = rx.await;
                    }
                    Ok("blocker".to_string())
                })
            },
        )
        .await
    });
    started_rx.await.expect("blocker started");

    let order = Arc::new(parking_lot::Mutex::new(Vec::<&'static str>::new()));
    let mut handles = Vec::new();
    for (name, deadline) in [
        ("late", 40_000u64),
        ("earliest", 10_000u64),
        ("mid", 20_000u64),
    ] {
        let r = runner.clone();
        let c = cands.clone();
        let order = Arc::clone(&order);
        handles.push(tokio::spawn(async move {
            let _ = r
                .execute(
                    &c,
                    HedgeAttemptOptions {
                        mode: PoolRoutingMode::Sequential,
                        attempt_timeout: Duration::from_secs(5),
                        deadline_at_ms: deadline,
                        cancel: CancellationToken::new(),
                        outer_lease: None,
                    },
                    move |_id, _c, _l, _t| {
                        let order = Arc::clone(&order);
                        Box::pin(async move {
                            order.lock().push(name);
                            Ok(name.to_string())
                        })
                    },
                )
                .await;
        }));
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let _ = block_tx.send(());
    let _ = h0.await.expect("h0 joined");
    for h in handles {
        h.await.expect("waiter joined");
    }
    assert_eq!(*order.lock(), vec!["earliest", "mid", "late"]);
}

proptest! {
    #[test]
    fn hedge_credit_always_stays_bounded_0_to_10(ops in proptest::collection::vec(any::<bool>(), 0..200)) {
        let runner = HedgeRunner::new(HedgeConfig::default());
        for consume in ops {
            if consume {
                let _ = runner.try_consume_hedge_credit();
            } else {
                runner.refill_hedge_credit();
            }
            let credit = runner.hedge_credit_tenths();
            prop_assert!(credit <= 10);
        }
    }
}
