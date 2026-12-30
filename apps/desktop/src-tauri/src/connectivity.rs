//! Cloud, local, and free-service connectivity probing with strict origin isolation.

use std::sync::Arc;
use std::time::{Duration, Instant};

use free_llm::providers::{ProviderTier, builtin_providers};
use free_llm::{ChatMessage as FreeChatMessage, ChatRequest as FreeChatRequest, LlmTaskProfile};
use free_translate::{
    FreeTranslator, LangCode, Priority, Tier1Config, Tier1Mode, Tier2Config, Tier3Config, TierKind,
    TranslateRequest, WaterfallConfig,
};
use ideadig_core::{LlmClient, LocalEmbedder, load_settings, same_url_origin};

use crate::commands::{
    ApiConnectivityResult, FreeServicesTestResult, TestApiConnectivityRequest,
    TestFreeServicesRequest,
};
use crate::state::AppState;

pub(crate) fn split_deeplx_urls(raw: &[String]) -> Vec<String> {
    raw.iter()
        .flat_map(|s| s.split([',', '\n']))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

pub(crate) fn all_urls_share_origin_with(candidates: &[String], saved: &[String]) -> bool {
    !candidates.is_empty()
        && candidates
            .iter()
            .all(|cand| saved.iter().any(|prev| same_url_origin(cand, prev)))
}

/// Runs primary LLM, translation LLM, OpenRouter ASR (when key is configured), and local embedder
/// connectivity probes concurrently using optional unsaved draft overrides
/// (falling back to persisted settings and secrets when a field or API key is omitted).
pub async fn run_api_connectivity_test(
    state: &AppState,
    req: Option<TestApiConnectivityRequest>,
) -> Result<ApiConnectivityResult, String> {
    let req_ref = req.as_ref();
    let is_local_tier = req_ref
        .and_then(|r| r.target_tier.as_deref())
        .is_some_and(|t| t.trim().eq_ignore_ascii_case("local"));

    if is_local_tier {
        return run_local_api_connectivity_test(state, req_ref).await;
    }

    let llm = state
        .build_llm_client_with_overrides(
            req_ref.and_then(|r| r.llm_base_url.as_deref()),
            req_ref.and_then(|r| r.llm_model.as_deref()),
            req_ref.and_then(|r| r.llm_api_key_input.as_deref()),
        )
        .map_err(|e| e.to_string())?
        .without_free_fallback();
    let asr_cfg = state
        .resolve_asr_config_with_overrides(req_ref)
        .map_err(|e| e.to_string())?;
    let paths = state.paths();

    let llm_fut = async {
        let start = Instant::now();
        match llm.chat_text("Reply with a single word OK.", "Ping").await {
            Ok(_) => (
                true,
                Some(start.elapsed().as_millis() as u32),
                format!("{} 响应正常", llm.model()),
            ),
            Err(err) => (false, None, format!("LLM 连接失败：{err}")),
        }
    };

    let asr_fut = async {
        let Some(api_key) = asr_cfg
            .api_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return (
                false,
                None,
                "未配置 OpenRouter ASR API Key（仅无字幕 YouTube 音频转写需要）".to_owned(),
            );
        };
        let base = asr_cfg.base_url.trim().trim_end_matches('/');
        let root = base.strip_suffix("/audio/transcriptions").unwrap_or(base);
        let probe_url = format!("{root}/models");
        let start = Instant::now();
        let client = match reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
        {
            Ok(c) => c,
            Err(err) => return (false, None, format!("OpenRouter ASR 客户端初始化失败：{err}")),
        };
        match client.get(&probe_url).bearer_auth(api_key).send().await {
            Ok(resp) if resp.status().is_success() => (
                true,
                Some(start.elapsed().as_millis() as u32),
                format!("{} 认证就绪", asr_cfg.model),
            ),
            Ok(resp) => (
                false,
                None,
                format!("OpenRouter ASR 验证失败：HTTP {}", resp.status().as_u16()),
            ),
            Err(err) => (false, None, format!("OpenRouter ASR 连接失败：{err}")),
        }
    };

    let res_dir = state.resource_dir.clone();
    let data_dir = paths.root.clone();
    let embedder_fut = async move {
        let start = Instant::now();
        let probe_res = tokio::task::spawn_blocking(move || {
            let embedder =
                LocalEmbedder::load_bundled(res_dir.as_deref(), Some(data_dir.as_path()))?;
            let (dim, sim) = embedder.probe();
            Ok::<(String, usize, f64), ideadig_core::CoreError>((
                embedder.model_id().to_owned(),
                dim,
                sim,
            ))
        })
        .await;
        match probe_res {
            Ok(Ok((model_id, dim, sim))) => (
                true,
                Some(start.elapsed().as_millis() as u32),
                format!("本地 CPU 向量模型就绪：{model_id}（{dim}维，跨语言语义校验 {sim:.2}）"),
            ),
            Ok(Err(err)) => (false, None, format!("本地 CPU 向量模型加载失败：{err}")),
            Err(err) => (false, None, format!("本地 CPU 向量模型检测异常：{err}")),
        }
    };

    let (
        (llm_ok, llm_latency_ms, llm_message),
        (asr_ok, asr_latency_ms, asr_message),
        (embedder_ok, embedder_latency_ms, embedder_message),
    ) = tokio::join!(llm_fut, asr_fut, embedder_fut);

    Ok(ApiConnectivityResult {
        llm_ok,
        llm_latency_ms,
        llm_message,
        asr_ok,
        asr_latency_ms,
        asr_message,
        embedder_ok,
        embedder_latency_ms,
        embedder_message,
    })
}

