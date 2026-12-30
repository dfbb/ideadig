//! Single-item translation and background content translation queue control commands.

use std::sync::Arc;

use ideadig_core::{TranslatableKind, is_translatable_source};
use tauri::State;
use tracing::warn;

use super::dto::{
    ContentTranslationActionResult, TranslateItemRequest, TranslateItemResult,
};
use crate::state::AppState;

pub async fn translate_feed_item(
    state: &Arc<AppState>,
    req: TranslateItemRequest,
) -> Result<TranslateItemResult, String> {
    let db = state.db();
    let item = db
        .get_feed_item(&req.item_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("Feed item '{}' not found", req.item_id))?;

    let kind = is_translatable_source(&item.platform, &item.canonical_url)
        .unwrap_or(TranslatableKind::General);

    let mut full_text = item.raw_text.clone();
    let mut full_text_fetched = item.full_text_fetched;

    if !full_text_fetched {
        match kind {
            TranslatableKind::Youtube => {
                let fetched = state
                    .social()
                    .hydrate_full_text(&item.canonical_url, &item.platform)
                    .await
                    .map_err(|e| e.to_string())?;
                if fetched.trim().is_empty() {
                    return Err("未能获取该 YouTube 视频的字幕或音频转写内容".to_owned());
                }
                db.update_feed_item_full_text(&item.id, &fetched)
                    .map_err(|e| e.to_string())?;
                full_text = fetched;
                full_text_fetched = true;
            }
            TranslatableKind::Twitter | TranslatableKind::Arxiv | TranslatableKind::General => {
                match state
                    .social()
                    .hydrate_full_text(&item.canonical_url, &item.platform)
                    .await
                {
                    Ok(fetched)
                        if !fetched.trim().is_empty()
                            && (full_text.trim().is_empty()
                                || fetched.len() > full_text.len()) =>
                    {
                        db.update_feed_item_full_text(&item.id, &fetched)
                            .map_err(|e| e.to_string())?;
                        full_text = fetched;
                        full_text_fetched = true;
                    }
                    Ok(_) => {
                        if full_text.trim().is_empty() {
                            return Err("未能抓取到正文内容，无法翻译".to_owned());
                        }
                    }
                    Err(err) => {
                        if full_text.trim().is_empty() {
                            return Err(err.to_string());
                        }
                        warn!(
                            item_id = %item.id,
                            "best-effort hydrate before translate failed, falling back to existing raw_text: {err}"
                        );
                    }
                }
            }
        }
    }

    let translator = state.content_translator().map_err(|e| e.to_string())?;
    let translated = translator
        .translate_item(kind, &item.title, &full_text)
        .await
        .map_err(|e| e.to_string())?;

    let updated = db
        .update_feed_item_translation(
            &item.id,
            &full_text,
            translated.translated_title.as_deref(),
            &translated.translated_text,
        )
        .map_err(|e| e.to_string())?;
    if !updated {
        return Err("条目正文在翻译期间已更新，请重新点击翻译".to_owned());
    }

    Ok(TranslateItemResult {
        item_id: item.id,
        translated_title: translated.translated_title,
        translated_text: translated.translated_text,
        full_text,
        full_text_fetched,
    })
}

// 53. translate_item
#[tauri::command(rename_all = "snake_case")]
pub async fn translate_item(
    req: TranslateItemRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<TranslateItemResult, String> {
    translate_feed_item(state.inner(), req).await
}

/// Manually clears pause/backoff/failure skips, rescans all four tiers, and starts translation.
pub async fn run_trigger_content_translation(
    state: &Arc<AppState>,
) -> Result<ContentTranslationActionResult, String> {
    let res = state.task_coordinator()
        .submit_translation(crate::task_coordinator::TranslationTrigger::Manual)
        .await?;
    let locale = crate::i18n::active_locale();
    let message = if res.pending > 0 {
        let count = res.pending.to_string();
        crate::i18n::tr_args(locale, "shell.translation.started", &[("count", &count)])
    } else {
        crate::i18n::tr(locale, "shell.translation.allDone")
    };
    Ok(ContentTranslationActionResult {
        accepted: true,
        pending: res.pending,
        message,
    })
}

#[tauri::command(rename_all = "snake_case")]
pub async fn trigger_content_translation(
    state: State<'_, Arc<AppState>>,
) -> Result<ContentTranslationActionResult, String> {
    run_trigger_content_translation(state.inner()).await
}

/// Pauses the background content translation queue, cancels in-flight work, and clears queued items.
pub fn run_pause_content_translation(state: &Arc<AppState>) -> ContentTranslationActionResult {
    let pending = state.task_coordinator().pause_translation();
    ContentTranslationActionResult {
        accepted: true,
        pending,
        message: crate::i18n::tr(crate::i18n::active_locale(), "shell.translation.paused"),
    }
}

#[tauri::command(rename_all = "snake_case")]
pub async fn pause_content_translation(
    state: State<'_, Arc<AppState>>,
) -> Result<ContentTranslationActionResult, String> {
    Ok(run_pause_content_translation(state.inner()))
}
