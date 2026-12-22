use crate::config::SubtitleCue;
use crate::error::{Result, VidCliError};
use crate::subtitle::normalize::strip_tags;
use serde_json::Value;

/// Parse subtitle content from WebVTT, SRT, ASS/SSA, YouTube `json3`, Bilibili JSON,
/// or Douyin `creator_caption` JSON into normalized [`SubtitleCue`] entries.
pub fn parse_subtitle_content(content: &str, ext_hint: Option<&str>) -> Result<Vec<SubtitleCue>> {
    let content = content.strip_prefix('\u{feff}').unwrap_or(content);
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }

    let ext = ext_hint.map(|e| e.trim().trim_start_matches('.').to_ascii_lowercase());

    if trimmed.starts_with('{') || matches!(ext.as_deref(), Some("json3" | "json")) {
        return parse_json_subtitle(trimmed);
    }

    if is_ass(trimmed, ext.as_deref()) {
        return Ok(parse_ass(content));
    }

    Ok(parse_vtt_or_srt(content))
}

fn is_ass(trimmed: &str, ext: Option<&str>) -> bool {
    matches!(ext, Some("ass" | "ssa"))
        || trimmed.contains("[Script Info]")
        || trimmed.contains("[Events]")
        || trimmed.lines().any(|l| l.trim_start().starts_with("Dialogue:"))
}

fn parse_vtt_or_srt(content: &str) -> Vec<SubtitleCue> {
    rff_subtitle::parse_cues(content)
        .into_iter()
        .filter_map(|c| {
            if c.start_ms < 0 || c.end_ms < c.start_ms {
                return None;
            }
            let text = strip_tags(&c.text);
            if text.is_empty() {
                return None;
            }
            Some(SubtitleCue {
                start_ms: c.start_ms as u64,
                end_ms: c.end_ms as u64,
                text,
            })
        })
        .collect()
}

fn parse_ass(content: &str) -> Vec<SubtitleCue> {
    let normalized = content.replace("\r\n", "\n").replace('\r', "\n");
    let mut cues = Vec::new();
    for line in normalized.lines() {
        let Some(payload) = line.trim_start().strip_prefix("Dialogue:") else {
            continue;
        };
        let parts: Vec<&str> = payload.trim_start().splitn(10, ',').collect();
        if parts.len() < 10 {
            continue;
        }
        let Some(start) = rff_subtitle::parse_ass_timestamp(parts[1]) else {
            continue;
        };
        let Some(end) = rff_subtitle::parse_ass_timestamp(parts[2]) else {
            continue;
        };
        if start < 0 || end < start {
            continue;
        }
        let text = strip_tags(&rff_subtitle::clean_ass_text(parts[9]));
        if !text.is_empty() {
            cues.push(SubtitleCue {
                start_ms: start as u64,
                end_ms: end as u64,
                text,
            });
        }
    }
    cues
}

fn parse_json_subtitle(trimmed: &str) -> Result<Vec<SubtitleCue>> {
    let v: Value = serde_json::from_str(trimmed)
        .map_err(|e| VidCliError::Subtitle(format!("invalid JSON subtitle: {e}")))?;

    if let Some(events) = v.get("events").and_then(Value::as_array) {
        return Ok(parse_youtube_json3(events));
    }
    if let Some(body) = v.get("body").and_then(Value::as_array) {
        return Ok(parse_bilibili_json(body));
    }
    if let Some(utterances) = v.get("utterances").and_then(Value::as_array) {
        return Ok(parse_douyin_caption_json(utterances));
    }

    Err(VidCliError::Subtitle(
        "unrecognized JSON subtitle schema (expected events, body, or utterances)".into(),
    ))
}

fn json_u64(v: &Value) -> Option<u64> {
    v.as_u64()
        .or_else(|| v.as_i64().filter(|&n| n >= 0).map(|n| n as u64))
        .or_else(|| {
            v.as_f64()
                .filter(|f| f.is_finite() && *f >= 0.0)
                .map(|f| f.round() as u64)
        })
}

fn parse_youtube_json3(events: &[Value]) -> Vec<SubtitleCue> {
    let mut cues = Vec::new();
    for ev in events {
        let Some(start_ms) = ev.get("tStartMs").and_then(json_u64) else {
            continue;
        };
        let dur_ms = ev.get("dDurationMs").and_then(json_u64).unwrap_or(0);
        let Some(segs) = ev.get("segs").and_then(Value::as_array) else {
            continue;
        };
        let mut raw = String::new();
        for seg in segs {
            if let Some(s) = seg.get("utf8").and_then(Value::as_str) {
                raw.push_str(s);
            }
        }
        let text = strip_tags(&raw);
        if text.is_empty() {
            continue;
        }
        cues.push(SubtitleCue {
            start_ms,
            end_ms: start_ms.saturating_add(dur_ms),
            text,
        });
    }
    cues
}

fn parse_bilibili_json(body: &[Value]) -> Vec<SubtitleCue> {
    let mut cues = Vec::new();
    for item in body {
        let Some(from) = item.get("from").and_then(Value::as_f64) else {
            continue;
        };
        let Some(to) = item.get("to").and_then(Value::as_f64) else {
            continue;
        };
        if !from.is_finite() || !to.is_finite() || from < 0.0 || to < 0.0 || from > to {
            continue;
        }
        let Some(content) = item.get("content").and_then(Value::as_str) else {
            continue;
        };
        let text = strip_tags(content);
        if text.is_empty() {
            continue;
        }
        cues.push(SubtitleCue {
            start_ms: (from * 1000.0).round() as u64,
            end_ms: (to * 1000.0).round() as u64,
            text,
        });
    }
    cues
}

fn parse_douyin_caption_json(utterances: &[Value]) -> Vec<SubtitleCue> {
    let mut cues = Vec::new();
    for u in utterances {
        let Some(start_ms) = u.get("start_time").and_then(json_u64) else {
            continue;
        };
        let Some(end_ms) = u.get("end_time").and_then(json_u64) else {
            continue;
        };
        if start_ms > end_ms {
            continue;
        }
        let Some(raw) = u.get("text").and_then(Value::as_str) else {
            continue;
        };
        let text = strip_tags(raw);
        if text.is_empty() {
            continue;
        }
        cues.push(SubtitleCue {
            start_ms,
            end_ms,
            text,
        });
    }
    cues
}
