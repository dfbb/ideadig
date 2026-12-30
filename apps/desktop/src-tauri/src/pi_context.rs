//! Pi follow-up attached article context assembly, session title derivation, and evolution jobs.

use ideadig_core::{WikiEvolveJob, WikiSourcePayload, WikiTriggerKind};

use crate::commands::{PiConfirmEvolutionRequest, PiReferenceContext, PiReferenceKind};

const ATTACHED_FEED_PRIMARY_BODY_MAX_CHARS: usize = 9_000;
const ATTACHED_FEED_ORIGINAL_BODY_MAX_CHARS: usize = 4_000;
const ATTACHED_FEED_SUMMARY_MAX_CHARS: usize = 2_000;

fn truncate_with_notice(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    let mut chars = trimmed.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{prefix}\n...(已截断，原文更长)")
    } else {
        prefix
    }
}

pub fn build_attached_feed_context(row: &ideadig_core::FeedItemRow) -> String {
    let mut lines = Vec::new();
    lines.push(format!("article_id: {}", row.id));
    if let Some(zh_title) = row
        .translated_title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        lines.push(format!("translated_title: {zh_title}"));
    }
    if !row.title.trim().is_empty() {
        lines.push(format!("title: {}", row.title.trim()));
    }
    if !row.platform.trim().is_empty() {
        lines.push(format!("platform: {}", row.platform.trim()));
    }
    if let Some(author) = row
        .author
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        lines.push(format!("author: {author}"));
    }
    if let Some(published_at) = row
        .published_at
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        lines.push(format!("published_at: {published_at}"));
    }
    if !row.canonical_url.trim().is_empty() {
        lines.push(format!("canonical_url: {}", row.canonical_url.trim()));
    }
    if let Some(summary) = row
        .summary_md
        .as_deref()
        .or(row.summary_one_liner.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        lines.push(format!(
            "\n[文章摘要]\n{}",
            truncate_with_notice(summary, ATTACHED_FEED_SUMMARY_MAX_CHARS)
        ));
    }
    if let Some(reason) = row
        .recommend_reason
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        lines.push(format!("\n[推荐理由]\n{reason}"));
    }

    let translated = row
        .translated_text
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let raw = row.raw_text.trim();

    match (translated, !raw.is_empty()) {
        (Some(zh), true) => {
            lines.push(format!(
                "\n[文章正文（中文译文）]\n{}",
                truncate_with_notice(zh, ATTACHED_FEED_PRIMARY_BODY_MAX_CHARS)
            ));
            if raw != zh {
                lines.push(format!(
                    "\n[原文摘录]\n{}",
                    truncate_with_notice(raw, ATTACHED_FEED_ORIGINAL_BODY_MAX_CHARS)
                ));
            }
        }
        (Some(zh), false) => {
            lines.push(format!(
                "\n[文章正文]\n{}",
                truncate_with_notice(zh, ATTACHED_FEED_PRIMARY_BODY_MAX_CHARS)
            ));
        }
        (None, true) => {
            lines.push(format!(
                "\n[文章正文]\n{}",
                truncate_with_notice(raw, ATTACHED_FEED_PRIMARY_BODY_MAX_CHARS + ATTACHED_FEED_ORIGINAL_BODY_MAX_CHARS)
            ));
        }
        (None, false) => {}
    }

    lines.join("\n")
}

pub fn derive_pi_session_title(
    existing_title: Option<&str>,
    message: &str,
    references: &[PiReferenceContext],
) -> String {
    if let Some(existing) = existing_title
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return existing.to_owned();
    }
    if let Some(feed_ref) = references
        .iter()
        .find(|r| r.kind == PiReferenceKind::Feed && !r.title.trim().is_empty())
    {
        return format!("追问：{}", feed_ref.title.trim())
            .chars()
            .take(36)
            .collect();
    }
    let msg_title: String = message.trim().chars().take(36).collect();
    if msg_title.is_empty() {
        "新对话".to_owned()
    } else {
        msg_title
    }
}

/// Maximum wall-clock duration allowed for an interactive `pi_confirm_evolution` call
/// before cancelling the in-flight LLM evolution and returning an actionable timeout error.
pub const PI_CONFIRM_EVOLUTION_TIMEOUT_SECS: u64 = 90;

