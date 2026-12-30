//! Full-text hydration for Weibo, Zhihu, Twitter/X articles/threads, and YouTube transcripts/ASR.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Map, Value, json};
use url::Url;
use vidcli::{
    AsrAudioPolicy, AsrRequest, AudioCodec, AudioContainer, AudioFormatSpec, AudioRequest,
};
use webcli::{ContentDetail, ContentKind, ReadTarget, WebCliError};

use super::search::is_youtube_url;
use super::{
    SocialConnector, append_missing_images, extract_rows, extract_string_list, labeled_images,
    looks_like_html_markup, normalize_platform, value_as_string,
};
use crate::error::ConnectorError;
use crate::media::{
    format_twitter_tweet_markdown, infer_platform_from_url, zhihu_html_to_markdown,
};
use crate::video::{
    AudioTranscriber, OpenRouterAsrConfig, OpenRouterTranscriber, format_subtitle_cues_markdown,
    youtube_subtitle_options,
};

static YT_ASR_TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempFileCleanupGuard(PathBuf);

impl TempFileCleanupGuard {
    fn new(path: PathBuf) -> Self {
        Self(path)
    }
}

impl Drop for TempFileCleanupGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

pub(super) fn reset_vidcli_temp_dir(dir: &Path) {
    let _ = std::fs::remove_dir_all(dir);
    let _ = std::fs::create_dir_all(dir);
}


impl SocialConnector {

    pub async fn hydrate_full_text(
        &self,
        url: &str,
        platform: &str,
    ) -> Result<String, ConnectorError> {
        let normalized = {
            let p = normalize_platform(platform);
            if p.is_empty() {
                infer_platform_from_url(url).unwrap_or_default().to_string()
            } else {
                p
            }
        };

        if normalized == "youtube" || is_youtube_url(url) {
            return self.hydrate_youtube_text(url).await;
        }

        if normalized == "arxiv" || crate::arxiv::is_arxiv_url(url) {
            return Ok(
                crate::arxiv::fetch_arxiv_html_markdown_with_mode(&self.http, url, true)
                    .await?
                    .unwrap_or_default(),
            );
        }

        let detail = self
            .webcli
            .read(ReadTarget::Url {
                url: url.to_string(),
                profile: None,
            })
            .await?;

        match normalized.as_str() {
            "twitter" => self.hydrate_twitter_detail(url, &detail).await,
            "zhihu" => self.hydrate_zhihu_detail(&detail).await,
            "weibo" => self.hydrate_weibo_detail(&detail).await,
            _ => {
                if !detail.markdown.trim().is_empty() {
                    Ok(detail.markdown)
                } else {
                    Ok(crate::media::format_paragraphs_with_hard_breaks(
                        &detail.plain_text,
                    ))
                }
            }
        }
    }

    async fn hydrate_weibo_detail(&self, detail: &ContentDetail) -> Result<String, ConnectorError> {
        let base = if !detail.markdown.trim().is_empty() {
            detail.markdown.clone()
        } else {
            detail.plain_text.clone()
        };
        let extra = labeled_images(&detail.media);
        Ok(self.localize_markdown(&base, &extra, "weibo").await)
    }

