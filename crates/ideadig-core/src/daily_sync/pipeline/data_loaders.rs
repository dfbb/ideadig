//! Database/Wiki reference loaders and non-pool article persistence for `RecommenderPipeline`.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};

use super::helpers::TopicPenaltyMap;
use super::{
    CROSS_DAY_CANDIDATE_SCAN_LIMIT, CROSS_DAY_DEDUPE_HOURS, HISTORY_SIMILARITY_DAYS,
    HISTORY_WIKI_MAX_PAGES, PreparedCandidate, RecommenderPipeline,
};
use crate::content_profile::ContentProfileCatalogSnapshot;
use crate::db::{ArticleRow, FeedFilter, NewArticle, UpsertOutcome};
use crate::dedupe::{ExistingArticleRef, ThreeLayerCandidate};
use crate::error::Result;
use crate::local_ranker::EmbedCacheItem;
use crate::prompts::P25ProfileSpec;
use crate::ranking::TopicPenaltyEvent;

impl RecommenderPipeline {

    pub(super) fn build_p25_profile_specs(
        &self,
        snap: &ContentProfileCatalogSnapshot,
    ) -> Result<Vec<P25ProfileSpec>> {
        let mut specs = Vec::new();
        for profile in &snap.profiles {
            if !snap.config.policy_for(&profile.definition.id).enabled {
                continue;
            }
            let custom_rules = self
                .db
                .get_active_profile_scoring_rule(&profile.definition.id)?
                .map(|r| r.rules_md);
            specs.push(P25ProfileSpec {
                id: profile.definition.id.clone(),
                name: profile.definition.display_name().to_owned(),
                match_md: profile.match_md.clone(),
                analysis_md: profile.analysis_md.clone(),
                custom_rules,
            });
        }
        Ok(specs)
    }