/// Builds the `WikiEvolveJob` for `pi_confirm_evolution`, preserving full follow-up context
/// and deriving a meaningful topic `hint_query` instead of querying the opaque session ID.
pub fn build_pi_confirm_evolution_job(
    req: &PiConfirmEvolutionRequest,
    proposal: Option<crate::backend_impl::PendingEvolutionProposal>,
    session_title: Option<&str>,
    attached_feed_title: Option<&str>,
) -> WikiEvolveJob {
    let note_clean: String = req.summary_note.trim().chars().take(6_000).collect();
    let topic_label = attached_feed_title
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            session_title
                .map(str::trim)
                .map(|s| {
                    s.strip_prefix("追问：")
                        .or_else(|| s.strip_prefix("追问:"))
                        .unwrap_or(s)
                        .trim()
                })
                .filter(|s| !s.is_empty() && !s.starts_with("Pi 对话"))
        });

    let (title, content, hint_query) = if let Some(prop) = proposal {
        (
            prop.title.unwrap_or_else(|| prop.target_slug.clone()),
            format!(
                "目标页: {}\n层级: {}\n摘要: {}\n\n{}\n\n用户确认说明: {}",
                prop.target_slug, prop.layer, prop.summary, prop.content_markdown, note_clean
            ),
            Some(prop.target_slug),
        )
    } else {
        let title = match topic_label {
            Some(t) => format!("追问沉淀：{t}"),
            None => format!("Pi 对话沉淀 ({})", req.session_id),
        };
        let note_first_line = note_clean
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or("");
        let query_str: String = match (topic_label, note_first_line.is_empty()) {
            (Some(t), false) => format!("{t} {note_first_line}"),
            (Some(t), true) => t.to_owned(),
            (None, false) => note_first_line.to_owned(),
            (None, true) => String::new(),
        }
        .chars()
        .take(160)
        .collect();
        let hint_query = if query_str.trim().is_empty() {
            None
        } else {
            Some(query_str)
        };
        let content = match topic_label {
            Some(t) => format!("讨论主题/当前文章：{t}\n\n{note_clean}"),
            None => note_clean.clone(),
        };
        (title, content, hint_query)
    };

    let note_brief: String = note_clean.chars().take(240).collect();
    let user_note = if req.source_refs.is_empty() {
        Some(note_brief)
    } else {
        Some(format!(
            "{note_brief} (refs: {})",
            req.source_refs.join(", ")
        ))
    };

    WikiEvolveJob {
        trigger_kind: WikiTriggerKind::PiChatConfirmed,
        source: WikiSourcePayload {
            source_id: format!("pi_session_{}", req.session_id),
            kind: "pi_chat".to_owned(),
            title,
            locator: format!("session://{}", req.session_id),
            author: Some("user".to_owned()),
            content,
            user_note,
        },
        hint_query,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ideadig_core::FeedItemRow;

    fn sample_feed_row() -> FeedItemRow {
        FeedItemRow {
            id: "art-1".to_owned(),
            source_id: None,
            external_id: "ext-1".to_owned(),
            canonical_url: "https://example.org/post".to_owned(),
            cluster_id: None,
            title: "Original English Title".to_owned(),
            author: Some("Alice".to_owned()),
            platform: "rss".to_owned(),
            published_at: Some("2026-12-30".to_owned()),
            fetched_at: "2026-12-30T00:00:00Z".to_owned(),
            raw_text: "Original English body.".to_owned(),
            full_text_fetched: true,
            summary_md: Some("Concise summary".to_owned()),
            recommend_reason: Some("High info gain".to_owned()),
            methodology_notes_json: None,
            score_info_gain: Some(0.9),
            matched_node: None,
            rank_score: 0.9,
            is_bookmark: false,
            read_state: "unread".to_owned(),
            is_recommended: true,
            feed_date: Some("2026-12-30".to_owned()),
            translated_title: Some("中文译题".to_owned()),
            translated_text: Some("中文正文内容。".to_owned()),
            widget_clicked: false,
            profile_id: None,
            profile_score: None,
            profile_reason: None,
            tags_json: None,
            enrichment_blocks_json: None,
            summary_one_liner: None,
        }
    }

    #[test]
    fn truncate_with_notice_appends_marker_only_when_exceeding_limit() {
        assert_eq!(truncate_with_notice("abcdef", 6), "abcdef");
        assert_eq!(truncate_with_notice("abcdefg", 6), "abcdef\n...(已截断，原文更长)");
    }

    #[test]
    fn build_attached_feed_context_prefers_translated_body_with_original_excerpt() {
        let ctx = build_attached_feed_context(&sample_feed_row());
        assert!(ctx.contains("translated_title: 中文译题"));
        assert!(ctx.contains("[文章正文（中文译文）]\n中文正文内容。"));
        assert!(ctx.contains("[原文摘录]\nOriginal English body."));
    }

    #[test]
    fn derive_pi_session_title_handles_existing_feed_ref_and_empty_message() {
        assert_eq!(derive_pi_session_title(Some("  已有标题  "), "ignored", &[]), "已有标题");
        let refs = vec![PiReferenceContext {
            kind: PiReferenceKind::Feed,
            id: "art-1".to_owned(),
            title: "深度模块".to_owned(),
        }];
        assert_eq!(derive_pi_session_title(None, "怎么看？", &refs), "追问：深度模块");
        assert_eq!(derive_pi_session_title(None, "   ", &[]), "新对话");
    }

    #[test]
    fn build_pi_confirm_evolution_job_strips_followup_prefix_for_fallback_topic() {
        let req = PiConfirmEvolutionRequest {
            session_id: "sess-9".to_owned(),
            turn_id: None,
            summary_note: "模块边界需要保持深接口。".to_owned(),
            source_refs: vec!["ref-1".to_owned()],
        };
        let job = build_pi_confirm_evolution_job(&req, None, Some("追问：系统架构"), None);
        assert_eq!(job.trigger_kind, WikiTriggerKind::PiChatConfirmed);
        assert_eq!(job.source.title, "追问沉淀：系统架构");
        assert_eq!(job.hint_query.as_deref(), Some("系统架构 模块边界需要保持深接口。"));
        assert!(job.source.user_note.as_deref().unwrap_or("").contains("refs: ref-1"));
    }
}
