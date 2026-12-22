//! JEV (`/decisions` & TypeSafe `/v1/systemone`) relevance & info-gain client with automatic
//! `P05` LLM fallback on 403/429/5xx/network/unconfigured errors.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tracing::warn;

use crate::error::{CoreError, Result};
use crate::llm::{ConcurrencyBackoff, LlmClient, LlmConcurrencyPermit, LocalHealthSlot};
use crate::llm_log;
use crate::local_ranker::BUNDLED_MODEL_NAME;
use crate::prompts::{
    P04_JEV_INFO_GAIN_CRITERIA, P04_JEV_INFO_GAIN_INSTRUCTIONS, P04_JEV_IS_RELEVANT_INSTRUCTIONS,
    P04_JEV_MATCHED_NODE_INSTRUCTIONS, P04_JEV_NONE_CRITERION, P04_JEV_NOVEL_TOPIC_INSTRUCTIONS,
    p05_jev_llm_fallback_batch,
};

const MAX_JEV_NODE_CRITERIA: usize = 254;
const JEV_CONTENT_MAX_CHARS: usize = 1500;
const FALLBACK_SNIPPET_MAX_CHARS: usize = 1200;
const FALLBACK_BATCH_SIZE: usize = 8;
const DEFAULT_JEV_TIMEOUT_SECS: u64 = 30;
const LOCAL_JEV_CONNECT_TIMEOUT_SECS: u64 = 5;

fn default_local_cpu_model_name() -> String {
    BUNDLED_MODEL_NAME.to_owned()
}

/// Relevance filtering & ranking routing mode configured in `Settings`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum JevMode {
    LocalCpu {
        #[serde(default = "default_local_cpu_model_name")]
        model_name: String,
    },
    OpenRouterDecisions {
        base_url: String,
        model: String,
    },
    TypeSafeDirect {
        base_url: String,
    },
}

impl Default for JevMode {
    fn default() -> Self {
        Self::LocalCpu {
            model_name: default_local_cpu_model_name(),
        }
    }
}

/// Compact interest node descriptor passed into JEV `matched_node` criteria and `P05` fallback.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct JevNodeSpec {
    pub id: String,
    pub name: String,
    pub description: String,
}

/// Candidate item + user context evaluated by `JevClient`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JevInput {
    pub item_id: String,
    pub platform: String,
    pub author: Option<String>,
    pub title: String,
    pub content: String,
    pub user_criteria: Vec<String>,
    pub nodes: Vec<JevNodeSpec>,
}

/// Normalized JEV evaluation matching Spec §5.3.4 and `P04`/`P05`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct JevEvaluation {
    pub is_relevant: f64,
    pub matched_node: String,
    pub info_gain: f64,
    pub novel_topic_signal: f64,
    pub degraded: bool,
}

/// Spec §5.3.4 pass gate:
/// bookmarks are never filtered out; regular items pass if `is_relevant >= 0.45` or
/// `(novel_topic_signal >= 0.75 && info_gain >= 0.60)`.
pub fn passes_jev_gate(eval: &JevEvaluation, is_bookmark: bool) -> bool {
    is_bookmark
        || eval.is_relevant >= 0.45
        || (eval.novel_topic_signal >= 0.75 && eval.info_gain >= 0.60)
}

/// Normalizes 5-level zero-based JEV `score` (`0.0..=4.0`) to `[0.0, 1.0]`.
pub fn normalize_five_level_score(raw_score: f64) -> f64 {
    (raw_score / 4.0).clamp(0.0, 1.0)
}

#[derive(Debug)]
struct LocalJevPrimary {
    http: reqwest::Client,
    mode: JevMode,
    api_key: Option<String>,
    health: LocalHealthSlot,
}

/// JEV client supporting OpenRouter `/decisions` (`cloudflare/clef-flash`), TypeSafe direct
/// `/v1/systemone`, optional local primary endpoint with health-gated fallback, and automatic
/// fallback to `P05` LLM batch scoring.
#[derive(Debug, Clone)]
pub struct JevClient {
    http: reqwest::Client,
    mode: Option<JevMode>,
    api_key: Option<String>,
    local_primary: Option<Arc<LocalJevPrimary>>,
}