    pub(super) fn load_blocked_topics(&self) -> Result<HashSet<String>> {
        let rows = self.db.list_block_rules(Some("topic"))?;
        Ok(rows
            .into_iter()
            .map(|r| r.value.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect())
    }

    #[allow(clippy::type_complexity)]
    pub(super) fn load_history_refs(
        &self,
        now: DateTime<Utc>,
        exclude_ids: &HashSet<String>,
    ) -> Result<(
        Vec<(String, Option<String>, Vec<f32>)>,
        Vec<Vec<f32>>,
        Vec<(String, Option<String>)>,
    )> {
        let cutoff = now - chrono::Duration::days(HISTORY_SIMILARITY_DAYS);
        let cutoff_iso = cutoff.to_rfc3339();
        let mut history_articles: Vec<(String, Option<String>, Vec<f32>)> = Vec::new();
        let mut wiki_vecs: Vec<Vec<f32>> = Vec::new();
        let mut exposed_articles: Vec<(String, Option<String>)> = Vec::new();

        let blocked_sources = self.load_blocked_sources()?;

        // 1. Recent pool articles (last 7 days).
        let mut candidate_articles: HashMap<String, ArticleRow> = HashMap::new();
        if let Ok(rows) = self.db.list_recent_feed_items_since(&cutoff_iso, 300) {
            for row in rows {
                if !exclude_ids.contains(&row.id)
                    && !super::helpers::is_source_blocked(row.source_id.as_deref(), &blocked_sources)
                    && let Some(art) = self.db.get_article(&row.id)?
                {
                    candidate_articles.insert(art.id.clone(), art);
                }
            }
        }
        // 2. Non-bookmark articles with user feedback interactions in the last 7 days.
        if let Ok(states) = self.db.list_training_feedback_states() {
            for st in states {
                if exclude_ids.contains(&st.item_id) || candidate_articles.contains_key(&st.item_id)
                {
                    continue;
                }
                let recent = DateTime::parse_from_rfc3339(&st.updated_at)
                    .map(|dt| dt.with_timezone(&Utc) >= cutoff)
                    .unwrap_or(false);
                if recent
                    && let Some(art) = self.db.get_article(&st.item_id)?
                    && !super::helpers::is_source_blocked(art.source_id.as_deref(), &blocked_sources)
                {
                    candidate_articles.insert(art.id.clone(), art);
                }
            }
        }

        let article_cache_keys: Vec<String> = candidate_articles
            .keys()
            .map(|id| format!("feed:{id}"))
            .collect();
        let cached_art = self
            .db
            .get_embeddings_batch(self.local_model.model_id(), &article_cache_keys)
            .unwrap_or_default();
        for (id, art) in &candidate_articles {
            if art.in_pool && art.exposed_at.is_some() {
                exposed_articles.push((id.clone(), art.cluster_id.clone()));
            }
            if let Some((_, vec)) = cached_art.get(&format!("feed:{id}")) {
                history_articles.push((id.clone(), art.cluster_id.clone(), vec.clone()));
            }
        }

        // 3. Personal Wiki pages (cached in text_embeddings under `wiki:<slug>`).
        if let Some(wiki) = &self.wiki_store
            && let Ok(pages) = wiki.list(None, 1, HISTORY_WIKI_MAX_PAGES)
        {
            let mut wiki_items = Vec::new();
            for summary in pages {
                if let Ok(page) = wiki.read(&summary.slug) {
                    wiki_items.push(EmbedCacheItem {
                        key: format!("wiki:{}", page.slug),
                        tag: "wiki".to_owned(),
                        title: page.title,
                        body: page.body_md.chars().take(1200).collect(),
                    });
                }
            }
            if !wiki_items.is_empty()
                && let Ok(vecs) = self.local_model.embed_title_body_cached(&self.db, &wiki_items)
            {
                wiki_vecs = vecs;
            }
        }

        Ok((history_articles, wiki_vecs, exposed_articles))
    }

    pub(super) fn load_topic_penalty_events(&self, now: DateTime<Utc>) -> Result<Vec<TopicPenaltyEvent>> {
        let Some(state) = self.db.load_local_model_state()? else {
            return Ok(Vec::new());
        };
        let raw = state.topic_penalties_json.trim();
        if raw.is_empty() || raw == "{}" {
            return Ok(Vec::new());
        }
        let map: TopicPenaltyMap = serde_json::from_str(raw).unwrap_or_default();
        let mut events = Vec::new();
        for (topic, entries) in map {
            for entry in entries {
                let age_days = DateTime::parse_from_rfc3339(&entry.ts)
                    .map(|dt| (now - dt.with_timezone(&Utc)).num_seconds().max(0) as f64 / 86_400.0)
                    .unwrap_or(0.0);
                events.push(TopicPenaltyEvent {
                    topic: topic.clone(),
                    age_days,
                });
            }
        }
        Ok(events)
    }

    pub(super) fn load_blocked_sources(&self) -> Result<HashSet<String>> {
        let (blocked, _) = self.db.load_effective_block_sets()?;
        Ok(blocked)
    }

    pub(super) fn load_cross_day_refs(
        &self,
        now: DateTime<Utc>,
        just_persisted_rss_urls: &HashSet<String>,
        batch_cands: &[ThreeLayerCandidate],
    ) -> Result<Vec<ExistingArticleRef>> {
        let blocked_sources = self.load_blocked_sources()?;
        let cutoff = now - chrono::Duration::hours(CROSS_DAY_DEDUPE_HOURS);
        let mut refs_by_id: HashMap<String, ArticleRow> = HashMap::new();

        // Always resolve L1 URL/platform-UID matches regardless of age.
        for cand in batch_cands {
            if just_persisted_rss_urls.contains(&cand.canonical_url) {
                continue;
            }
            if let Some((found_id, is_bookmark)) = self.db.find_existing_feed_item_by_url_or_uid(
                &cand.platform,
                &cand.external_id,
                &cand.canonical_url,
            )? && !is_bookmark
                && let Some(row) = self.db.get_article(&found_id)?
            {
                refs_by_id.insert(row.id.clone(), row);
            }
        }

        // Load recent non-bookmark articles (pool and non-pool) within the 72h L2/L3 window.
        let recent_rows = self.db.query_feed(&FeedFilter {
            is_bookmark: Some(false),
            limit: Some(CROSS_DAY_CANDIDATE_SCAN_LIMIT),
            ..Default::default()
        })?;
        for row in recent_rows {
            if refs_by_id.contains_key(&row.id) {
                continue;
            }
            if just_persisted_rss_urls.contains(&row.canonical_url) {
                continue;
            }
            let ts = row
                .published_at
                .as_deref()
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok().map(|dt| dt.with_timezone(&Utc)))
                .or_else(|| DateTime::parse_from_rfc3339(&row.fetched_at).ok().map(|dt| dt.with_timezone(&Utc)));
            if ts.is_none_or(|t| t >= cutoff)
                && let Some(article) = self.db.get_article(&row.id)?
            {
                refs_by_id.insert(article.id.clone(), article);
            }
        }

        let keys: Vec<String> = refs_by_id.keys().map(|id| format!("feed:{id}")).collect();
        let cached = self
            .db
            .get_embeddings_batch(self.local_model.model_id(), &keys)
            .unwrap_or_default();

        let mut primary_blocked: HashMap<String, bool> = HashMap::new();
        for row in refs_by_id.values() {
            let Some(pid) = row
                .cluster_primary_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            if primary_blocked.contains_key(pid) {
                continue;
            }
            let is_blk = if let Some(primary) = refs_by_id.get(pid) {
                super::helpers::is_source_blocked(primary.source_id.as_deref(), &blocked_sources)
            } else if let Some(primary) = self.db.get_article(pid)? {
                super::helpers::is_source_blocked(primary.source_id.as_deref(), &blocked_sources)
            } else {
                false
            };
            primary_blocked.insert(pid.to_owned(), is_blk);
        }

        Ok(refs_by_id
            .into_values()
            .map(|row| {
                let blocked =
                    super::helpers::is_source_blocked(row.source_id.as_deref(), &blocked_sources)
                        || row
                            .cluster_primary_id
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .is_some_and(|pid| primary_blocked.get(pid).copied().unwrap_or(false));
                let embedding = (!blocked)
                    .then(|| cached.get(&format!("feed:{}", row.id)).map(|(_, v)| v.clone()))
                    .flatten();
                ExistingArticleRef {
                    article_id: row.id,
                    canonical_url: row.canonical_url,
                    platform: row.platform,
                    external_id: row.external_id,
                    simhash: if blocked { None } else { row.simhash },
                    cluster_id: row.cluster_id,
                    cluster_primary_id: row.cluster_primary_id,
                    published_at: row.published_at,
                    fetched_at: Some(row.fetched_at),
                    embedding,
                }
            })
            .collect())
    }

    pub(super) fn upsert_non_pool_article(
        &self,
        item: &PreparedCandidate,
        simhash: Option<u64>,
        cluster_id: Option<&str>,
        cluster_primary_id: Option<&str>,
        feed_date: &str,
        now: DateTime<Utc>,
    ) -> Result<UpsertOutcome> {
        self.db.upsert_article(&NewArticle {
            source_id: item.cand.source_id.clone(),
            external_id: item.cand.raw.external_id.clone(),
            canonical_url: item.canonical_url.clone(),
            cluster_id: cluster_id.map(str::to_owned),
            cluster_primary_id: cluster_primary_id.map(str::to_owned),
            simhash,
            title: item.cand.raw.title.clone(),
            author: item.cand.raw.author.clone(),
            platform: item.cand.raw.platform.clone(),
            published_at: item.cand.raw.published_at.clone(),
            fetched_at: Some(now.to_rfc3339()),
            raw_text: item.cand.raw.content.clone(),
            full_text_fetched: !item.cand.raw.needs_full_text,
            feed_date: Some(feed_date.to_owned()),
            is_bookmark: false,
            in_pool: false,
            ..Default::default()
        })
    }
}
