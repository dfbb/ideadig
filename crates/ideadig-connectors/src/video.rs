use crate::RawFeedItem;
use crate::error::ConnectorError;
use async_trait::async_trait;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use vidcli::{CdpConfig, CookieSource, SubtitleCue, SubtitleOptions, VidCli};

pub const DEFAULT_OPENROUTER_ASR_MODEL: &str = "cohere/transcribe-2-nano:floor";
pub const MAX_ASR_CHUNK_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_ASR_CHUNKS: usize = 6;
pub const YOUTUBE_SUBTITLE_CONCURRENCY: usize = 4;

const ASR_CONNECT_TIMEOUT_SECS: u64 = 15;
const ASR_REQUEST_TIMEOUT_SECS: u64 = 300;
const SUBTITLE_PARA_SOFT_CHARS: usize = 320;
const SUBTITLE_PARA_HARD_CHARS: usize = 550;
const SUBTITLE_SILENCE_GAP_MS: u64 = 2_500;
const ASR_PARA_TARGET_CHARS: usize = 350;
const ASR_PARA_MAX_CHARS: usize = 500;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VideoMetadata {
    pub url: String,
    pub title: String,
    pub author: Option<String>,
    pub duration_secs: Option<u64>,
    pub description: String,
}

#[async_trait]
pub trait VideoConnector: Send + Sync {
    async fn fetch_metadata(&self, url: &str) -> Result<VideoMetadata, ConnectorError>;
    async fn fetch_transcript(&self, url: &str) -> Result<String, ConnectorError>;
}

#[async_trait]
pub trait AudioTranscriber: Send + Sync {
    async fn transcribe(&self, audio_path: &Path) -> Result<String, ConnectorError>;
}

/// v1 placeholder connector — kept for backwards compatibility with legacy tests.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopVideoConnector;

#[async_trait]
impl VideoConnector for NoopVideoConnector {
    async fn fetch_metadata(&self, _url: &str) -> Result<VideoMetadata, ConnectorError> {
        Err(ConnectorError::NotSupportedInV1)
    }

    async fn fetch_transcript(&self, _url: &str) -> Result<String, ConnectorError> {
        Err(ConnectorError::NotSupportedInV1)
    }
}