impl JevClient {
    pub fn new(mode: JevMode, api_key: Option<String>) -> Result<Self> {
        let base_url = match &mode {
            JevMode::LocalCpu { .. } => None,
            JevMode::OpenRouterDecisions { base_url, .. }
            | JevMode::TypeSafeDirect { base_url } => Some(base_url.as_str()),
        };
        let mut builder = reqwest::Client::builder()
            .timeout(Duration::from_secs(DEFAULT_JEV_TIMEOUT_SECS));
        if let Some(url) = base_url
            && crate::llm::is_loopback_url(url)
        {
            builder = builder.no_proxy();
        }
        let http = builder.build()?;
        Ok(Self {
            http,
            mode: Some(mode),
            api_key: api_key
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty()),
            local_primary: None,
        })
    }

    /// Creates a client configured for the bundled local CPU semantic + BM25F ranker.
    pub fn local_cpu() -> Result<Self> {
        Self::new(JevMode::default(), None)
    }

    /// Attaches a local primary JEV endpoint gated by `health`.
    pub fn with_local_primary(
        mut self,
        local_mode: JevMode,
        local_api_key: Option<String>,
        health: LocalHealthSlot,
    ) -> Result<Self> {
        let base_url = match &local_mode {
            JevMode::LocalCpu { .. } => None,
            JevMode::OpenRouterDecisions { base_url, .. }
            | JevMode::TypeSafeDirect { base_url } => Some(base_url.as_str()),
        };
        let mut builder = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(LOCAL_JEV_CONNECT_TIMEOUT_SECS))
            .timeout(Duration::from_secs(DEFAULT_JEV_TIMEOUT_SECS));
        if let Some(url) = base_url
            && crate::llm::is_loopback_url(url)
        {
            builder = builder.no_proxy();
        }
        let http = builder.build()?;
        self.local_primary = Some(Arc::new(LocalJevPrimary {
            http,
            mode: local_mode,
            api_key: local_api_key
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty()),
            health,
        }));
        Ok(self)
    }

    /// Returns the currently active routing mode (local primary when healthy, otherwise external).
    pub fn mode(&self) -> Option<&JevMode> {
        if let Some(local) = self.local_primary.as_deref()
            && local.health.is_available()
        {
            return Some(&local.mode);
        }
        self.mode.as_ref()
    }

    /// Always returns the external fallback routing mode, if configured.
    pub fn external_mode(&self) -> Option<&JevMode> {
        self.mode.as_ref()
    }

    /// Marks the attached local primary JEV endpoint unavailable, if present.
    pub fn mark_local_unavailable(&self, err: impl Into<String>) {
        if let Some(local) = self.local_primary.as_deref() {
            local.health.mark_unavailable(err);
        }
    }

    /// Creates an unconfigured JEV client that immediately degrades to `P05` LLM fallback.
    pub fn disabled() -> Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(DEFAULT_JEV_TIMEOUT_SECS))
            .build()?;
        Ok(Self {
            http,
            mode: None,
            api_key: None,
            local_primary: None,
        })
    }

    /// Evaluates a single item via JEV, falling back to `P05` LLM on 403/429/5xx/network/unconfigured.
    pub async fn evaluate(
        &self,
        item: &JevInput,
        fallback_llm: Option<&LlmClient>,
    ) -> Result<JevEvaluation> {
        match self.evaluate_jev_only(item).await {
            Ok(eval) => Ok(eval),
            Err(err) => {
                if let Some(llm) = fallback_llm {
                    warn!("JEV evaluation degraded to P05 LLM fallback: {err}");
                    let mut batch = evaluate_batch_with_llm(std::slice::from_ref(item), llm).await?;
                    batch.remove(&item.item_id).ok_or_else(|| {
                        CoreError::Jev(format!(
                            "P05 LLM fallback did not return evaluation for item {}",
                            item.item_id
                        ))
                    })
                } else {
                    Err(err)
                }
            }
        }
    }

    /// Evaluates a slice of items; if JEV hits a circuit-breaking error (403/429/5xx/network/
    /// unconfigured), immediately routes the failed item and all remaining items through
    /// batched `P05` LLM fallback with `degraded = true`.
    pub async fn evaluate_batch(
        &self,
        items: &[JevInput],
        fallback_llm: Option<&LlmClient>,
    ) -> Result<Vec<(String, JevEvaluation)>> {
        self.evaluate_batch_with_progress(items, fallback_llm, |_, _, _, _| {})
            .await
    }

    /// Evaluates a slice of items while invoking `on_progress(done, total, degraded, detail)`.
    pub async fn evaluate_batch_with_progress<F>(
        &self,
        items: &[JevInput],
        fallback_llm: Option<&LlmClient>,
        mut on_progress: F,
    ) -> Result<Vec<(String, JevEvaluation)>>
    where
        F: FnMut(usize, usize, bool, String),
    {
        if items.is_empty() {
            return Ok(Vec::new());
        }

        const JEV_CONCURRENCY: usize = 4;
        let total = items.len();
        let mut results = Vec::with_capacity(total);
        let mut fallback_start_idx: Option<usize> = None;

        // Probe first item sequentially so an unconfigured/failing endpoint trips immediately.
        match self.evaluate_jev_only(&items[0]).await {
            Ok(eval) => {
                results.push((items[0].item_id.clone(), eval));
                on_progress(1, total, false, format!("JEV 筛选 1/{total}"));
            }
            Err(err) => {
                if fallback_llm.is_some() {
                    let msg = format!(
                        "JEV 触发降级（{}）：{err}，剩余 {total} 条切换至 P05 LLM 批量筛选",
                        items[0].item_id
                    );
                    warn!(
                        "JEV batch circuit-breaker triggered at item {}: {err}; switching remainder to P05 LLM",
                        items[0].item_id
                    );
                    on_progress(0, total, true, msg);
                    fallback_start_idx = Some(0);
                } else {
                    return Err(err);
                }
            }
        }

        if fallback_start_idx.is_none() && total > 1 {
            let mut offset = 1usize;
            while offset < total {
                let end = (offset + JEV_CONCURRENCY).min(total);
                let mut set = tokio::task::JoinSet::new();
                for (local_idx, item) in items[offset..end].iter().enumerate() {
                    let client = self.clone();
                    let cloned = item.clone();
                    let prio = crate::llm::current_llm_priority();
                    set.spawn(crate::llm::with_llm_priority(prio, async move {
                        let res = client.evaluate_jev_only(&cloned).await;
                        (local_idx, cloned.item_id, res)
                    }));
                }

                let mut chunk_res: Vec<Option<(String, Result<JevEvaluation>)>> =
                    (0..(end - offset)).map(|_| None).collect();
                while let Some(joined) = set.join_next().await {
                    if let Ok((local_idx, item_id, res)) = joined {
                        chunk_res[local_idx] = Some((item_id, res));
                    }
                }

                for (local_idx, entry) in chunk_res.into_iter().enumerate() {
                    let abs_idx = offset + local_idx;
                    match entry {
                        Some((item_id, Ok(eval))) => results.push((item_id, eval)),
                        Some((item_id, Err(err))) => {
                            if fallback_llm.is_some() {
                                let rem = total - abs_idx;
                                let msg = format!(
                                    "JEV 触发降级（{item_id}）：{err}，剩余 {rem} 条切换至 P05 LLM 批量筛选"
                                );
                                warn!(
                                    "JEV batch circuit-breaker triggered at item {item_id}: {err}; switching remainder to P05 LLM"
                                );
                                on_progress(results.len(), total, true, msg);
                                fallback_start_idx = Some(abs_idx);
                                break;
                            }
                            return Err(err);
                        }
                        None => {
                            let err = CoreError::Jev("JEV worker task panicked".to_owned());
                            if fallback_llm.is_some() {
                                on_progress(
                                    results.len(),
                                    total,
                                    true,
                                    format!("JEV 任务异常：{err}，剩余项切换至 P05 LLM"),
                                );
                                fallback_start_idx = Some(abs_idx);
                                break;
                            }
                            return Err(err);
                        }
                    }
                }

                if fallback_start_idx.is_some() {
                    break;
                }
                offset = end;
                on_progress(results.len(), total, false, format!("JEV 筛选 {}/{total}", results.len()));
            }
        }

        if let (Some(start), Some(llm)) = (fallback_start_idx, fallback_llm) {
            let fallback_chunks: Vec<&[JevInput]> =
                items[start..].chunks(FALLBACK_BATCH_SIZE).collect();
            let mut chunk_maps: Vec<Option<HashMap<String, JevEvaluation>>> =
                vec![None; fallback_chunks.len()];
            let mut pending: VecDeque<usize> = (0..fallback_chunks.len()).collect();
            let base_done = results.len();
            type FallbackEvalTask = (
                usize,
                LlmConcurrencyPermit,
                Result<HashMap<String, JevEvaluation>>,
            );
            let mut fallback_items_done = 0usize;
            let mut set: tokio::task::JoinSet<FallbackEvalTask> = tokio::task::JoinSet::new();
            let mut last_logged_lowered: Option<(usize, usize)> = None;

            while !pending.is_empty() || !set.is_empty() {
                tokio::select! {
                    biased;

                    Some(joined) = set.join_next(), if !set.is_empty() => {
                        match joined {
                            Ok((cidx, permit, Ok(map))) => {
                                drop(permit);
                                fallback_items_done += fallback_chunks[cidx].len();
                                chunk_maps[cidx] = Some(map);
                                let global_limit = llm.current_concurrency();
                                let global_in_flight = llm.in_flight_concurrency();
                                on_progress(
                                    base_done + fallback_items_done,
                                    total,
                                    true,
                                    format!(
                                        "P05 LLM 降级筛选（全局并发 {global_in_flight}/{global_limit}） {}/{total}",
                                        base_done + fallback_items_done
                                    ),
                                );
                            }
                            Ok((cidx, permit, Err(err))) => {
                                let backoff = llm.backoff_concurrency_from(permit.acquired_limit());
                                drop(permit);
                                match backoff {
                                    ConcurrencyBackoff::SteppedDown { prev, next } => {
                                        last_logged_lowered = Some((prev, next));
                                        warn!(
                                            chunk_idx = cidx + 1,
                                            prev_concurrency = prev,
                                            next_concurrency = next,
                                            error = %err,
                                            "P05 LLM fallback batch failed; stepping down global concurrency and retrying"
                                        );
                                        on_progress(
                                            base_done + fallback_items_done,
                                            total,
                                            true,
                                            format!(
                                                "P05 LLM 降级筛选出错，全局并发上限由 {prev} 降至 {next} 后重试：{err}"
                                            ),
                                        );
                                        pending.push_front(cidx);
                                    }
                                    ConcurrencyBackoff::AlreadyLowered { prev, current } => {
                                        warn!(
                                            chunk_idx = cidx + 1,
                                            observed_concurrency = prev,
                                            current_concurrency = current,
                                            error = %err,
                                            "P05 LLM fallback batch failed after global concurrency was lowered; retrying"
                                        );
                                        if last_logged_lowered != Some((prev, current)) {
                                            last_logged_lowered = Some((prev, current));
                                            on_progress(
                                                base_done + fallback_items_done,
                                                total,
                                                true,
                                                format!(
                                                    "P05 LLM 降级筛选出错（全局并发已由 {prev} 降至 {current}），重试：{err}"
                                                ),
                                            );
                                        }
                                        pending.push_front(cidx);
                                    }
                                    ConcurrencyBackoff::AtMinimum => {
                                        set.abort_all();
                                        return Err(err);
                                    }
                                }
                            }
                            Err(join_err) => {
                                set.abort_all();
                                return Err(CoreError::Jev(format!(
                                    "P05 LLM fallback worker panicked: {join_err}"
                                )));
                            }
                        }
                    }

                    permit = llm.acquire_concurrency_permit(), if !pending.is_empty() => {
                        let Some(cidx) = pending.pop_front() else {
                            drop(permit);
                            continue;
                        };
                        let chunk_owned = fallback_chunks[cidx].to_vec();
                        let llm_clone = llm.clone();
                        let prio = crate::llm::current_llm_priority();
                        set.spawn(crate::llm::with_llm_priority(prio, async move {
                            let (permit, res) = LlmClient::run_with_permit(permit, async move {
                                evaluate_batch_with_llm(&chunk_owned, &llm_clone).await
                            })
                            .await;
                            (cidx, permit, res)
                        }));
                    }
                }
            }

            for (cidx, chunk) in fallback_chunks.iter().enumerate() {
                let mut map = chunk_maps[cidx].take().unwrap_or_default();
                for item in *chunk {
                    let eval = map.remove(&item.item_id).unwrap_or(JevEvaluation {
                        is_relevant: 0.0,
                        matched_node: "none".to_owned(),
                        info_gain: 0.0,
                        novel_topic_signal: 0.0,
                        degraded: true,
                    });
                    results.push((item.item_id.clone(), eval));
                }
            }
        }

        Ok(results)
    }

    async fn evaluate_jev_only(&self, item: &JevInput) -> Result<JevEvaluation> {
        if let Some(local) = self.local_primary.as_deref()
            && local.health.is_available()
        {
            if matches!(local.mode, JevMode::LocalCpu { .. }) {
                return Err(CoreError::Jev(
                    "local_cpu mode is evaluated via LocalSemanticRanker".to_owned(),
                ));
            }
            match evaluate_jev_request(
                &local.http,
                &local.mode,
                local.api_key.as_deref(),
                ".local",
                item,
            )
            .await
            {
                Ok(eval) => return Ok(eval),
                Err(err) => {
                    local.health.mark_unavailable(err.to_string());
                    let external_is_remote = matches!(
                        self.mode.as_ref(),
                        Some(JevMode::OpenRouterDecisions { .. } | JevMode::TypeSafeDirect { .. })
                    );
                    if external_is_remote {
                        warn!(
                            error = %err,
                            "local JEV failed; marked unavailable and falling back to external JEV"
                        );
                    } else {
                        return Err(err);
                    }
                }
            }
        }

        let Some(mode) = &self.mode else {
            return Err(CoreError::Jev("JEV mode is not configured".to_owned()));
        };
        if matches!(mode, JevMode::LocalCpu { .. }) {
            return Err(CoreError::Jev(
                "local_cpu mode is evaluated via LocalSemanticRanker".to_owned(),
            ));
        }

        evaluate_jev_request(&self.http, mode, self.api_key.as_deref(), "", item).await
    }
}

