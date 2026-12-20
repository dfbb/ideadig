//! JEV (`/decisions` & TypeSafe `/v1/systemone`) relevance & info-gain client with automatic
//! `P05` LLM fallback on 403/429/5xx/network/unconfigured errors.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tracing::warn;

use crate::config::{DEFAULT_JEV_MODEL, default_openrouter_base_url};
use crate::error::{CoreError, Result};
use crate::llm::LlmClient;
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

/// JEV routing mode configured in `Settings`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum JevMode {
    OpenRouterDecisions { base_url: String, model: String },
    TypeSafeDirect { base_url: String },
}

impl Default for JevMode {
    fn default() -> Self {
        Self::OpenRouterDecisions {
            base_url: default_openrouter_base_url(),
            model: DEFAULT_JEV_MODEL.to_owned(),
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

/// JEV client supporting OpenRouter `/decisions` (`cloudflare/clef-flash`), TypeSafe direct
/// `/v1/systemone`, and automatic fallback to `P05` LLM batch scoring.
#[derive(Debug, Clone)]
pub struct JevClient {
    http: reqwest::Client,
    mode: Option<JevMode>,
    api_key: Option<String>,
}

impl JevClient {
    pub fn new(mode: JevMode, api_key: Option<String>) -> Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(DEFAULT_JEV_TIMEOUT_SECS))
            .build()?;
        Ok(Self {
            http,
            mode: Some(mode),
            api_key: api_key
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty()),
        })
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
        if items.is_empty() {
            return Ok(Vec::new());
        }

        let mut results = Vec::with_capacity(items.len());
        let mut fallback_start_idx: Option<usize> = None;

        for (idx, item) in items.iter().enumerate() {
            match self.evaluate_jev_only(item).await {
                Ok(eval) => results.push((item.item_id.clone(), eval)),
                Err(err) => {
                    if fallback_llm.is_some() {
                        warn!(
                            "JEV batch circuit-breaker triggered at item {}: {err}; switching remainder to P05 LLM",
                            item.item_id
                        );
                        fallback_start_idx = Some(idx);
                        break;
                    }
                    return Err(err);
                }
            }
        }

        if let (Some(start), Some(llm)) = (fallback_start_idx, fallback_llm) {
            for chunk in items[start..].chunks(FALLBACK_BATCH_SIZE) {
                let mut map = evaluate_batch_with_llm(chunk, llm).await?;
                for item in chunk {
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
        let Some(mode) = &self.mode else {
            return Err(CoreError::Jev("JEV mode is not configured".to_owned()));
        };

        let (endpoint, payload) = build_jev_request(mode, item);

        let mut req = self.http.post(&endpoint).json(&payload);
        if let Some(key) = &self.api_key {
            req = req.bearer_auth(key);
        }

        let resp = req
            .send()
            .await
            .map_err(|e| CoreError::Jev(format!("JEV network error: {e}")))?;

        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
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
        let desc = if node.description.trim().is_empty() {
            node.name.clone()
        } else {
            node.description.clone()
        };
        choice_criteria.insert(node.id.clone(), desc);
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

    let questions = json!({
        "is_relevant": {
            "type": "noul",
            "instructions": P04_JEV_IS_RELEVANT_INSTRUCTIONS,
        },
        "matched_node": {
            "type": "choice",
            "instructions": P04_JEV_MATCHED_NODE_INSTRUCTIONS,
            "criteria": choice_criteria,
        },
        "info_gain": {
            "type": "score",
            "instructions": P04_JEV_INFO_GAIN_INSTRUCTIONS,
            "criteria": P04_JEV_INFO_GAIN_CRITERIA,
        },
        "novel_topic_signal": {
            "type": "noul",
            "instructions": P04_JEV_NOVEL_TOPIC_INSTRUCTIONS,
        }
    });

    match mode {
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