    async fn hydrate_zhihu_detail(&self, detail: &ContentDetail) -> Result<String, ConnectorError> {
        let (markdown, extra_urls) = match detail.source_kind {
            ContentKind::Question => {
                if let Some(rows) = detail.raw.as_array() {
                    let mut parts = Vec::new();
                    for row in rows {
                        let Some(obj) = row.as_object() else {
                            continue;
                        };
                        let author = value_as_string(obj.get("author")).unwrap_or_default();
                        let raw_body = value_as_string(obj.get("html"))
                            .filter(|s| !s.trim().is_empty())
                            .or_else(|| value_as_string(obj.get("content")))
                            .unwrap_or_default();
                        let mut body = zhihu_html_to_markdown(&raw_body);
                        let row_imgs = extract_string_list(obj.get("images"));
                        append_missing_images(&mut body, &row_imgs);
                        if !author.is_empty() && !body.is_empty() {
                            parts.push(format!("### {author}\n\n{body}"));
                        } else if !body.is_empty() {
                            parts.push(body);
                        }
                    }
                    let joined = parts.join("\n\n---\n\n");
                    if !joined.is_empty() {
                        (joined, Vec::new())
                    } else {
                        (detail.markdown.clone(), detail.media.clone())
                    }
                } else {
                    (detail.markdown.clone(), detail.media.clone())
                }
            }
            ContentKind::Answer => {
                let first_obj = detail
                    .raw
                    .as_object()
                    .or_else(|| detail.raw.as_array().and_then(|a| a.first()).and_then(Value::as_object));
                if let Some(obj) = first_obj {
                    let raw_body = value_as_string(obj.get("html"))
                        .filter(|s| !s.trim().is_empty())
                        .or_else(|| value_as_string(obj.get("content")))
                        .unwrap_or_default();
                    let body = if !raw_body.trim().is_empty() {
                        zhihu_html_to_markdown(&raw_body)
                    } else if !detail.markdown.trim().is_empty() {
                        detail.markdown.clone()
                    } else {
                        detail.plain_text.clone()
                    };
                    let mut imgs = extract_string_list(obj.get("images"));
                    for m in &detail.media {
                        if !imgs.contains(m) {
                            imgs.push(m.clone());
                        }
                    }
                    (body, imgs)
                } else {
                    (detail.markdown.clone(), detail.media.clone())
                }
            }
            _ => {
                let raw_html = detail.raw.as_object().and_then(|obj| {
                    value_as_string(obj.get("html"))
                        .or_else(|| value_as_string(obj.get("raw_html")))
                        .or_else(|| value_as_string(obj.get("body_html")))
                });
                let body = if !detail.markdown.trim().is_empty() {
                    if looks_like_html_markup(&detail.markdown) {
                        zhihu_html_to_markdown(&detail.markdown)
                    } else {
                        detail.markdown.clone()
                    }
                } else if let Some(html) = raw_html {
                    zhihu_html_to_markdown(&html)
                } else {
                    zhihu_html_to_markdown(&detail.plain_text)
                };
                (body, detail.media.clone())
            }
        };

        let extra = labeled_images(&extra_urls);
        Ok(self.localize_markdown(&markdown, &extra, "zhihu").await)
    }

    async fn hydrate_twitter_detail(
        &self,
        url: &str,
        detail: &ContentDetail,
    ) -> Result<String, ConnectorError> {
        // Direct X Article read (`/i/article/...`)
        if detail.source_kind == ContentKind::Article {
            let mut body = if !detail.markdown.trim().is_empty() {
                detail.markdown.clone()
            } else {
                detail.plain_text.clone()
            };
            if let Some(title) = detail.title.as_deref().map(str::trim).filter(|t| !t.is_empty())
                && !body.starts_with('#')
            {
                body = format!("# {title}\n\n{body}");
            }
            let extra = labeled_images(&detail.media);
            return Ok(self.localize_markdown(&body, &extra, "twitter").await);
        }

        // Tweet status URL -> `twitter/thread` returned array of tweets in `detail.raw`
        let rows: Vec<&Map<String, Value>> = detail
            .raw
            .as_array()
            .map(|arr| arr.iter().filter_map(Value::as_object).collect())
            .unwrap_or_default();

        if !rows.is_empty() {
            let focal_id = extract_twitter_status_id(url);
            let focal_idx = focal_id
                .as_deref()
                .and_then(|fid| {
                    rows.iter()
                        .position(|r| value_as_string(r.get("id")).as_deref() == Some(fid))
                })
                .unwrap_or(0);
            let focal = rows[focal_idx];

            // Upgrade to `twitter/article` when the tweet carries an X Article
            if tweet_looks_like_x_article(focal)
                && let Ok(art_res) = self
                    .webcli
                    .call("twitter", "article", json!({ "tweet-id": url }))
                    .await
                && let Some(article_md) = extract_twitter_article_markdown(&art_res.data)
            {
                return Ok(self.localize_markdown(&article_md, &[], "twitter").await);
            }

            // Stitch same-author self-reply thread (`\n\n---\n\n`)
            let thread_tweets = select_same_author_thread(&rows, focal_idx);
            let formatted_parts: Vec<String> = thread_tweets
                .into_iter()
                .map(format_twitter_tweet_markdown)
                .filter(|s| !s.trim().is_empty())
                .collect();
            if !formatted_parts.is_empty() {
                let stitched = formatted_parts.join("\n\n---\n\n");
                return Ok(self.localize_markdown(&stitched, &[], "twitter").await);
            }
        }

        let fallback = if !detail.markdown.trim().is_empty() {
            detail.markdown.clone()
        } else {
            detail.plain_text.clone()
        };
        let extra = labeled_images(&detail.media);
        Ok(self.localize_markdown(&fallback, &extra, "twitter").await)
    }