async fn evaluate_jev_request(
    http: &reqwest::Client,
    mode: &JevMode,
    api_key: Option<&str>,
    kind_suffix: &str,
    item: &JevInput,
) -> Result<JevEvaluation> {
    let (endpoint, payload) = build_jev_request(mode, item);
    let payload_json = serde_json::to_string(&payload)?;
    let (base_kind, model_label) = match mode {
        JevMode::LocalCpu { model_name } => ("local_cpu", model_name.as_str()),
        JevMode::OpenRouterDecisions { model, .. } => ("jev.decisions", model.as_str()),
        JevMode::TypeSafeDirect { .. } => ("jev.typesafe", "typesafe/systemone"),
    };
    let kind = if kind_suffix.is_empty() {
        base_kind.to_owned()
    } else {
        format!("{base_kind}{kind_suffix}")
    };
    let req_id = llm_log::next_request_id();
    llm_log::log_request(req_id, &kind, 1, 1, &endpoint, model_label, &payload_json);
    let started = Instant::now();

    let _local_gpu_permit = if crate::llm::is_loopback_url(&endpoint)
        && !crate::llm::has_held_local_gpu_permit()
    {
        Some(crate::llm::LocalGpuPriorityLimiter::global().acquire().await)
    } else {
        None
    };

    let mut req = http
        .post(&endpoint)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(payload_json);
    if let Some(key) = api_key {
        req = req.bearer_auth(key);
    }

    let resp = match req.send().await {
        Ok(resp) => resp,
        Err(e) => {
            let err = CoreError::Jev(format!("JEV network error: {}", CoreError::Http(e)));
            llm_log::log_error(req_id, &kind, 1, started.elapsed().as_millis(), &err.to_string());
            return Err(err);
        }
    };

    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    drop(_local_gpu_permit);
    llm_log::log_response(
        req_id,
        &kind,
        1,
        status.as_u16(),
        started.elapsed().as_millis(),
        &body,
    );
    if !status.is_success() {
        return Err(CoreError::Jev(format!(
            "JEV HTTP {}: {}",
            status.as_u16(),
            body.chars().take(300).collect::<String>()
        )));
    }

    let parsed: Value = serde_json::from_str(&body)
        .map_err(|e| CoreError::Jev(format!("invalid JEV response JSON: {e}")))?;

    parse_jev_response(&parsed, &item.nodes)
}

