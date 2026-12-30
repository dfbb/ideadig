use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::Notify;
use tokio::task::JoinSet;

use super::*;
use crate::gpu::GpuSampler;

fn mock_gpu_sampler(pct: Arc<AtomicU8>) -> GpuSampler {
    Arc::new(move || Some(pct.load(Ordering::SeqCst)))
}

#[tokio::test]
async fn test_gpu_priority_limiter_hysteresis_and_5_tier_order() {
    let gpu_pct = Arc::new(AtomicU8::new(40));
    let limiter = LocalGpuPriorityLimiter::with_sampler(8, mock_gpu_sampler(gpu_pct.clone()));

    assert_eq!(limiter.effective_limit(), 8);
    assert!(!limiter.is_gpu_throttled());

    gpu_pct.store(62, Ordering::SeqCst);
    assert_eq!(limiter.effective_limit(), 1);
    assert!(limiter.is_gpu_throttled());

    // Inside 46..=50 hysteresis band: remains throttled.
    gpu_pct.store(48, Ordering::SeqCst);
    assert_eq!(limiter.effective_limit(), 1);
    assert!(limiter.is_gpu_throttled());

    // Hold the sole slot while throttled, enqueue 5 waiters in reverse priority order.
    let holder = limiter.acquire().await;
    let order = Arc::new(Mutex::new(Vec::new()));
    let mut set = JoinSet::new();
    for prio in [
        LlmPriority::WikiUpdater,
        LlmPriority::ActiveSearch,
        LlmPriority::Bookmarks,
        LlmPriority::Rss,
        LlmPriority::Foreground,
    ] {
        let lim = limiter.clone();
        let ord = Arc::clone(&order);
        set.spawn(with_llm_priority(prio, async move {
            let captured = current_llm_priority();
            let _permit = lim.acquire().await;
            ord.lock().unwrap_or_else(|p| p.into_inner()).push(captured);
        }));
    }

    while limiter.waiter_count() < 5 {
        tokio::task::yield_now().await;
    }
    drop(holder);

    while set.join_next().await.is_some() {}
    let acquired = order.lock().unwrap_or_else(|p| p.into_inner()).clone();
    assert_eq!(
        acquired,
        vec![
            LlmPriority::Foreground,
            LlmPriority::Rss,
            LlmPriority::Bookmarks,
            LlmPriority::ActiveSearch,
            LlmPriority::WikiUpdater,
        ]
    );

    // Dropping to <= 45% recovers adaptive limit 8.
    gpu_pct.store(45, Ordering::SeqCst);
    assert_eq!(limiter.effective_limit(), 8);
    assert!(!limiter.is_gpu_throttled());
}

#[tokio::test]
async fn test_gpu_priority_limiter_cancel_waiter_hands_off_cleanly() {
    let gpu_pct = Arc::new(AtomicU8::new(75));
    let limiter = LocalGpuPriorityLimiter::with_sampler(8, mock_gpu_sampler(gpu_pct));
    let holder = limiter.acquire().await;

    let lim_fg = limiter.clone();
    let fg_handle = tokio::spawn(with_llm_priority(LlmPriority::Foreground, async move {
        let _permit = lim_fg.acquire().await;
    }));
    let lim_rss = limiter.clone();
    let rss_handle = tokio::spawn(with_llm_priority(LlmPriority::Rss, async move {
        let _permit = lim_rss.acquire().await;
    }));

    while limiter.waiter_count() < 2 {
        tokio::task::yield_now().await;
    }
    fg_handle.abort();
    let _ = fg_handle.await;
    while limiter.waiter_count() != 1 {
        tokio::task::yield_now().await;
    }

    drop(holder);
    tokio::time::timeout(Duration::from_secs(2), rss_handle)
        .await
        .expect("Rss waiter must wake immediately after Foreground cancellation")
        .expect("Rss task must succeed");
    assert_eq!(limiter.in_flight(), 0);
}

#[tokio::test]
async fn test_remote_colab_in_local_slot_not_throttled_by_mac_gpu() {
    let gpu_pct = Arc::new(AtomicU8::new(95));
    let throttled_local =
        LocalGpuPriorityLimiter::with_sampler(8, mock_gpu_sampler(gpu_pct));
    assert_eq!(throttled_local.effective_limit(), 1);

    let remote_pool = LlmConcurrencyLimiter::new(8);
    let health = LocalHealthSlot::new(Arc::new(Notify::new()));
    let colab_client = LlmClient::new("https://openrouter.ai/api/v1", "k", "ext-model")
        .expect("colab client")
        .with_local_primary("https://my-colab.ngrok-free.app/v1", "lk", "local-m", health)
        .expect("with local colab")
        .with_local_gpu_limiter(throttled_local.clone())
        .with_concurrency_limiter(remote_pool.clone());

    assert!(!is_loopback_url("https://my-colab.ngrok-free.app/v1"));
    assert!(is_loopback_url("  http://127.0.0.1:11434/v1  "));
    assert!(!colab_client.uses_local_gpu_pool());
    assert_eq!(colab_client.current_concurrency(), 8);

    let mut permits = Vec::new();
    for _ in 0..8 {
        permits.push(
            tokio::time::timeout(
                Duration::from_millis(200),
                colab_client.acquire_concurrency_permit(),
            )
            .await
            .expect("remote Colab endpoint must acquire 8 concurrent permits even at 95% Mac GPU"),
        );
    }
    assert_eq!(remote_pool.in_flight(), 8);
    assert_eq!(throttled_local.in_flight(), 0);
    drop(permits);

    let loopback_client = LlmClient::new("http://127.0.0.1:11434/v1", "", "local-m")
        .expect("loopback client")
        .with_local_gpu_limiter(throttled_local);
    assert!(loopback_client.uses_local_gpu_pool());
    assert_eq!(loopback_client.current_concurrency(), 1);
}