    pub(super) async fn hydrate_youtube_text(&self, url: &str) -> Result<String, ConnectorError> {
        let seq = YT_ASR_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let _ = std::fs::create_dir_all(&self.vidcli_temp_dir);
        let tmp_mp3_path =
            self.vidcli_temp_dir
                .join(format!("yt_asr_{}_{}.mp3", std::process::id(), seq));
        let _cleanup_guard = TempFileCleanupGuard::new(tmp_mp3_path.clone());

        let req = AsrRequest {
            audio: AudioRequest {
                output_dir: self.vidcli_temp_dir.clone(),
                output_path: Some(tmp_mp3_path),
                format: AudioFormatSpec::Custom {
                    codec: AudioCodec::Mp3,
                    container: AudioContainer::Mp3,
                    sample_rate: Some(16_000),
                    channels: Some(1),
                    bitrate_kbps: Some(32),
                },
                item_index: None,
                overwrite: true,
                on_progress: None,
                on_event: None,
            },
            subtitles: youtube_subtitle_options(),
            audio_policy: AsrAudioPolicy::SkipIfSubtitlesFound,
        };

        match self.vidcli.fetch_for_asr(url, &req).await {
            Ok(bundle) => {
                if let Some(md) = bundle
                    .subtitles
                    .iter()
                    .find(|t| !t.cues.is_empty())
                    .map(|t| format_subtitle_cues_markdown(&t.cues))
                    .filter(|s| !s.trim().is_empty())
                {
                    return Ok(md);
                }

                if let Some(audio) = bundle.audio {
                    let _audio_guard = TempFileCleanupGuard::new(audio.path.clone());
                    let ext_cfg = self.asr_config().filter(|c| {
                        c.api_key
                            .as_deref()
                            .map(str::trim)
                            .is_some_and(|k| !k.is_empty())
                    });
                    let local_cfg = self.local_asr_config().filter(|c| {
                        !c.base_url.trim().is_empty() && !c.model.trim().is_empty()
                    });
                    let base_cfg = match (ext_cfg, local_cfg.as_ref()) {
                        (Some(ext), _) => ext,
                        (None, Some(local)) => OpenRouterAsrConfig {
                            base_url: local.base_url.clone(),
                            model: local.model.clone(),
                            api_key: None,
                        },
                        (None, None) => {
                            tracing::warn!(
                                url,
                                "YouTube video has no subtitles and neither local nor external ASR is configured"
                            );
                            return Err(ConnectorError::InvalidInput(
                                "该 YouTube 视频无现成字幕，请先在「设置 -> 模型设置」配置本地或外部 ASR 服务"
                                    .to_string(),
                            ));
                        }
                    };
                    let transcriber =
                        OpenRouterTranscriber::new(base_cfg)?.with_local_primary(local_cfg);
                    return transcriber.transcribe(&audio.path).await;
                }

                self.hydrate_youtube_via_webcli(url).await
            }
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    url,
                    "vidcli fetch_for_asr failed; falling back to WebCLI youtube/transcript"
                );
                self.hydrate_youtube_via_webcli(url).await
            }
        }
    }

    async fn hydrate_youtube_via_webcli(&self, url: &str) -> Result<String, ConnectorError> {
        match self
            .webcli
            .call(
                "youtube",
                "transcript",
                json!({ "url": url, "mode": "grouped" }),
            )
            .await
        {
            Ok(res) => {
                let transcript = extract_youtube_transcript_text(&res.data);
                if !transcript.trim().is_empty() {
                    return Ok(transcript);
                }
                Err(ConnectorError::Other(
                    "未能获取该 YouTube 视频的字幕或音频转写内容".to_string(),
                ))
            }
            Err(WebCliError::EmptyResult { .. }) => Err(ConnectorError::Other(
                "未能获取该 YouTube 视频的字幕或音频转写内容".to_string(),
            )),
            Err(err) => Err(err.into()),
        }
    }
}

pub(super) fn extract_twitter_status_id(url: &str) -> Option<String> {
    let parsed = Url::parse(url).ok()?;
    let segs: Vec<&str> = parsed.path_segments()?.collect();
    for window in segs.windows(2) {
        if window[0] == "status" && window[1].chars().all(|c| c.is_ascii_digit()) && !window[1].is_empty() {
            return Some(window[1].to_string());
        }
    }
    None
}