/// Builds the empirically verified `/decisions` or TypeSafe `/v1/systemone` request JSON.
pub fn build_jev_request(mode: &JevMode, item: &JevInput) -> (String, Value) {
    let user_interests: Vec<String> = item
        .nodes
        .iter()
        .take(MAX_JEV_NODE_CRITERIA)
        .map(|n| {
            if n.description.is_empty() {
                format!("{}: {}", n.id, n.name)
            } else {
                format!("{}: {} ({})", n.id, n.name, n.description)
            }
        })
        .collect();

    let mut choice_criteria: BTreeMap<String, String> = BTreeMap::new();
    for node in item.nodes.iter().take(MAX_JEV_NODE_CRITERIA) {
        let id = node.id.trim();
        if id.is_empty() || id == "none" {
            continue;
        }
        let desc = if node.description.trim().is_empty() {
            node.name.clone()
        } else {
            node.description.clone()
        };
        choice_criteria.insert(id.to_owned(), desc);
    }
    choice_criteria.insert("none".to_owned(), P04_JEV_NONE_CRITERION.to_owned());

    let truncated_content: String = item.content.chars().take(JEV_CONTENT_MAX_CHARS).collect();

    let state = json!({
        "user_criteria": item.user_criteria,
        "user_interests": user_interests,
        "article": {
            "platform": item.platform,
            "author": item.author.as_deref().unwrap_or(""),
            "title": item.title,
            "content": truncated_content,
        }
    });

    let mut questions_map = serde_json::Map::new();
    questions_map.insert(
        "is_relevant".to_owned(),
        json!({
            "type": "noul",
            "instructions": P04_JEV_IS_RELEVANT_INSTRUCTIONS,
        }),
    );
    // Cloudflare clef-flash /decisions requires `choice.criteria` to contain >= 2 entries.
    // Omit `matched_node` when no interest nodes are configured yet (parser defaults to "none").
    if choice_criteria.len() >= 2 {
        questions_map.insert(
            "matched_node".to_owned(),
            json!({
                "type": "choice",
                "instructions": P04_JEV_MATCHED_NODE_INSTRUCTIONS,
                "criteria": choice_criteria,
            }),
        );
    }
    questions_map.insert(
        "info_gain".to_owned(),
        json!({
            "type": "score",
            "instructions": P04_JEV_INFO_GAIN_INSTRUCTIONS,
            "criteria": P04_JEV_INFO_GAIN_CRITERIA,
        }),
    );
    questions_map.insert(
        "novel_topic_signal".to_owned(),
        json!({
            "type": "noul",
            "instructions": P04_JEV_NOVEL_TOPIC_INSTRUCTIONS,
        }),
    );
    let questions = Value::Object(questions_map);

    match mode {
        JevMode::LocalCpu { model_name } => {
            let body = json!({
                "model": model_name,
                "state": state,
                "questions": questions,
            });
            ("local://cpu".to_owned(), body)
        }
        JevMode::OpenRouterDecisions { base_url, model } => {
            let trimmed = base_url.trim().trim_end_matches('/');
            let endpoint = if trimmed.ends_with("/decisions") {
                trimmed.to_owned()
            } else {
                format!("{trimmed}/decisions")
            };
            let body = json!({
                "model": model,
                "state": state,
                "questions": questions,
            });
            (endpoint, body)
        }
        JevMode::TypeSafeDirect { base_url } => {
            let trimmed = base_url.trim().trim_end_matches('/');
            let endpoint = if trimmed.ends_with("/v1/systemone") {
                trimmed.to_owned()
            } else {
                format!("{trimmed}/v1/systemone")
            };
            let body = json!({
                "state": state,
                "questions": questions,
            });
            (endpoint, body)
        }
    }
}

