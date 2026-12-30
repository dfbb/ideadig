//! Background recovery probing for unhealthy configured local LLM/ASR endpoints.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use ideadig_core::config::resolve_local_asr_api_key;
use ideadig_core::{
    AppPaths, LlmClient, LocalModelHealthRegistry, SecretStore, is_loopback_url, load_settings,
};
use tokio::sync::Notify;
use tracing::{info, warn};

use super::AppState;

pub const LOCAL_MODEL_PROBE_INTERVAL: Duration = Duration::from_secs(300);
const LOCAL_MODEL_PROBE_BACKOFF_SECS: &[u64] = &[15, 30, 60, 120, 300];

impl AppState {
    /// Probes every configured local model slot currently marked unavailable once.
    pub async fn probe_unhealthy_local_models_once(&self) -> usize {
        probe_unhealthy_local_models_once_with(
            &self.paths,
            &self.secrets,
            &self.local_model_health,
        )
        .await
    }
}

fn has_unhealthy_configured_local_models(
    paths: &Arc<RwLock<AppPaths>>,
    health: &LocalModelHealthRegistry,
) -> bool {
    let current_paths = paths.read().unwrap_or_else(|p| p.into_inner()).clone();
    let Ok(settings) = load_settings(&current_paths) else {
        return false;
    };
    (settings.has_local_llm() && !health.llm.is_available())
        || (settings.has_local_asr() && !health.asr.is_available())
}

pub(super) fn spawn_local_model_probe_thread(
    paths: Arc<RwLock<AppPaths>>,
    secrets: Arc<RwLock<SecretStore>>,
    health: LocalModelHealthRegistry,
    stop: Arc<AtomicBool>,
    stop_notify: Arc<Notify>,
) {
    let spawn_res = std::thread::Builder::new()
        .name("ideadig-local-model-probe".to_owned())
        .spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                warn!("failed to build Tokio runtime for local model probe thread");
                return;
            };
            rt.block_on(async move {
                let unhealthy_notify = health.unhealthy_notify();
                let mut backoff_idx = 0usize;
                loop {
                    if stop.load(Ordering::SeqCst) {
                        break;
                    }
                    let notified = unhealthy_notify.notified();
                    tokio::pin!(notified);
                    notified.as_mut().enable();
                    if !has_unhealthy_configured_local_models(&paths, &health) {
                        backoff_idx = 0;
                        tokio::select! {
                            _ = &mut notified => {}
                            _ = stop_notify.notified() => break,
                        }
                        continue;
                    }
                    let wait = Duration::from_secs(
                        LOCAL_MODEL_PROBE_BACKOFF_SECS
                            [backoff_idx.min(LOCAL_MODEL_PROBE_BACKOFF_SECS.len() - 1)],
                    )
                    .min(LOCAL_MODEL_PROBE_INTERVAL);
                    tokio::select! {
                        _ = tokio::time::sleep(wait) => {}
                        _ = stop_notify.notified() => break,
                    }
                    if stop.load(Ordering::SeqCst) {
                        break;
                    }
                    let recovered =
                        probe_unhealthy_local_models_once_with(&paths, &secrets, &health).await;
                    if recovered > 0 {
                        backoff_idx = 0;
                    } else {
                        backoff_idx =
                            (backoff_idx + 1).min(LOCAL_MODEL_PROBE_BACKOFF_SECS.len() - 1);
                    }
                }
            });
        });
    if let Err(err) = spawn_res {
        warn!("failed to spawn local model probe thread: {err}");
    }
}

async fn probe_unhealthy_local_models_once_with(
    paths: &Arc<RwLock<AppPaths>>,
    secrets: &Arc<RwLock<SecretStore>>,
    health: &LocalModelHealthRegistry,
) -> usize {
    let current_paths = paths
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    let current_secrets = secrets
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    let Ok(settings) = load_settings(&current_paths) else {
        return 0;
    };

    let mut recovered = 0usize;

    if settings.has_local_llm() && !health.llm.is_available() {
        let key = current_secrets.get_local_llm_api_key().unwrap_or_default();
        if let Ok(client) = LlmClient::with_timeout(
            settings.local_llm_base_url.clone(),
            key,
            settings.local_llm_model.clone(),
            Duration::from_secs(15),
        ) {
            let client = client.without_total_failure_reporting();
            match client
                .chat_text("Reply with a single word OK.", "Ping")
                .await
            {
                Ok(_) => {
                    info!(model = %settings.local_llm_model, "local LLM recovered and rejoined service");
                    health.llm.mark_available();
                    recovered += 1;
                }
                Err(err) => {
                    warn!(model = %settings.local_llm_model, "local LLM probe still failing: {err}");
                }
            }
        }
    }

    if settings.has_local_asr() && !health.asr.is_available() {
        let key = resolve_local_asr_api_key(&settings, &current_secrets)
            .ok()
            .and_then(|(k, _)| k);
        let base = settings.local_asr_base_url.trim().trim_end_matches('/');
        let root = base.strip_suffix("/audio/transcriptions").unwrap_or(base);
        let probe_url = format!("{root}/models");
        let mut builder = reqwest::Client::builder().timeout(Duration::from_secs(10));
        if is_loopback_url(&probe_url) {
            builder = builder.no_proxy();
        }
        if let Ok(http) = builder.build() {
            let mut req = http.get(&probe_url);
            if let Some(api_key) = key.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                req = req.bearer_auth(api_key);
            }
            match req.send().await {
                Ok(resp) if resp.status().is_success() => {
                    info!(model = %settings.local_asr_model, "local ASR recovered and rejoined service");
                    health.asr.mark_available();
                    recovered += 1;
                }
                Ok(resp) => {
                    warn!(status = resp.status().as_u16(), "local ASR probe returned non-2xx");
                }
                Err(err) => {
                    warn!("local ASR probe still failing: {err}");
                }
            }
        }
    }

    recovered
}