fn tweet_looks_like_x_article(tweet: &Map<String, Value>) -> bool {
    if tweet
        .get("has_article")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return true;
    }
    if tweet.get("article_preview").is_some_and(Value::is_object) {
        return true;
    }
    if let Some(card_url) = tweet
        .get("card")
        .and_then(Value::as_object)
        .and_then(|c| c.get("url"))
        .and_then(Value::as_str)
        && card_url.contains("/i/article/")
    {
        return true;
    }
    if let Some(text) = tweet.get("text").and_then(Value::as_str) {
        let trimmed = text.trim();
        if trimmed.contains("/i/article/") {
            return true;
        }
        // Tweets wrapping an X Article often have only a bare `https://t.co/...` URL in legacy full_text
        if trimmed.starts_with("https://t.co/")
            && !trimmed.contains(char::is_whitespace)
            && !tweet
                .get("has_media")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            && tweet.get("quoted_tweet").is_none_or(Value::is_null)
        {
            return true;
        }
    }
    false
}

pub(super) fn extract_twitter_article_markdown(data: &Value) -> Option<String> {
    let obj = data
        .as_object()
        .or_else(|| data.as_array().and_then(|arr| arr.first()).and_then(Value::as_object))?;
    let content = value_as_string(obj.get("content"))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())?;
    let title = value_as_string(obj.get("title"))
        .map(|s| s.trim().to_string())
        .filter(|t| !t.is_empty() && t != "(Untitled)" && t != "(Note Tweet)");
    if let Some(t) = title
        && !content.starts_with('#')
    {
        Some(format!("# {t}\n\n{content}"))
    } else {
        Some(content)
    }
}

fn select_same_author_thread<'a>(
    rows: &[&'a Map<String, Value>],
    focal_idx: usize,
) -> Vec<&'a Map<String, Value>> {
    let focal = rows[focal_idx];
    let focal_author = value_as_string(focal.get("author"))
        .unwrap_or_default()
        .to_ascii_lowercase();
    if focal_author.is_empty() {
        return vec![focal];
    }

    // Walk backward to include earlier self-thread ancestors if present in the conversation
    let mut ancestors: Vec<&'a Map<String, Value>> = Vec::new();
    let mut cursor = focal;
    let mut visited_ids: HashSet<String> = HashSet::new();
    if let Some(id) = value_as_string(focal.get("id")) {
        visited_ids.insert(id);
    }
    while let Some(parent_id) = value_as_string(cursor.get("in_reply_to")) {
        let Some(parent) = rows.iter().copied().find(|r| {
            value_as_string(r.get("id")).as_deref() == Some(parent_id.as_str())
                && value_as_string(r.get("author"))
                    .unwrap_or_default()
                    .eq_ignore_ascii_case(&focal_author)
        }) else {
            break;
        };
        if !visited_ids.insert(parent_id) {
            break;
        }
        ancestors.push(parent);
        cursor = parent;
    }
    ancestors.reverse();

    let mut chain = ancestors;
    chain.push(focal);

    let mut chain_ids: HashSet<String> = chain
        .iter()
        .filter_map(|r| value_as_string(r.get("id")))
        .collect();

    // Walk forward through subsequent tweets in the thread for self-replies by the same author
    for &row in &rows[focal_idx + 1..] {
        let author = value_as_string(row.get("author")).unwrap_or_default();
        if !author.eq_ignore_ascii_case(&focal_author) {
            continue;
        }
        let row_id = value_as_string(row.get("id"));
        if row_id.as_ref().is_some_and(|id| chain_ids.contains(id)) {
            continue;
        }
        let reply_to = value_as_string(row.get("in_reply_to"));
        let continues_chain = match reply_to.as_deref() {
            Some(parent) => chain_ids.contains(parent),
            None => true,
        };
        if continues_chain {
            chain.push(row);
            if let Some(id) = row_id {
                chain_ids.insert(id);
            }
        }
    }

    chain
}

fn extract_youtube_transcript_text(data: &Value) -> String {
    let rows = extract_rows(data);
    let mut lines = Vec::new();
    for row in rows {
        if let Some(chapter) = value_as_string(row.get("chapter")).filter(|s| !s.trim().is_empty())
        {
            lines.push(format!("## {chapter}"));
        }
        if let Some(text) = value_as_string(row.get("text")).filter(|s| !s.trim().is_empty()) {
            lines.push(text);
        }
    }
    lines.join("\n")
}