fn parse_jev_response(raw: &Value, nodes: &[JevNodeSpec]) -> Result<JevEvaluation> {
    let answers = raw
        .get("answers")
        .or_else(|| raw.get("results"))
        .unwrap_or(raw);

    let is_relevant = extract_numeric_answer(answers.get("is_relevant"), "noul")
        .ok_or_else(|| CoreError::Jev("missing `is_relevant` in JEV response".to_owned()))?
        .clamp(0.0, 1.0);

    let raw_info_gain = extract_numeric_answer(answers.get("info_gain"), "score")
        .ok_or_else(|| CoreError::Jev("missing `info_gain` in JEV response".to_owned()))?;
    let info_gain = normalize_five_level_score(raw_info_gain);

    let novel_topic_signal = extract_numeric_answer(answers.get("novel_topic_signal"), "noul")
        .unwrap_or(0.0)
        .clamp(0.0, 1.0);

    let valid_ids: HashSet<&str> = nodes
        .iter()
        .take(MAX_JEV_NODE_CRITERIA)
        .map(|n| n.id.as_str())
        .collect();
    let raw_node = extract_choice_answer(answers.get("matched_node")).unwrap_or("none");
    let matched_node = if raw_node == "none" || valid_ids.contains(raw_node) {
        raw_node.to_owned()
    } else {
        "none".to_owned()
    };

    Ok(JevEvaluation {
        is_relevant,
        matched_node,
        info_gain,
        novel_topic_signal,
        degraded: false,
    })
}