// 37. test_api_connectivity
async fn run_local_api_connectivity_test(
    state: &AppState,
    req_ref: Option<&TestApiConnectivityRequest>,
) -> Result<ApiConnectivityResult, String> {
    let paths = state.paths();
    let secrets = state.secrets();
    let saved = load_settings(&paths).map_err(|e| e.to_string())?;

    let llm_base_override = req_ref
        .and_then(|r| r.llm_base_url.as_deref())
        .map(str::trim);
    let llm_base = llm_base_override
        .unwrap_or(&saved.local_llm_base_url)
        .trim_end_matches('/')
        .to_owned();
    let llm_model = req_ref
        .and_then(|r| r.llm_model.as_deref())
        .map(str::trim)
        .unwrap_or(&saved.local_llm_model)
        .to_owned();
    let allow_saved_llm_key =
        llm_base_override.is_none() || same_url_origin(&llm_base, &saved.local_llm_base_url);
    let llm_key = req_ref
        .and_then(|r| r.llm_api_key_input.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            allow_saved_llm_key
                .then(|| secrets.get_local_llm_api_key())
                .flatten()
        })
        .unwrap_or_default();

    let asr_base_override = req_ref
        .and_then(|r| r.asr_base_url.as_deref())
        .map(str::trim);
    let asr_base = asr_base_override
        .unwrap_or(&saved.local_asr_base_url)
        .trim_end_matches('/')
        .to_owned();
    let asr_model = req_ref
        .and_then(|r| r.asr_model.as_deref())
        .map(str::trim)
        .unwrap_or(&saved.local_asr_model)
        .to_owned();
    let allow_saved_asr_key =
        asr_base_override.is_none() || same_url_origin(&asr_base, &saved.local_asr_base_url);
    let asr_key = req_ref
        .and_then(|r| r.asr_api_key_input.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            allow_saved_asr_key
                .then(|| secrets.get_local_asr_api_key())
                .flatten()
        })
        .or_else(|| {
            if !llm_base.is_empty() && same_url_origin(&asr_base, &llm_base) && !llm_key.is_empty()
            {
                Some(llm_key.clone())
            } else {
                None
            }
        });

    let llm_matches_saved = llm_base == saved.local_llm_base_url.trim_end_matches('/')
        && llm_model == saved.local_llm_model
        && req_ref
            .and_then(|r| r.llm_api_key_input.as_deref())
            .map(str::trim)
            .unwrap_or("")
            .is_empty();
    let asr_matches_saved = asr_base == saved.local_asr_base_url.trim_end_matches('/')
        && asr_model == saved.local_asr_model
        && req_ref
            .and_then(|r| r.asr_api_key_input.as_deref())
            .map(str::trim)
            .unwrap_or("")
            .is_empty();

    let llm_fut = async {
        if llm_base.is_empty() || llm_model.is_empty() {
            return (
                false,
                None,
                "未配置本地 LLM（运行时自动使用外部模型）".to_owned(),
            );
        }
        let client = match LlmClient::with_timeout(
            llm_base.clone(),
            llm_key.clone(),
            llm_model.clone(),
            Duration::from_secs(15),
        ) {
            Ok(c) => c.without_free_fallback().without_total_failure_reporting(),
            Err(err) => return (false, None, format!("本地 LLM 初始化失败：{err}")),
        };
        let start = Instant::now();
        match client.chat_text("Reply with a single word OK.", "Ping").await {
            Ok(_) => {
                if llm_matches_saved {
                    state.local_model_health.llm.mark_available();
                }
                (
                    true,
                    Some(start.elapsed().as_millis() as u32),
                    format!("{} 响应正常", client.model()),
                )
            }
            Err(err) => (false, None, format!("本地 LLM 连接失败：{err}")),
        }
    };

    let asr_fut = async {
        if asr_base.is_empty() || asr_model.is_empty() {
            return (
                false,
                None,
                "未配置本地 ASR（运行时自动使用外部模型）".to_owned(),
            );
        }
        let root = asr_base
            .strip_suffix("/audio/transcriptions")
            .unwrap_or(&asr_base);
        let probe_url = format!("{root}/models");
        let start = Instant::now();
        let mut builder = reqwest::Client::builder().timeout(Duration::from_secs(10));
        if url::Url::parse(&probe_url)
            .ok()
            .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
            .is_some_and(|h| matches!(h.as_str(), "127.0.0.1" | "localhost" | "::1" | "[::1]"))
        {
            builder = builder.no_proxy();
        }
        let client = match builder.build() {
            Ok(c) => c,
            Err(err) => return (false, None, format!("本地 ASR 客户端初始化失败：{err}")),
        };
        let mut req_builder = client.get(&probe_url);
        if let Some(api_key) = asr_key.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            req_builder = req_builder.bearer_auth(api_key);
        }
        match req_builder.send().await {
            Ok(resp) if resp.status().is_success() => {
                if asr_matches_saved {
                    state.local_model_health.asr.mark_available();
                }
                (
                    true,
                    Some(start.elapsed().as_millis() as u32),
                    format!("{asr_model} 响应正常"),
                )
            }
            Ok(resp) => (
                false,
                None,
                format!("本地 ASR 验证失败：HTTP {}", resp.status().as_u16()),
            ),
            Err(err) => (false, None, format!("本地 ASR 连接失败：{err}")),
        }
    };

    let res_dir = state.resource_dir.clone();
    let data_dir = paths.root.clone();
    let embedder_fut = async move {
        let start = Instant::now();
        let probe_res = tokio::task::spawn_blocking(move || {
            let embedder =
                LocalEmbedder::load_bundled(res_dir.as_deref(), Some(data_dir.as_path()))?;
            let (dim, sim) = embedder.probe();
            Ok::<(String, usize, f64), ideadig_core::CoreError>((
                embedder.model_id().to_owned(),
                dim,
                sim,
            ))
        })
        .await;
        match probe_res {
            Ok(Ok((model_id, dim, sim))) => (
                true,
                Some(start.elapsed().as_millis() as u32),
                format!("本地 CPU 向量模型就绪：{model_id}（{dim}维，跨语言语义校验 {sim:.2}）"),
            ),
            Ok(Err(err)) => (false, None, format!("本地 CPU 向量模型加载失败：{err}")),
            Err(err) => (false, None, format!("本地 CPU 向量模型检测异常：{err}")),
        }
    };

    let (
        (llm_ok, llm_latency_ms, llm_message),
        (asr_ok, asr_latency_ms, asr_message),
        (embedder_ok, embedder_latency_ms, embedder_message),
    ) = tokio::join!(llm_fut, asr_fut, embedder_fut);

    Ok(ApiConnectivityResult {
        llm_ok,
        llm_latency_ms,
        llm_message,
        asr_ok,
        asr_latency_ms,
        asr_message,
        embedder_ok,
        embedder_latency_ms,
        embedder_message,
    })
}

