//! OpenAI-compatible LLM client (`/chat/completions`) supporting text, robust JSON parsing,
//! reasoning-model responses, and SSE streaming.

use std::time::Duration;

use futures_util::StreamExt;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::json;
use tokio::sync::mpsc;

use crate::config::{DEFAULT_LLM_MODEL, DEFAULT_OPENROUTER_BASE_URL};
use crate::error::{CoreError, Result};

const DEFAULT_LLM_TIMEOUT_SECS: u64 = 240;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
}

impl ChatMessage {
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: "system".to_owned(),
            content: content.into(),
        }
    }

    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: "user".to_owned(),
            content: content.into(),
        }
    }

    pub fn assistant(content: impl Into<String>) -> Self {
        Self {
            role: "assistant".to_owned(),
            content: content.into(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct LlmClient {
    http: reqwest::Client,
    base_url: String,
    api_key: String,
    model: String,
}

impl LlmClient {
    pub fn new(
        base_url: impl Into<String>,
        api_key: impl Into<String>,
        model: impl Into<String>,
    ) -> Result<Self> {
        Self::with_timeout(
            base_url,
            api_key,
            model,
            Duration::from_secs(DEFAULT_LLM_TIMEOUT_SECS),
        )
    }

    pub fn with_timeout(
        base_url: impl Into<String>,
        api_key: impl Into<String>,
        model: impl Into<String>,
        timeout: Duration,
    ) -> Result<Self> {
        let http = reqwest::Client::builder().timeout(timeout).build()?;
        let base_raw = base_url.into();
        let base = if base_raw.trim().is_empty() {
            DEFAULT_OPENROUTER_BASE_URL.to_owned()
        } else {
            base_raw.trim().trim_end_matches('/').to_owned()
        };
        let model_raw = model.into();
        let model = if model_raw.trim().is_empty() {
            DEFAULT_LLM_MODEL.to_owned()
        } else {
            model_raw.trim().to_owned()
        };
        Ok(Self {
            http,
            base_url: base,
            api_key: api_key.into(),
            model,
        })
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    fn endpoint(&self) -> String {
        if self.base_url.ends_with("/chat/completions") {
            self.base_url.clone()
        } else {
            format!("{}/chat/completions", self.base_url)
        }
    }

    pub async fn chat_text(&self, system: &str, user: &str) -> Result<String> {
        let messages = [ChatMessage::system(system), ChatMessage::user(user)];
        self.chat_messages(&messages).await
    }

    pub async fn chat_messages(&self, messages: &[ChatMessage]) -> Result<String> {
        let body = json!({
            "model": self.model,
            "messages": messages,
            "temperature": 0.2,
            "stream": false,
        });

        let mut req = self.http.post(self.endpoint()).json(&body);
        if !self.api_key.trim().is_empty() {
            req = req.bearer_auth(self.api_key.trim());
        }

        let resp = req.send().await?;
        let status = resp.status();
        let raw_text = resp.text().await?;
        if !status.is_success() {
            return Err(CoreError::Llm(format!(
                "HTTP {}: {}",
                status.as_u16(),
                truncate_error(&raw_text, 400)
            )));
        }

        let parsed: ChatCompletionResponse = serde_json::from_str(&raw_text).map_err(|e| {
            CoreError::Llm(format!(
                "invalid chat completion JSON: {e}; body={}",
                truncate_error(&raw_text, 300)
            ))
        })?;

        let choice = parsed
            .choices
            .into_iter()
            .next()
            .ok_or_else(|| CoreError::Llm("chat completion returned zero choices".to_owned()))?;

        let content = choice
            .message
            .content
            .map(|c| c.into_text())
            .unwrap_or_default();
        let cleaned = strip_think_tags(&content);
        if cleaned.trim().is_empty() {
            return Err(CoreError::Llm(
                "chat completion returned empty content".to_owned(),
            ));
        }
        Ok(cleaned)
    }

    /// Invokes `/chat/completions` and deserializes a JSON payload, transparently stripping
    /// `<think>...</think>` blocks and markdown code fences from reasoning or chat models.
    pub async fn chat_json<T: DeserializeOwned>(&self, system: &str, user: &str) -> Result<T> {
        let raw = self.chat_text(system, user).await?;
        let extracted = extract_json_payload(&raw)?;
        serde_json::from_str(&extracted).map_err(|e| {
            CoreError::Llm(format!(
                "failed to deserialize LLM JSON: {e}; payload={}",
                truncate_error(&extracted, 400)
            ))
        })
    }

    /// Streams assistant text chunks via SSE over a bounded Tokio channel.
    pub async fn chat_stream(
        &self,
        system: &str,
        user: &str,
    ) -> Result<mpsc::Receiver<Result<String>>> {
        let messages = [ChatMessage::system(system), ChatMessage::user(user)];
        let body = json!({
            "model": self.model,
            "messages": messages,
            "temperature": 0.3,
            "stream": true,
        });

        let mut req = self.http.post(self.endpoint()).json(&body);
        if !self.api_key.trim().is_empty() {
            req = req.bearer_auth(self.api_key.trim());
        }

        let resp = req.send().await?;
        let status = resp.status();
        if !status.is_success() {
            let err_body = resp.text().await.unwrap_or_default();
            return Err(CoreError::Llm(format!(
                "HTTP {}: {}",
                status.as_u16(),
                truncate_error(&err_body, 400)
            )));
        }

        let (tx, rx) = mpsc::channel(64);
        tokio::spawn(async move {
            let mut stream = resp.bytes_stream();
            let mut buf = String::new();

            while let Some(chunk_res) = stream.next().await {
                match chunk_res {
                    Ok(bytes) => {
                        buf.push_str(&String::from_utf8_lossy(&bytes));
                        while let Some(newline_pos) = buf.find('\n') {
                            let line = buf[..newline_pos].trim().to_owned();
                            buf.drain(..=newline_pos);

                            if line.is_empty() || line.starts_with(':') {
                                continue;
                            }
                            let Some(data) = line.strip_prefix("data:") else {
                                continue;
                            };
                            let data = data.trim();
                            if data == "[DONE]" {
                                return;
                            }
                            if let Ok(chunk) = serde_json::from_str::<ChatStreamChunk>(data) {
                                for choice in chunk.choices {
                                    if let Some(delta_text) = choice.delta.content
                                        && !delta_text.is_empty()
                                        && tx.send(Ok(delta_text)).await.is_err()
                                    {
                                        return;
                                    }
                                }
                            }
                        }
                    }
                    Err(e) => {
                        let _ = tx.send(Err(CoreError::Http(e))).await;
                        return;
                    }
                }
            }
        });

        Ok(rx)
    }
}

#[derive(Debug, Deserialize)]
struct ChatCompletionResponse {
    choices: Vec<ChatChoice>,
}

#[derive(Debug, Deserialize)]
struct ChatChoice {
    message: ChatResponseMessage,
}

#[derive(Debug, Deserialize)]
struct ChatResponseMessage {
    content: Option<MessageContent>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum MessageContent {
    Text(String),
    Parts(Vec<ContentPart>),
}

#[derive(Debug, Deserialize)]
struct ContentPart {
    #[serde(default)]
    text: Option<String>,
}

impl MessageContent {
    fn into_text(self) -> String {
        match self {
            Self::Text(s) => s,
            Self::Parts(parts) => parts
                .into_iter()
                .filter_map(|p| p.text)
                .collect::<Vec<_>>()
                .join(""),
        }
    }
}

#[derive(Debug, Deserialize)]
struct ChatStreamChunk {
    choices: Vec<ChatStreamChoice>,
}

#[derive(Debug, Deserialize)]
struct ChatStreamChoice {
    delta: ChatStreamDelta,
}

#[derive(Debug, Deserialize)]
struct ChatStreamDelta {
    #[serde(default)]
    content: Option<String>,
}

/// Strips `<think>...</think>` blocks emitted by reasoning models.
pub fn strip_think_tags(raw: &str) -> String {
    let mut text = raw.to_owned();
    while let Some(start) = text.find("<think>") {
        if let Some(end_rel) = text[start..].find("</think>") {
            let end = start + end_rel + "</think>".len();
            text.replace_range(start..end, "");
        } else {
            break;
        }
    }
    text.trim().to_owned()
}

/// Extracts a clean JSON object or array string from raw LLM output (handling `<think>` tags,
/// markdown code fences, and leading/trailing prose).
pub fn extract_json_payload(raw: &str) -> Result<String> {
    let cleaned = strip_think_tags(raw);
    let trimmed = cleaned.trim();

    if serde_json::from_str::<serde_json::Value>(trimmed).is_ok() {
        return Ok(trimmed.to_owned());
    }

    // Check markdown fenced block ```json ... ``` or ``` ... ```
    if let Some(fence_start) = trimmed.find("```") {
        let after_open = &trimmed[fence_start + 3..];
        let body_start = after_open.find('\n').map(|i| i + 1).unwrap_or(0);
        let body = &after_open[body_start..];
        if let Some(fence_end) = body.find("```") {
            let candidate = body[..fence_end].trim();
            if serde_json::from_str::<serde_json::Value>(candidate).is_ok() {
                return Ok(candidate.to_owned());
            }
        }
    }

    // Fallback: locate the first balanced `{...}` or `[...]`.
    if let Some(balanced) = find_balanced_json(trimmed)
        && serde_json::from_str::<serde_json::Value>(balanced).is_ok()
    {
        return Ok(balanced.to_owned());
    }

    Err(CoreError::Llm(format!(
        "no valid JSON payload found in LLM response: {}",
        truncate_error(trimmed, 300)
    )))
}

fn find_balanced_json(text: &str) -> Option<&str> {
    let bytes = text.as_bytes();
    let start = bytes.iter().position(|&b| b == b'{' || b == b'[')?;
    let mut stack: Vec<u8> = Vec::new();
    let mut in_string = false;
    let mut escaped = false;

    for (offset, &b) in bytes[start..].iter().enumerate() {
        if in_string {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
            continue;
        }

        match b {
            b'"' => in_string = true,
            b'{' => stack.push(b'}'),
            b'[' => stack.push(b']'),
            b'}' | b']' => {
                if stack.last() == Some(&b) {
                    stack.pop();
                    if stack.is_empty() {
                        return Some(&text[start..=start + offset]);
                    }
                } else {
                    return None;
                }
            }
            _ => {}
        }
    }
    None
}

fn truncate_error(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}