fn extract_numeric_answer(field: Option<&Value>, primary_key: &str) -> Option<f64> {
    let v = field?;
    if let Some(num) = v.as_f64() {
        return Some(num);
    }
    v.get(primary_key)
        .and_then(Value::as_f64)
        .or_else(|| v.get("value").and_then(Value::as_f64))
        .or_else(|| v.get("probability").and_then(Value::as_f64))
}

fn extract_choice_answer(field: Option<&Value>) -> Option<&str> {
    let v = field?;
    if let Some(s) = v.as_str() {
        return Some(s);
    }
    v.get("choice")
        .and_then(Value::as_str)
        .or_else(|| v.get("value").and_then(Value::as_str))
}

#[derive(Debug, Deserialize)]
struct P05BatchResponse {
    evaluations: Vec<P05ItemEvaluation>,
}

#[derive(Debug, Deserialize)]
struct P05ItemEvaluation {
    item_id: String,
    is_relevant: f64,
    matched_node: String,
    info_gain: f64,
    novel_topic_signal: f64,
}

async fn evaluate_batch_with_llm(
    items: &[JevInput],
    llm: &LlmClient,
) -> Result<HashMap<String, JevEvaluation>> {
    if items.is_empty() {
        return Ok(HashMap::new());
    }

    let first = &items[0];
    let criteria_json = serde_json::to_string_pretty(&first.user_criteria)?;
    let nodes_json = serde_json::to_string_pretty(&first.nodes)?;
    let valid_ids: HashSet<&str> = first.nodes.iter().map(|n| n.id.as_str()).collect();

    let compact_items: Vec<Value> = items
        .iter()
        .map(|it| {
            let snippet: String = it.content.chars().take(FALLBACK_SNIPPET_MAX_CHARS).collect();
            json!({
                "item_id": it.item_id,
                "platform": it.platform,
                "title": it.title,
                "snippet": snippet,
            })
        })
        .collect();
    let items_json = serde_json::to_string_pretty(&compact_items)?;

    let prompt = p05_jev_llm_fallback_batch(&criteria_json, &nodes_json, &items_json);
    let parsed: P05BatchResponse = llm.chat_json(&prompt.system, &prompt.user).await?;

    let mut out = HashMap::with_capacity(parsed.evaluations.len());
    for ev in parsed.evaluations {
        let matched_node = if ev.matched_node == "none" || valid_ids.contains(ev.matched_node.as_str())
        {
            ev.matched_node
        } else {
            "none".to_owned()
        };
        out.insert(
            ev.item_id,
            JevEvaluation {
                is_relevant: ev.is_relevant.clamp(0.0, 1.0),
                matched_node,
                info_gain: ev.info_gain.clamp(0.0, 1.0),
                novel_topic_signal: ev.novel_topic_signal.clamp(0.0, 1.0),
                degraded: true,
            },
        );
    }

    Ok(out)
}