/// Runs concurrent short synthetic probes against free translation (applying optional unsaved
/// DeepLX draft overrides with strict `same_url_origin` secret isolation) and free LLM.
pub async fn run_free_services_test(
    state: &AppState,
    req: Option<TestFreeServicesRequest>,
) -> Result<FreeServicesTestResult, String> {
    let saved = load_settings(&state.paths()).map_err(|e| e.to_string())?;
    let secrets = state.secrets();
    let saved_urls = split_deeplx_urls(&saved.deeplx_urls);
    let draft_urls = req
        .as_ref()
        .and_then(|r| r.deeplx_urls.as_deref())
        .map(split_deeplx_urls);
    let draft_token = req
        .as_ref()
        .and_then(|r| r.deeplx_token_input.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let has_draft_override =
        draft_urls.as_ref().is_some_and(|urls| urls != &saved_urls) || draft_token.is_some();

    let probe_translator = if has_draft_override {
        let allow_saved_token = match &draft_urls {
            None => !saved_urls.is_empty(),
            Some(urls) => all_urls_share_origin_with(urls, &saved_urls),
        };
        let resolved_urls = draft_urls.unwrap_or(saved_urls);
        let resolved_token = draft_token.or_else(|| {
            allow_saved_token
                .then(|| secrets.get_deeplx_token())
                .flatten()
        });
        let cfg = WaterfallConfig {
            tier1: Tier1Config {
                mode: Tier1Mode::SelfHostedOnly,
                skip_warm: true,
                dl_session: None,
                self_hosted_deeplx_urls: resolved_urls,
                self_hosted_token: resolved_token,
                ..Tier1Config::default()
            },
            tier2: Tier2Config::default(),
            tier3: Tier3Config {
                enabled: saved.free_llm_fallback_enabled,
            },
            persist_path: None,
            ..WaterfallConfig::default()
        };
        Arc::new(
            FreeTranslator::builder()
                .config(cfg)
                .free_llm(state.free_llm())
                .build()
                .map_err(|e| e.to_string())?,
        )
    } else {
        state.free_translator()
    };

    let free_llm = state.free_llm();
    let tr_fut = async move {
        let start = Instant::now();
        match probe_translator
            .translate(TranslateRequest {
                text: "Hello".to_owned(),
                source_lang: LangCode::En,
                target_lang: LangCode::ZhHans,
                priority: Priority::Interactive,
                timeout: Some(Duration::from_secs(15)),
                accept_unchanged: false,
                protected_tokens: Vec::new(),
                cancel: None,
            })
            .await
        {
            Ok(resp) => {
                let tier = match resp.tier_used {
                    TierKind::Tier1DeepL => "tier1",
                    TierKind::Tier2FreePool => "tier2",
                    TierKind::Tier3KeylessLlm => "tier3",
                };
                let provider = resp.provider_id.into_owned();
                (
                    true,
                    Some(start.elapsed().as_millis() as u32),
                    Some(tier.to_owned()),
                    Some(provider.clone()),
                    format!("{tier} / {provider} 响应正常"),
                )
            }
            Err(err) => (false, None, None, None, format!("免费翻译不可用：{err}")),
        }
    };

    let llm_fut = async move {
        let start = Instant::now();
        match free_llm
            .chat(FreeChatRequest {
                messages: vec![FreeChatMessage::user("Reply OK")],
                profile: LlmTaskProfile::ShortScalar { codepoints: 8 },
                max_tokens: Some(16),
                temperature: Some(0.0),
                tools: None,
                timeout: Some(Duration::from_secs(15)),
                cancel: None,
            })
            .await
        {
            Ok(resp) => {
                let tier = builtin_providers()
                    .iter()
                    .find(|s| s.id == resp.provider_id.as_ref())
                    .map(|s| match s.tier {
                        ProviderTier::Mainstream => "mainstream",
                        ProviderTier::Fallback => "fallback",
                    })
                    .unwrap_or("discovered");
                let provider = resp.provider_id.into_owned();
                (
                    true,
                    Some(start.elapsed().as_millis() as u32),
                    Some(tier.to_owned()),
                    Some(provider.clone()),
                    format!("{provider} ({}) 响应正常", resp.model_id),
                )
            }
            Err(err) => (false, None, None, None, format!("免费 LLM 不可用：{err}")),
        }
    };

    let (
        (
            translate_ok,
            translate_latency_ms,
            translate_tier,
            translate_provider,
            translate_message,
        ),
        (llm_ok, llm_latency_ms, llm_tier, llm_provider, llm_message),
    ) = tokio::join!(tr_fut, llm_fut);

    if translate_ok && !has_draft_override {
        let coord = Arc::clone(state.task_coordinator());
        tokio::spawn(async move {
            let _ = coord
                .submit_translation(
                    crate::task_coordinator::TranslationTrigger::FreeServiceRecovered,
                )
                .await;
        });
    }

    Ok(FreeServicesTestResult {
        translate_ok,
        translate_latency_ms,
        translate_tier,
        translate_provider,
        translate_message,
        llm_ok,
        llm_latency_ms,
        llm_tier,
        llm_provider,
        llm_message,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_deeplx_urls_splits_commas_newlines_and_trims() {
        let raw = vec![
            " https://a.example/translate , https://b.example/translate\n ".to_owned(),
            "".to_owned(),
            "http://127.0.0.1:1188/translate".to_owned(),
        ];
        assert_eq!(
            split_deeplx_urls(&raw),
            vec![
                "https://a.example/translate",
                "https://b.example/translate",
                "http://127.0.0.1:1188/translate",
            ]
        );
    }

    #[test]
    fn all_urls_share_origin_rejects_empty_and_cross_origin_candidates() {
        let saved = vec!["https://deeplx.example/v1/translate".to_owned()];
        assert!(all_urls_share_origin_with(
            &["https://deeplx.example/v2/translate".to_owned()],
            &saved,
        ));
        assert!(!all_urls_share_origin_with(&[], &saved));
        assert!(!all_urls_share_origin_with(
            &[
                "https://deeplx.example/v2/translate".to_owned(),
                "https://evil.example/v1/translate".to_owned(),
            ],
            &saved,
        ));
    }
}