#[async_trait]
impl AudioTranscriber for NoopVideoConnector {
    async fn transcribe(&self, _audio_path: &Path) -> Result<String, ConnectorError> {
        Err(ConnectorError::NotSupportedInV1)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenRouterAsrConfig {
    pub base_url: String,
    pub model: String,
    pub api_key: Option<String>,
}

/// Optional local ASR primary endpoint shared with the core health slot.
#[derive(Clone)]
pub struct LocalAsrFallbackConfig {
    pub base_url: String,
    pub model: String,
    pub api_key: Option<String>,
    pub available: Arc<std::sync::atomic::AtomicBool>,
    pub last_error: Arc<std::sync::Mutex<Option<String>>>,
    pub on_unavailable: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl LocalAsrFallbackConfig {
    fn is_usable(&self) -> bool {
        !self.base_url.trim().is_empty()
            && !self.model.trim().is_empty()
            && self.available.load(std::sync::atomic::Ordering::Acquire)
    }

    fn mark_unavailable(&self, err: impl Into<String>) {
        let msg = err.into();
        {
            let mut guard = self.last_error.lock().unwrap_or_else(|p| p.into_inner());
            *guard = Some(msg);
        }
        self.available
            .store(false, std::sync::atomic::Ordering::Release);
        if let Some(cb) = &self.on_unavailable {
            cb();
        }
    }
}

#[derive(Clone)]
pub struct OpenRouterTranscriber {
    config: OpenRouterAsrConfig,
    client: reqwest::Client,
    local: Option<LocalAsrFallbackConfig>,
    local_client: Option<reqwest::Client>,
}

impl OpenRouterTranscriber {
    pub fn new(config: OpenRouterAsrConfig) -> Result<Self, ConnectorError> {
        let base_url = config.base_url.trim().to_string();
        if base_url.is_empty() {
            return Err(ConnectorError::InvalidInput(
                "OpenRouter ASR base_url must not be empty".to_string(),
            ));
        }
        let model = if config.model.trim().is_empty() {
            DEFAULT_OPENROUTER_ASR_MODEL.to_string()
        } else {
            config.model.trim().to_string()
        };
        let mut builder = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(ASR_CONNECT_TIMEOUT_SECS))
            .timeout(Duration::from_secs(ASR_REQUEST_TIMEOUT_SECS))
            .user_agent("IdeaDig/0.1 (+https://ideadig.local)");
        if is_loopback_url(&base_url) {
            builder = builder.no_proxy();
        }
        let client = builder.build()?;

        Ok(Self {
            config: OpenRouterAsrConfig {
                base_url,
                model,
                api_key: config.api_key,
            },
            client,
            local: None,
            local_client: None,
        })
    }

    /// Attaches an optional local ASR primary endpoint. On failure, marks the local health
    /// slot unavailable and transparently falls back to `self.config` when configured.
    pub fn with_local_primary(mut self, local: Option<LocalAsrFallbackConfig>) -> Self {
        self.local_client = local.as_ref().and_then(|cfg| {
            let trimmed = cfg.base_url.trim();
            if trimmed.is_empty() {
                return None;
            }
            let mut builder = reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(5))
                .timeout(Duration::from_secs(ASR_REQUEST_TIMEOUT_SECS))
                .user_agent("IdeaDig/0.1 (+https://ideadig.local)");
            if is_loopback_url(trimmed) {
                builder = builder.no_proxy();
            }
            builder.build().ok()
        });
        self.local = local;
        self
    }

    fn has_external_fallback(&self, local: &LocalAsrFallbackConfig) -> bool {
        let ext_base = self.config.base_url.trim().trim_end_matches('/');
        if ext_base.is_empty() {
            return false;
        }
        let has_key = self
            .config
            .api_key
            .as_deref()
            .map(str::trim)
            .is_some_and(|k| !k.is_empty());
        let local_base = local.base_url.trim().trim_end_matches('/');
        has_key || ext_base != local_base
    }

    pub async fn transcribe_mp3_bytes(&self, mp3_bytes: &[u8]) -> Result<String, ConnectorError> {
        self.transcribe_mp3_bytes_with_limits(mp3_bytes, MAX_ASR_CHUNK_BYTES, MAX_ASR_CHUNKS)
            .await
    }

    async fn transcribe_mp3_bytes_with_limits(
        &self,
        mp3_bytes: &[u8],
        max_chunk_bytes: usize,
        max_chunks: usize,
    ) -> Result<String, ConnectorError> {
        if mp3_bytes.is_empty() {
            return Err(ConnectorError::InvalidInput(
                "empty MP3 audio payload".to_string(),
            ));
        }

        let chunks = split_mp3_on_frame_boundaries(mp3_bytes, max_chunk_bytes, max_chunks);

        if let (Some(local), Some(local_client)) = (self.local.as_ref(), self.local_client.as_ref())
            && local.is_usable()
        {
            match transcribe_chunks_with_client(
                local_client,
                &local.base_url,
                &local.model,
                local.api_key.as_deref(),
                &chunks,
                true,
            )
            .await
            {
                Ok(md) => return Ok(md),
                Err(err) => {
                    local.mark_unavailable(err.to_string());
                    if self.has_external_fallback(local) {
                        tracing::warn!(
                            local_base_url = %local.base_url,
                            local_model = %local.model,
                            fallback_base_url = %self.config.base_url,
                            fallback_model = %self.config.model,
                            error = %err,
                            "local ASR failed; falling back to external ASR"
                        );
                    } else {
                        return Err(err);
                    }
                }
            }
        }

        if let Some(local) = self.local.as_ref()
            && !local.is_usable()
            && !self.has_external_fallback(local)
        {
            return Err(ConnectorError::Other(
                "本地 ASR 当前不可用，且未配置外部 ASR 回退服务".to_string(),
            ));
        }

        transcribe_chunks_with_client(
            &self.client,
            &self.config.base_url,
            &self.config.model,
            self.config.api_key.as_deref(),
            &chunks,
            false,
        )
        .await
    }
}

async fn transcribe_chunks_with_client(
    client: &reqwest::Client,
    base_url: &str,
    model: &str,
    api_key: Option<&str>,
    chunks: &[&[u8]],
    allow_multipart_fallback: bool,
) -> Result<String, ConnectorError> {
    let endpoint = transcriptions_endpoint(base_url);
    let total_chunks = chunks.len();
    let trimmed_key = api_key.map(str::trim).filter(|k| !k.is_empty());
    let mut transcripts = Vec::with_capacity(total_chunks);

    for (idx, chunk) in chunks.iter().enumerate() {
        let started = Instant::now();
        let encoded = base64::engine::general_purpose::STANDARD.encode(*chunk);
        let send_json_chunk = |model_id: &str| {
            let payload = json!({
                "model": model_id,
                "input_audio": {
                    "data": encoded,
                    "format": "mp3",
                }
            });
            let mut req = client.post(&endpoint).json(&payload);
            if let Some(key) = trimmed_key {
                req = req.bearer_auth(key);
            }
            req.send()
        };

        let resp = send_json_chunk(model).await?;
        let mut status = resp.status();
        let mut body_text = resp.text().await?;

        if matches!(status.as_u16(), 400 | 404)
            && let Some(stripped_model) = model.strip_suffix(":floor")
            && !stripped_model.is_empty()
        {
            let retry_resp = send_json_chunk(stripped_model).await?;
            status = retry_resp.status();
            body_text = retry_resp.text().await?;
        }

        if allow_multipart_fallback && matches!(status.as_u16(), 400 | 415 | 422) {
            let boundary = format!(
                "----IdeaDigAsrBoundary{}",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0)
            );
            let multipart_body = build_asr_multipart_body(&boundary, model, chunk);
            let mut req = client
                .post(&endpoint)
                .header(
                    reqwest::header::CONTENT_TYPE,
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(multipart_body);
            if let Some(key) = trimmed_key {
                req = req.bearer_auth(key);
            }
            let mp_resp = req.send().await?;
            status = mp_resp.status();
            body_text = mp_resp.text().await?;
        }

        if !status.is_success() {
            let summary: String = body_text.trim().chars().take(400).collect();
            tracing::warn!(
                endpoint = %endpoint,
                model = %model,
                status = status.as_u16(),
                chunk_index = idx + 1,
                total_chunks,
                chunk_bytes = chunk.len(),
                elapsed_ms = started.elapsed().as_millis() as u64,
                "OpenRouter ASR chunk request failed"
            );
            return Err(ConnectorError::Other(format!(
                "OpenRouter ASR HTTP {}: {}",
                status.as_u16(),
                summary
            )));
        }

        let parsed: Value = serde_json::from_str(&body_text).map_err(|err| {
            ConnectorError::Other(format!("OpenRouter ASR invalid JSON response: {err}"))
        })?;
        let chunk_text = parsed
            .get("text")
            .and_then(Value::as_str)
            .map(str::trim)
            .ok_or_else(|| {
                ConnectorError::Other(
                    "OpenRouter ASR response missing string 'text' field".to_string(),
                )
            })?;

        tracing::debug!(
            endpoint = %endpoint,
            model = %model,
            chunk_index = idx + 1,
            total_chunks,
            chunk_bytes = chunk.len(),
            elapsed_ms = started.elapsed().as_millis() as u64,
            text_chars = chunk_text.chars().count(),
            "OpenRouter ASR chunk transcribed"
        );

        if !chunk_text.is_empty() {
            transcripts.push(chunk_text.to_string());
        }
    }

    let joined = transcripts.join("\n");
    Ok(format_asr_transcript_markdown(&joined))
}

fn build_asr_multipart_body(boundary: &str, model: &str, mp3_bytes: &[u8]) -> Vec<u8> {
    let mut body = Vec::with_capacity(mp3_bytes.len() + 256);
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\n{model}\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"audio.mp3\"\r\nContent-Type: audio/mpeg\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(mp3_bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    body
}

pub fn is_loopback_url(raw: &str) -> bool {
    let Ok(parsed) = url::Url::parse(raw.trim()) else {
        return false;
    };
    match parsed.host() {
        Some(url::Host::Domain(host)) => host.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

#[async_trait]
impl AudioTranscriber for OpenRouterTranscriber {
    async fn transcribe(&self, audio_path: &Path) -> Result<String, ConnectorError> {
        let bytes = tokio::fs::read(audio_path).await?;
        self.transcribe_mp3_bytes(&bytes).await
    }
}

fn transcriptions_endpoint(base_url: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.ends_with("/audio/transcriptions") {
        trimmed.to_string()
    } else {
        format!("{trimmed}/audio/transcriptions")
    }
}

/// Splits an MP3 byte buffer into chunks `<= max_chunk_bytes` (capped at `max_chunks`)
/// strictly along MPEG Audio Layer III frame boundaries after skipping any leading ID3v2 tag.
/// Falls back to byte slicing only if no valid MPEG Layer III frame sync header is found.
pub fn split_mp3_on_frame_boundaries(
    data: &[u8],
    max_chunk_bytes: usize,
    max_chunks: usize,
) -> Vec<&[u8]> {
    if data.is_empty() || max_chunk_bytes == 0 || max_chunks == 0 {
        return Vec::new();
    }
    if data.len() <= max_chunk_bytes {
        return vec![data];
    }

    let start = skip_id3v2_header(data);
    let frames = collect_mpeg_l3_frames(data, start);

    if frames.is_empty() {
        return data.chunks(max_chunk_bytes).take(max_chunks).collect();
    }

    let mut chunks = Vec::new();
    let mut idx = 0;
    while idx < frames.len() && chunks.len() < max_chunks {
        let chunk_start = frames[idx].0;
        let mut chunk_end = frames[idx].1;
        idx += 1;
        while idx < frames.len() && frames[idx].1 - chunk_start <= max_chunk_bytes {
            chunk_end = frames[idx].1;
            idx += 1;
        }
        chunks.push(&data[chunk_start..chunk_end]);
    }
    chunks
}

fn skip_id3v2_header(data: &[u8]) -> usize {
    if data.len() >= 10
        && data.starts_with(b"ID3")
        && data[6..10].iter().all(|&b| b < 0x80)
    {
        let size = ((data[6] as usize) << 21)
            | ((data[7] as usize) << 14)
            | ((data[8] as usize) << 7)
            | (data[9] as usize);
        let footer = if (data[5] & 0x10) != 0 { 10 } else { 0 };
        (10 + size + footer).min(data.len())
    } else {
        0
    }
}

fn parse_mpeg_l3_frame_len(header: &[u8]) -> Option<usize> {
    if header.len() < 4 {
        return None;
    }
    let b0 = header[0];
    let b1 = header[1];
    let b2 = header[2];
    if b0 != 0xFF || (b1 & 0xE0) != 0xE0 {
        return None;
    }

    let version = (b1 >> 3) & 0x03;
    let layer = (b1 >> 1) & 0x03;
    // Reject reserved version (01) and non-Layer-III (Layer III == 01)
    if version == 0x01 || layer != 0x01 {
        return None;
    }

    let bitrate_idx = ((b2 >> 4) & 0x0F) as usize;
    let sr_idx = ((b2 >> 2) & 0x03) as usize;
    if bitrate_idx == 0 || bitrate_idx == 15 || sr_idx == 3 {
        return None;
    }

    const MPEG1_L3_BITRATES: [usize; 16] = [
        0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 0,
    ];
    const MPEG2_L3_BITRATES: [usize; 16] = [
        0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160, 0,
    ];

    let (coeff, bitrate_kbps, sample_rate) = match version {
        0x03 => (
            144usize,
            MPEG1_L3_BITRATES[bitrate_idx],
            [44_100usize, 48_000, 32_000][sr_idx],
        ),
        0x02 => (
            72usize,
            MPEG2_L3_BITRATES[bitrate_idx],
            [22_050usize, 24_000, 16_000][sr_idx],
        ),
        0x00 => (
            72usize,
            MPEG2_L3_BITRATES[bitrate_idx],
            [11_025usize, 12_000, 8_000][sr_idx],
        ),
        _ => return None,
    };

    let padding = ((b2 >> 1) & 0x01) as usize;
    let frame_len = (coeff * bitrate_kbps * 1000) / sample_rate + padding;
    (frame_len >= 4).then_some(frame_len)
}

fn collect_mpeg_l3_frames(data: &[u8], start: usize) -> Vec<(usize, usize)> {
    let mut first_pos = None;
    let mut fallback_single = None;

    let mut scan = start;
    while scan + 4 <= data.len() {
        if let Some(len) = parse_mpeg_l3_frame_len(&data[scan..])
            && scan + len <= data.len()
        {
            if fallback_single.is_none() {
                fallback_single = Some(scan);
            }
            let next = scan + len;
            let confirmed = next == data.len()
                || parse_mpeg_l3_frame_len(&data[next..]).is_some()
                || data[next..].starts_with(b"TAG");
            if confirmed {
                first_pos = Some(scan);
                break;
            }
        }
        scan += 1;
    }

    let Some(mut pos) = first_pos.or(fallback_single) else {
        return Vec::new();
    };

    let mut frames = Vec::new();
    while pos + 4 <= data.len() {
        let Some(len) = parse_mpeg_l3_frame_len(&data[pos..]) else {
            break;
        };
        if pos + len > data.len() {
            break;
        }
        frames.push((pos, pos + len));
        pos += len;
    }
    frames
}

/// Formats `vidcli` subtitle cues into readable Markdown paragraphs with rolling-caption
/// deduplication, sentence/silence-gap paragraph breaks, and `**[MM:SS]**` / `**[HH:MM:SS]**` anchors.
pub fn format_subtitle_cues_markdown(cues: &[SubtitleCue]) -> String {
    let mut emitted_lines: Vec<String> = Vec::new();
    let mut paragraphs: Vec<String> = Vec::new();
    let mut para_text = String::new();
    let mut para_start_ms: Option<u64> = None;
    let mut prev_end_ms: Option<u64> = None;

    for cue in cues {
        let cleaned = strip_subtitle_inline_tags(&cue.text);
        let lines: Vec<String> = cleaned
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_string)
            .collect();
        if lines.is_empty() {
            continue;
        }

        let max_overlap = emitted_lines.len().min(lines.len());
        let mut overlap = 0usize;
        for k in (1..=max_overlap).rev() {
            if emitted_lines[emitted_lines.len() - k..] == lines[..k] {
                overlap = k;
                break;
            }
        }

        let new_lines: Vec<String> = lines.into_iter().skip(overlap).collect();
        if new_lines.is_empty() {
            continue;
        }
        emitted_lines.extend(new_lines.iter().cloned());

        let mut cue_text = String::new();
        for line in &new_lines {
            append_segment(&mut cue_text, line);
        }
        if cue_text.is_empty() {
            continue;
        }

        if !para_text.is_empty()
            && let Some(prev_end) = prev_end_ms
            && cue.start_ms.saturating_sub(prev_end) >= SUBTITLE_SILENCE_GAP_MS
        {
            flush_subtitle_paragraph(&mut paragraphs, &mut para_text, &mut para_start_ms);
        }

        if para_start_ms.is_none() {
            para_start_ms = Some(cue.start_ms);
        }
        append_segment(&mut para_text, &cue_text);
        prev_end_ms = Some(cue.end_ms.max(cue.start_ms));

        let char_count = para_text.chars().count();
        if (char_count >= SUBTITLE_PARA_SOFT_CHARS && ends_with_sentence_punct(&para_text))
            || char_count >= SUBTITLE_PARA_HARD_CHARS
        {
            flush_subtitle_paragraph(&mut paragraphs, &mut para_text, &mut para_start_ms);
        }
    }

    if !para_text.is_empty() {
        flush_subtitle_paragraph(&mut paragraphs, &mut para_text, &mut para_start_ms);
    }

    paragraphs.join("\n\n")
}

fn flush_subtitle_paragraph(
    paragraphs: &mut Vec<String>,
    para_text: &mut String,
    para_start_ms: &mut Option<u64>,
) {
    let trimmed = para_text.trim();
    if !trimmed.is_empty() {
        let anchor = format_timestamp_anchor(para_start_ms.unwrap_or(0));
        paragraphs.push(format!("**[{anchor}]** {trimmed}"));
    }
    para_text.clear();
    *para_start_ms = None;
}

fn format_timestamp_anchor(ms: u64) -> String {
    let total_secs = ms / 1000;
    let hours = total_secs / 3600;
    let minutes = (total_secs % 3600) / 60;
    let seconds = total_secs % 60;
    if hours > 0 {
        format!("{hours:02}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes:02}:{seconds:02}")
    }
}

fn strip_subtitle_inline_tags(input: &str) -> String {
    // Strip ASS override tags `{\...}` and HTML/WebVTT `<...>` tags.
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '<' {
            let mut look = chars.clone();
            let mut closed = false;
            for nc in look.by_ref() {
                if nc == '>' {
                    closed = true;
                    break;
                }
                if nc == '<' || nc == '\n' {
                    break;
                }
            }
            if closed {
                for nc in chars.by_ref() {
                    if nc == '>' {
                        break;
                    }
                }
                continue;
            }
        } else if c == '{' && chars.peek() == Some(&'\\') {
            let mut look = chars.clone();
            let mut closed = false;
            for nc in look.by_ref() {
                if nc == '}' {
                    closed = true;
                    break;
                }
                if nc == '\n' {
                    break;
                }
            }
            if closed {
                for nc in chars.by_ref() {
                    if nc == '}' {
                        break;
                    }
                }
                continue;
            }
        }
        out.push(c);
    }

    let decoded = crate::media::decode_html_entities(&out);
    decoded.replace("\r\n", "\n").replace('\r', "\n")
}

/// Formats raw ASR transcript text into readable paragraphs (~350–500 chars on sentence boundaries).
pub fn format_asr_transcript_markdown(raw_text: &str) -> String {
    let mut normalized = String::new();
    for line in raw_text.lines() {
        let collapsed: String = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if !collapsed.is_empty() {
            append_segment(&mut normalized, &collapsed);
        }
    }
    if normalized.is_empty() {
        return String::new();
    }

    let sentences = split_sentences(&normalized);
    let mut paragraphs = Vec::new();
    let mut current = String::new();

    for sentence in sentences {
        let trimmed = sentence.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !current.is_empty()
            && current.chars().count() + trimmed.chars().count() + 1 > ASR_PARA_MAX_CHARS
            && current.chars().count() >= ASR_PARA_TARGET_CHARS
        {
            paragraphs.push(std::mem::take(&mut current));
        }

        if trimmed.chars().count() > ASR_PARA_MAX_CHARS {
            if !current.is_empty() {
                paragraphs.push(std::mem::take(&mut current));
            }
            for piece in hard_wrap_text(trimmed, ASR_PARA_MAX_CHARS) {
                paragraphs.push(piece);
            }
            continue;
        }

        append_segment(&mut current, trimmed);
        if current.chars().count() >= ASR_PARA_TARGET_CHARS {
            paragraphs.push(std::mem::take(&mut current));
        }
    }

    if !current.trim().is_empty() {
        paragraphs.push(current.trim().to_string());
    }

    paragraphs.join("\n\n")
}

fn split_sentences(text: &str) -> Vec<String> {
    let mut sentences = Vec::new();
    let mut buf = String::new();
    let mut chars = text.chars().peekable();

    while let Some(ch) = chars.next() {
        buf.push(ch);
        let is_cjk_end = matches!(ch, '。' | '？' | '！');
        let is_ascii_end = matches!(ch, '.' | '?' | '!')
            && chars
                .peek()
                .is_none_or(|&next| next.is_whitespace() || is_closing_quote(next) || is_cjk(next));

        if is_cjk_end || is_ascii_end {
            while let Some(next) = chars.next_if(|&c| is_closing_quote(c)) {
                buf.push(next);
            }
            let s = buf.trim().to_string();
            if !s.is_empty() {
                sentences.push(s);
            }
            buf.clear();
        }
    }

    let tail = buf.trim().to_string();
    if !tail.is_empty() {
        sentences.push(tail);
    }
    sentences
}

fn hard_wrap_text(text: &str, max_chars: usize) -> Vec<String> {
    let mut parts = Vec::new();
    let mut rest = text.trim();
    while !rest.is_empty() {
        if rest.chars().count() <= max_chars {
            parts.push(rest.to_string());
            break;
        }
        let mut split_byte = rest.len();
        let mut last_ws_byte = None;
        for (idx, (bpos, ch)) in rest.char_indices().enumerate() {
            if idx >= max_chars {
                split_byte = bpos;
                break;
            }
            if ch.is_whitespace() && idx >= max_chars / 2 {
                last_ws_byte = Some(bpos);
            }
        }
        let cut = last_ws_byte.unwrap_or(split_byte);
        let head = rest[..cut].trim();
        if !head.is_empty() {
            parts.push(head.to_string());
        }
        rest = rest[cut..].trim();
    }
    parts
}

fn append_segment(buf: &mut String, seg: &str) {
    if seg.is_empty() {
        return;
    }
    if buf.is_empty() {
        buf.push_str(seg);
        return;
    }
    let last = buf.chars().next_back().unwrap_or(' ');
    let first = seg.chars().next().unwrap_or(' ');
    let both_cjk = is_cjk(last) && is_cjk(first);
    if !both_cjk && !last.is_whitespace() && !first.is_whitespace() {
        buf.push(' ');
    }
    buf.push_str(seg);
}

fn ends_with_sentence_punct(s: &str) -> bool {
    let trimmed = s.trim_end().trim_end_matches(is_closing_quote);
    trimmed
        .chars()
        .next_back()
        .is_some_and(|c| matches!(c, '.' | '?' | '!' | '。' | '？' | '！'))
}

fn is_closing_quote(c: char) -> bool {
    matches!(c, '"' | '\'' | ')' | ']' | '”' | '’' | '）' | '】')
}

fn is_cjk(c: char) -> bool {
    ('\u{4E00}'..='\u{9FFF}').contains(&c)
        || ('\u{3000}'..='\u{303F}').contains(&c)
        || ('\u{FF00}'..='\u{FFEF}').contains(&c)
}

pub(crate) fn build_default_vidcli(temp_dir: Option<PathBuf>) -> Result<VidCli, ConnectorError> {
    let mut builder = VidCli::builder().cookie_source(CookieSource::Cdp(CdpConfig::auto()));
    if let Some(dir) = temp_dir {
        builder = builder.temp_dir(dir);
    }
    builder.build().map_err(ConnectorError::from)
}

pub(crate) fn youtube_subtitle_options() -> SubtitleOptions {
    SubtitleOptions {
        languages: vec![
            "zh-Hans".to_string(),
            "zh-CN".to_string(),
            "zh".to_string(),
            "zh-Hant".to_string(),
            "en".to_string(),
            "en-US".to_string(),
            "en-GB".to_string(),
        ],
        include_auto_captions: true,
        prefer_manual: true,
        all_matching_tracks: false,
        fallback_any_language: true,
        save_format: None,
        output_dir: None,
    }
}

/// Prefetches free YouTube subtitles via `vidcli` (bounded concurrency 4) for RSS or search items.
/// Items with non-empty subtitles get formatted Markdown and `needs_full_text = false`;
/// items without subtitles, on fetch error, or beyond `max_inline` unconditionally get `needs_full_text = true`.
pub(crate) async fn enrich_youtube_items_with_subtitles(
    vidcli: &VidCli,
    items: &mut [RawFeedItem],
    max_inline: Option<usize>,
) {
    let mut targets: Vec<(usize, String)> = Vec::new();
    for (idx, item) in items.iter_mut().enumerate() {
        let is_yt = item.platform.eq_ignore_ascii_case("youtube")
            || crate::social::is_youtube_url(&item.url);
        if !is_yt {
            continue;
        }
        item.needs_full_text = true;
        if max_inline.is_none_or(|cap| targets.len() < cap) {
            targets.push((idx, item.url.clone()));
        }
    }
    if targets.is_empty() {
        return;
    }

    let sem = Arc::new(Semaphore::new(YOUTUBE_SUBTITLE_CONCURRENCY));
    let opts = youtube_subtitle_options();
    let mut join_set = JoinSet::new();

    for (idx, url) in targets {
        let permit = match sem.clone().acquire_owned().await {
            Ok(p) => p,
            Err(_) => break,
        };
        let cli = vidcli.clone();
        let sub_opts = opts.clone();
        join_set.spawn(async move {
            let _permit = permit;
            let res = cli.fetch_subtitles(&url, &sub_opts).await;
            (idx, url, res)
        });
    }

    while let Some(joined) = join_set.join_next().await {
        match joined {
            Ok((idx, url, Ok(tracks))) => {
                let formatted = tracks
                    .iter()
                    .find(|t| !t.cues.is_empty())
                    .map(|t| format_subtitle_cues_markdown(&t.cues))
                    .filter(|s| !s.trim().is_empty());
                if let Some(md) = formatted {
                    items[idx].content = md;
                    items[idx].needs_full_text = false;
                } else {
                    items[idx].needs_full_text = true;
                    tracing::debug!(url = %url, "YouTube video has no subtitles; keeping needs_full_text=true");
                }
            }
            Ok((idx, url, Err(err))) => {
                items[idx].needs_full_text = true;
                tracing::debug!(url = %url, error = %err, "YouTube subtitle prefetch failed; keeping needs_full_text=true");
            }
            Err(join_err) => {
                tracing::debug!(error = %join_err, "YouTube subtitle prefetch task join error");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::extract::State;
    use axum::http::{HeaderMap, StatusCode};
    use axum::routing::post;
    use axum::{Json, Router};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::net::TcpListener;

    /// Builds a synthetic valid MPEG-2 Layer III 16 kHz 32 kbps mono frame (144 bytes).
    fn make_mpeg2_16k_32k_frame(fill: u8) -> Vec<u8> {
        let mut frame = vec![fill; 144];
        frame[0] = 0xFF;
        frame[1] = 0xF3; // sync + MPEG2 (10) + Layer III (01) + no CRC (1)
        frame[2] = 0x48; // bitrate idx 4 (32 kbps) + sr idx 2 (16000 Hz) + pad 0
        frame[3] = 0xC0; // mono
        frame
    }

    #[test]
    fn test_split_mp3_on_frame_boundaries_never_cuts_mid_frame() {
        // 10-byte ID3v2 header + 14-byte tag payload (synchsafe size = 14)
        let mut buf = vec![b'I', b'D', b'3', 3, 0, 0, 0, 0, 0, 14];
        buf.extend_from_slice(&[0u8; 14]);
        let audio_start = buf.len();

        for i in 0..10u8 {
            buf.extend_from_slice(&make_mpeg2_16k_32k_frame(i + 1));
        }

        // Each frame is 144 bytes; max_chunk_bytes = 400 fits exactly 2 frames (288 bytes), never 3 (432).
        let chunks = split_mp3_on_frame_boundaries(&buf, 400, 6);
        assert_eq!(chunks.len(), 5);
        for chunk in &chunks {
            assert_eq!(chunk.len(), 288);
            assert_eq!(&chunk[0..4], &[0xFF, 0xF3, 0x48, 0xC0]);
            assert_eq!(&chunk[144..148], &[0xFF, 0xF3, 0x48, 0xC0]);
        }

        // Reassembling chunks matches exact post-ID3v2 audio bytes.
        let reassembled: Vec<u8> = chunks.iter().flat_map(|c| c.iter().copied()).collect();
        assert_eq!(reassembled, buf[audio_start..]);

        // Cap at max_chunks = 3.
        let capped = split_mp3_on_frame_boundaries(&buf, 400, 3);
        assert_eq!(capped.len(), 3);

        // Single-chunk passthrough when buffer fits inside max_chunk_bytes.
        let single = split_mp3_on_frame_boundaries(&buf, buf.len(), 6);
        assert_eq!(single.len(), 1);
        assert_eq!(single[0], buf.as_slice());
    }

    #[test]
    fn test_format_subtitle_cues_markdown_dedupes_rolling_lines_and_paragraphs() {
        let long_sentence = "This is a detailed explanation of pure Rust audio extraction and subtitle formatting that continues across cues until the soft paragraph limit is reached cleanly.".repeat(2);
        let cues = vec![
            SubtitleCue {
                start_ms: 0,
                end_ms: 1_500,
                text: "Hello <c>world</c> &amp; friends".into(),
            },
            SubtitleCue {
                start_ms: 1_500,
                end_ms: 3_000,
                text: "Hello world & friends\nWelcome to the talk.".into(),
            },
            // Silence gap >= 2500ms forces a new paragraph with **[00:06]**
            SubtitleCue {
                start_ms: 6_000,
                end_ms: 9_000,
                text: long_sentence.clone(),
            },
            // Next cue after soft-limit sentence end starts a new paragraph at >= 3600s (**[01:01:05]**)
            SubtitleCue {
                start_ms: 3_665_000,
                end_ms: 3_668_000,
                text: "Final concluding remark.".into(),
            },
        ];

        let md = format_subtitle_cues_markdown(&cues);
        let paras: Vec<&str> = md.split("\n\n").collect();
        assert_eq!(paras.len(), 3, "unexpected paragraphs:\n{md}");
        assert_eq!(
            paras[0],
            "**[00:00]** Hello world & friends Welcome to the talk."
        );
        assert!(paras[1].starts_with("**[00:06]** "));
        assert!(paras[1].contains(&long_sentence));
        assert_eq!(paras[2], "**[01:01:05]** Final concluding remark.");
    }

    #[tokio::test]
    async fn test_openrouter_transcriber_multi_chunk_mp3() {
        let counter = Arc::new(AtomicUsize::new(0));
        let app = Router::new()
            .route(
                "/v1/audio/transcriptions",
                post(
                    |State(counter): State<Arc<AtomicUsize>>,
                     headers: HeaderMap,
                     Json(body): Json<Value>| async move {
                        let auth = headers
                            .get("authorization")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("");
                        assert_eq!(auth, "Bearer test-asr-key");
                        assert_eq!(body["model"], DEFAULT_OPENROUTER_ASR_MODEL);
                        assert_eq!(body["input_audio"]["format"], "mp3");

                        let data_b64 = body["input_audio"]["data"].as_str().unwrap();
                        let decoded = base64::engine::general_purpose::STANDARD
                            .decode(data_b64)
                            .expect("valid base64");
                        assert_eq!(&decoded[0..4], &[0xFF, 0xF3, 0x48, 0xC0]);

                        let n = counter.fetch_add(1, Ordering::SeqCst) + 1;
                        (
                            StatusCode::OK,
                            Json(json!({ "text": format!("Chunk {n} transcribed cleanly.") })),
                        )
                    },
                ),
            )
            .with_state(Arc::clone(&counter));

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let mut mp3 = Vec::new();
        for i in 0..6u8 {
            mp3.extend_from_slice(&make_mpeg2_16k_32k_frame(i + 1));
        }

        let transcriber = OpenRouterTranscriber::new(OpenRouterAsrConfig {
            base_url: format!("http://{addr}/v1"),
            model: DEFAULT_OPENROUTER_ASR_MODEL.to_string(),
            api_key: Some("test-asr-key".to_string()),
        })
        .unwrap();

        // 6 frames * 144B = 864B; limit 300B per chunk -> 3 chunks of 2 frames (288B each).
        let text = transcriber
            .transcribe_mp3_bytes_with_limits(&mp3, 300, MAX_ASR_CHUNKS)
            .await
            .expect("multi-chunk transcription succeeds");

        server.abort();
        assert_eq!(counter.load(Ordering::SeqCst), 3);
        assert!(text.contains("Chunk 1 transcribed cleanly."));
        assert!(text.contains("Chunk 2 transcribed cleanly."));
        assert!(text.contains("Chunk 3 transcribed cleanly."));
    }

    #[test]
    fn test_is_loopback_url_trims_and_matches_loopback_hosts() {
        assert!(is_loopback_url("http://127.0.0.1:11434/v1"));
        assert!(is_loopback_url("  http://127.0.0.1:11434/v1  "));
        assert!(is_loopback_url("HTTP://LOCALHOST:8080/v1"));
        assert!(is_loopback_url("http://[::1]:8080/v1"));
        assert!(!is_loopback_url("https://example.com/v1"));
        assert!(!is_loopback_url("not-a-url"));
    }
}