#[tokio::test]
async fn test_total_llm_failure_flag_recorded_when_retries_exhausted() {
    let _ = take_total_llm_failure();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    let port = listener.local_addr().expect("local addr").port();
    drop(listener);

    let client = LlmClient::with_timeout(
        format!("http://127.0.0.1:{port}/v1"),
        "k",
        "m",
        Duration::from_secs(2),
    )
    .expect("llm client");
    let err = client
        .chat_text("sys", "hi")
        .await
        .expect_err("unreachable endpoint must fail");
    assert!(!err.to_string().is_empty());
    assert!(
        take_total_llm_failure().is_some(),
        "take_total_llm_failure must return Some after retries exhausted"
    );
    assert!(
        take_total_llm_failure().is_none(),
        "take_total_llm_failure must clear slot after first take"
    );

    let silent_client = client.without_total_failure_reporting();
    let _ = silent_client.chat_text("sys", "hi").await;
    assert!(
        take_total_llm_failure().is_none(),
        "probe/connectivity client must not pollute global total_llm_failure slot"
    );
}

#[tokio::test]
async fn test_run_with_permit_releases_old_pool_before_switching_pools() {
    let gpu_pct = Arc::new(AtomicU8::new(95));
    let local_pool = LocalGpuPriorityLimiter::with_sampler(1, mock_gpu_sampler(gpu_pct));
    let remote_pool = LlmConcurrencyLimiter::new(1);
    let health = LocalHealthSlot::new(Arc::new(Notify::new()));
    health.mark_unavailable("down");

    let client = LlmClient::new("https://openrouter.ai/api/v1", "k", "ext-m")
        .expect("client")
        .with_concurrency_limiter(remote_pool.clone())
        .with_local_gpu_limiter(local_pool.clone())
        .with_local_primary("http://127.0.0.1:11434/v1", "", "loc-m", health.clone())
        .expect("local primary");
    // Note: with_local_gpu_limiter resets explicit_remote_limiter = false while keeping remote_pool.

    // Task B pre-acquires Remote while local is unavailable, then health flips to available.
    let remote_permit = client.acquire_concurrency_permit().await;
    assert_eq!(remote_pool.in_flight(), 1);
    assert_eq!(local_pool.in_flight(), 0);
    health.mark_available();

    let (swapped_permit, ()) = LlmClient::run_with_permit(remote_permit, async {
        let mut owned = None;
        client.ensure_pool_permit(true, &mut owned).await;
        assert_eq!(
            remote_pool.in_flight(),
            0,
            "remote permit must be released BEFORE holding local GPU permit"
        );
        assert_eq!(local_pool.in_flight(), 1);
    })
    .await;
    assert_eq!(local_pool.in_flight(), 1);
    drop(swapped_permit);
    assert_eq!(local_pool.in_flight(), 0);
}

#[tokio::test]
async fn test_remote_concurrency_limiter_dispatches_foreground_ahead_of_background() {
    let limiter = LlmConcurrencyLimiter::new(1);
    let holder = limiter.acquire().await;
    let order = Arc::new(Mutex::new(Vec::<&'static str>::new()));

    let l_bg = limiter.clone();
    let o_bg = Arc::clone(&order);
    let bg_task = tokio::spawn(with_llm_priority(LlmPriority::WikiUpdater, async move {
        let _p = l_bg.acquire().await;
        o_bg.lock().unwrap().push("bg");
    }));

    tokio::time::sleep(Duration::from_millis(20)).await;

    let l_fg = limiter.clone();
    let o_fg = Arc::clone(&order);
    let fg_task = tokio::spawn(with_llm_priority(LlmPriority::Foreground, async move {
        let _p = l_fg.acquire().await;
        o_fg.lock().unwrap().push("fg");
    }));

    tokio::time::sleep(Duration::from_millis(20)).await;
    drop(holder);

    fg_task.await.expect("fg join");
    bg_task.await.expect("bg join");
    assert_eq!(*order.lock().unwrap(), vec!["fg", "bg"]);
}
