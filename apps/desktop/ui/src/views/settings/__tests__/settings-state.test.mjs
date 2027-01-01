import assert from "node:assert/strict";
import { registerHooks } from "node:module";
import path from "node:path";
import { test } from "node:test";
import { fileURLToPath, pathToFileURL } from "node:url";
import * as tsJsonHook from "../../../lib/__tests__/ts-json-hook.mjs";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const settingsDir = path.resolve(__dirname, "..");

registerHooks(tsJsonHook);

const state = await import(pathToFileURL(path.join(settingsDir, "settingsState.ts")).href);

test("Slice 1: 5 subviews cover all 7 legacy SettingsSection routes and merge per-subview dirty flags independently", () => {
  assert.deepEqual(
    state.SETTINGS_SUBVIEWS.map((s) => s.id),
    ["collection", "models", "content_profiles", "recommendation", "storage_appearance"]
  );

  assert.deepEqual(state.resolveInitialSubview("sources"), {
    subview: "collection",
    collectionTab: "sources",
  });
  assert.deepEqual(state.resolveInitialSubview("rss"), {
    subview: "collection",
    collectionTab: "rss",
  });
  assert.deepEqual(state.resolveInitialSubview("progress"), {
    subview: "collection",
    collectionTab: "progress",
  });
  assert.deepEqual(state.resolveInitialSubview("schedule"), {
    subview: "collection",
    collectionTab: "schedule",
  });
  assert.deepEqual(state.resolveInitialSubview("models"), { subview: "models" });
  assert.deepEqual(state.resolveInitialSubview("content_profiles"), {
    subview: "content_profiles",
  });
  assert.deepEqual(state.resolveInitialSubview("recommendation"), {
    subview: "recommendation",
  });
  assert.deepEqual(state.resolveInitialSubview("corpus"), {
    subview: "storage_appearance",
    storageTab: "corpus",
  });
  assert.deepEqual(state.resolveInitialSubview("appearance"), {
    subview: "storage_appearance",
    storageTab: "appearance",
  });
  assert.deepEqual(state.resolveInitialSubview(null), {
    subview: "collection",
    collectionTab: "sources",
  });

  const clean = {
    collection: false,
    models: false,
    content_profiles: false,
    recommendation: false,
    storage_appearance: false,
  };
  assert.equal(state.mergeDirtyFlags(clean), false);
  assert.equal(state.mergeDirtyFlags({ ...clean, recommendation: true }), true);
  assert.equal(state.mergeDirtyFlags({ ...clean, content_profiles: true }), true);

  const savedCp = {
    default_profile: "news",
    daily_max_items: 20,
    max_topic_ratio: 0.3,
    load_errors: [],
    profiles: [
      {
        id: "news",
        name: "News",
        display_name: "新闻",
        origin: "builtin",
        definition_json: "{}",
        match_md: "match v1",
        analysis_md: "analysis v1",
        enrichment_md: "enrich v1",
        rules: {
          enabled: true,
          min_score: 6,
          decay_half_life_days: 7,
          tools_web_search: true,
          tools_history_search: false,
          tools_max_requests: 2,
          quota_max_daily_items: null,
          quota_max_topic_ratio: null,
          quota_max_per_source: null,
        },
      },
    ],
  };
  assert.equal(state.isContentProfileRulesDirty(savedCp, savedCp), false);
  assert.equal(state.getDirtyContentProfilePromptIds(savedCp, savedCp).size, 0);

  const ruleChanged = {
    ...savedCp,
    profiles: [{ ...savedCp.profiles[0], rules: { ...savedCp.profiles[0].rules, min_score: 7.5 } }],
  };
  assert.equal(state.isContentProfileRulesDirty(ruleChanged, savedCp), true);
  assert.equal(state.getDirtyContentProfilePromptIds(ruleChanged, savedCp).size, 0);

  const promptChanged = {
    ...savedCp,
    profiles: [{ ...savedCp.profiles[0], analysis_md: "analysis v2" }],
  };
  assert.equal(state.isContentProfileRulesDirty(promptChanged, savedCp), false);
  assert.deepEqual([...state.getDirtyContentProfilePromptIds(promptChanged, savedCp)], ["news"]);
});

test("Slice 2: recommendation config normalization, validation (K/M, 5 rank weights, 9 feedback weights), and weight shares", () => {
  const normalized = state.normalizeRecommendationConfig({
    prefilter_budget_k: null,
    rerank_budget_m: 60,
    rank_weights: {
      quality: null,
      local_interest: null,
      llm_semantic: null,
      info_gain: null,
      exploration: null,
    },
    feedback_weights: {
      like: null,
      favorite: null,
      external_bookmark: null,
      effective_read: null,
      click: null,
      disagree: null,
      dislike: null,
      not_interested: null,
      ignored_impression: null,
    },
  });

  assert.equal(normalized.prefilter_budget_k, null);
  assert.equal(normalized.rerank_budget_m, 60);
  assert.deepEqual(normalized.rank_weights, {
    quality: 0.25,
    local_interest: 0.3,
    llm_semantic: 0.25,
    info_gain: 0.1,
    exploration: 0.1,
  });
  assert.deepEqual(normalized.feedback_weights, {
    like: 1.0,
    favorite: 1.0,
    external_bookmark: 1.0,
    effective_read: 0.6,
    click: 0.2,
    disagree: 0.2,
    dislike: 1.0,
    not_interested: 1.5,
    ignored_impression: 0.05,
  });

  const valid = state.validateRecommendationConfig(normalized);
  assert.equal(valid.valid, true);
  assert.equal(valid.errors.length, 0);
  assert.ok(Math.abs(valid.rankWeightSum - 1.0) < 1e-9);

  const shares = state.computeWeightShares(normalized.rank_weights);
  assert.equal(shares.local_interest, 30);
  assert.equal(shares.quality, 25);
  assert.equal(shares.llm_semantic, 25);
  assert.equal(shares.info_gain, 10);
  assert.equal(shares.exploration, 10);

  const bad = state.validateRecommendationConfig({
    ...normalized,
    prefilter_budget_k: 0,
    rerank_budget_m: 0,
    rank_weights: {
      quality: 0,
      local_interest: 0,
      llm_semantic: 0,
      info_gain: 0,
      exploration: 0,
    },
    feedback_weights: {
      ...normalized.feedback_weights,
      dislike: -0.5,
    },
  });
  assert.equal(bad.valid, false);
  assert.ok(bad.errors.length >= 4);

  const zeroShares = state.computeWeightShares({
    quality: 0,
    local_interest: 0,
    llm_semantic: 0,
    info_gain: 0,
    exploration: 0,
  });
  assert.equal(zeroShares.quality, 0);
});

test("Slice 3: version history cap (30), default diff pair, diff summary, and rollback state transition", () => {
  const many = Array.from({ length: 35 }, (_, i) => ({
    version: 35 - i,
    is_active: i === 0,
    effective_n_baseline: (35 - i) * 10,
    created_at: `2026-12-${String((i % 28) + 1).padStart(2, "0")}T08:00:00Z`,
  }));
  const capped = state.capVersions(many, 30);
  assert.equal(capped.length, 30);
  assert.equal(capped[0].version, 35);
  assert.equal(capped[29].version, 6);

  assert.deepEqual(state.pickDefaultDiffPair(capped, 35), { fromVersion: 34, toVersion: 35 });
  assert.deepEqual(state.pickDefaultDiffPair(capped, 30), { fromVersion: 29, toVersion: 30 });
  assert.equal(state.pickDefaultDiffPair([capped[0]], 35), null);
  assert.deepEqual(state.pickDefaultDiffPair(capped, 6), { fromVersion: 6, toVersion: 7 });

  const diffStats = state.summarizeVersionDiff({
    from_version: 34,
    to_version: 35,
    lines: [
      { kind: "unchanged", text: "# 兴趣画像" },
      { kind: "removed", text: "- 旧主题" },
      { kind: "added", text: "- 新主题 A" },
      { kind: "added", text: "- 新主题 B" },
    ],
  });
  assert.deepEqual(diffStats, { addedCount: 2, removedCount: 1, unchangedCount: 1 });

  const rolledBack = {
    version: 36,
    is_active: true,
    effective_n_baseline: 330,
    created_at: "2026-12-25T09:00:00Z",
  };
  const next = state.applyRollbackResult(capped, rolledBack, 30);
  assert.equal(next.length, 30);
  assert.equal(next[0].version, 36);
  assert.equal(next.filter((v) => v.is_active).length, 1);
  assert.equal(next.find((v) => v.version === 35)?.is_active, false);

  const rolledExisting = state.applyRollbackResult(capped, { ...capped[2], is_active: true }, 30);
  assert.equal(rolledExisting.length, 30);
  assert.equal(rolledExisting.filter((v) => v.is_active).length, 1);
  assert.equal(rolledExisting.find((v) => v.version === 33)?.is_active, true);
});

test("Slice 4: effectiveness metrics formatting (7d/30d cards and chronological daily trend series)", () => {
  assert.equal(state.formatEffectivenessRate(null), "—");
  assert.equal(state.formatEffectivenessRate(0.4256), "42.6%");
  assert.equal(state.formatDiversityMetric(null), "—");
  assert.equal(state.formatDiversityMetric(0.684), "0.68");

  const summary = {
    days: 7,
    start_date: "2026-12-19",
    end_date: "2026-12-25",
    pool_size: 40,
    exposures: 30,
    clicks: 12,
    effective_reads: 9,
    likes: 6,
    dislikes: 3,
    not_interested: 1,
    disagrees: 2,
    bookmarks: 4,
    like_rate: 0.2,
    dislike_rate: 0.1,
    effective_read_rate: 0.3,
    avg_topic_dedup_ratio: 0.82,
    avg_pairwise_cosine_distance: 0.614,
    daily: [
      {
        metric_date: "2026-12-25",
        pool_size: 20,
        exposures: 20,
        clicks: 8,
        effective_reads: 6,
        likes: 4,
        dislikes: 2,
        not_interested: 1,
        disagrees: 1,
        bookmarks: 2,
        topic_dedup_ratio: 0.85,
        avg_pairwise_cosine_distance: 0.64,
        updated_at: "2026-12-25T05:00:00Z",
      },
      {
        metric_date: "2026-12-24",
        pool_size: 20,
        exposures: 10,
        clicks: 4,
        effective_reads: 3,
        likes: 2,
        dislikes: 1,
        not_interested: 0,
        disagrees: 1,
        bookmarks: 2,
        topic_dedup_ratio: 0.79,
        avg_pairwise_cosine_distance: 0.59,
        updated_at: "2026-12-24T05:00:00Z",
      },
      {
        metric_date: "2026-12-23",
        pool_size: 0,
        exposures: 0,
        clicks: 0,
        effective_reads: 0,
        likes: 0,
        dislikes: 0,
        not_interested: 0,
        disagrees: 0,
        bookmarks: 0,
        topic_dedup_ratio: null,
        avg_pairwise_cosine_distance: null,
        updated_at: "2026-12-23T05:00:00Z",
      },
    ],
  };

  const cards = state.buildEffectivenessCards(summary);
  assert.deepEqual(
    cards.map((c) => [c.id, c.value]),
    [
      ["like_rate", "20.0%"],
      ["dislike_rate", "10.0%"],
      ["effective_read_rate", "30.0%"],
      ["topic_dedup_ratio", "0.82"],
      ["avg_pairwise_cosine_distance", "0.61"],
    ]
  );

  const series = state.buildDailyTrendSeries(summary.daily);
  assert.deepEqual(
    series.map((d) => d.metric_date),
    ["2026-12-23", "2026-12-24", "2026-12-25"]
  );
  assert.equal(series[0].like_rate, null);
  assert.equal(series[0].effective_read_rate, null);
  assert.equal(series[1].like_rate, 0.2);
  assert.equal(series[1].dislike_rate, 0.1);
  assert.equal(series[2].effective_read_rate, 0.3);
  assert.equal(series[2].topic_dedup_ratio, 0.85);
});

test("Slice 5: block rule input normalization and new zero-JEV pipeline stage tables", () => {
  assert.deepEqual(state.normalizeBlockRuleInput("source", "  Example.COM  ", "  示例站点  "), {
    kind: "source",
    value: "Example.COM",
    label: "示例站点",
  });
  assert.deepEqual(state.normalizeBlockRuleInput("topic", "  ai-hype ", "   "), {
    kind: "topic",
    value: "ai-hype",
    label: null,
  });
  assert.equal(state.normalizeBlockRuleInput("topic", "   ", "label"), null);

  const rssIds = state.RSS_PIPELINE_STAGES.map((s) => s.id);
  const searchIds = state.ACTIVE_SEARCH_PIPELINE_STAGES.map((s) => s.id);
  assert.ok(!rssIds.includes("jev"));
  assert.ok(!searchIds.includes("jev"));
  for (const stage of ["dedupe", "prefilter", "understand", "coarse_rank", "rerank", "select_pool", "enrich"]) {
    assert.ok(rssIds.includes(stage), `RSS missing ${stage}`);
    assert.ok(searchIds.includes(stage), `Active search missing ${stage}`);
    assert.ok(state.LOG_STAGE_LABELS[stage], `LOG_STAGE_LABELS missing ${stage}`);
  }
  assert.equal("jev" in state.LOG_STAGE_LABELS, false);
  assert.ok(state.LOG_STAGE_LABELS.persona_evolve);
});

test("Slice 6: DeepLX URL parsing, free services draft builder, and content-translation stage label", () => {
  assert.equal(state.LOG_STAGE_LABELS.translate, "内容翻译");
  assert.deepEqual(
    state.parseDeeplxUrlsText(" https://a.example/translate , \n\n https://b.example/v1\r\n "),
    ["https://a.example/translate", "https://b.example/v1"]
  );
  assert.deepEqual(state.parseDeeplxUrlsText("  , \n  "), []);

  assert.deepEqual(
    state.buildTestFreeServicesDraft({ deeplx_urls: [], deeplx_token_input: "   " }),
    { deeplx_urls: [], deeplx_token_input: null }
  );
  assert.deepEqual(
    state.buildTestFreeServicesDraft({
      deeplx_urls: [" https://draft.example/translate , https://backup.example/t "],
      deeplx_token_input: "  my-tok  ",
    }),
    {
      deeplx_urls: ["https://draft.example/translate", "https://backup.example/t"],
      deeplx_token_input: "my-tok",
    }
  );
});

test("Slice 7: content translation tq_* labels, tier labels, backoff HH:MM formatting, and log category resolution", () => {
  const expectedTqLabels = {
    tq_enqueue: "入队",
    tq_probe: "连通性探测",
    tq_start: "开始翻译",
    tq_item: "单篇完成",
    tq_titles: "标题批完成",
    tq_failed: "单篇失败",
    tq_backoff: "冷却退避",
    tq_preempt: "优先级切换",
    tq_completed: "本轮完成",
    tq_paused: "已中断",
    tq_evicted: "来源清除",
    tq_idle: "已全部翻译",
    tq_cancelled: "已取消",
  };
  for (const [key, label] of Object.entries(expectedTqLabels)) {
    assert.equal(state.LOG_STAGE_LABELS[key], label, `LOG_STAGE_LABELS[${key}]`);
  }

  assert.deepEqual(state.TRANSLATION_TIER_LABELS, {
    active_search: "主动搜索",
    rss_pool: "RSS 推荐",
    bookmarks: "外部收藏",
    rss_rest: "RSS 其余",
  });

  assert.equal(
    state.formatBackoffUntilTime(new Date(2026, 11, 26, 14, 5, 0).toISOString()),
    "14:05"
  );
  assert.equal(
    state.formatBackoffUntilTime(new Date(2026, 11, 26, 8, 9, 0).toISOString()),
    "08:09"
  );
  assert.equal(state.formatBackoffUntilTime(null), null);
  assert.equal(state.formatBackoffUntilTime(undefined), null);
  assert.equal(state.formatBackoffUntilTime(""), null);
  assert.equal(state.formatBackoffUntilTime("not-a-date"), null);

  assert.equal(
    state.resolveSyncLogCategory({
      category: "content_translation",
      job_id: "r1",
      stage: "tq_item",
    }),
    "content_translation"
  );
  assert.equal(
    state.resolveSyncLogCategory({ job_id: "r1", stage: "tq_preempt" }),
    "content_translation"
  );
  assert.equal(
    state.resolveSyncLogCategory({ job_id: "interest_gen", stage: "doc_map" }),
    "interest_gen"
  );
  assert.equal(
    state.resolveSyncLogCategory({ job_id: "any", stage: "rss_classify" }),
    "interest_gen"
  );
  assert.equal(state.LOG_STAGE_LABELS.rss_classify, "RSS 源分类");
  assert.equal(
    state.resolveSyncLogCategory({ job_id: "j1", stage: "active_search" }),
    "active_search"
  );
  assert.equal(
    state.resolveSyncLogCategory({ job_id: "j2", stage: "bookmarks" }),
    "bookmark_sync"
  );
  assert.equal(
    state.resolveSyncLogCategory({ job_id: "j3", stage: "dedupe" }),
    "daily_sync"
  );

  const runningOld = {
    seq: 5,
    phase: "running",
    run_id: "r1",
    completed: 1,
    total: 5,
    succeeded: 1,
    failed: 0,
    active_tier: "rss_pool",
    current_title: "Old",
    remaining: { active_search: 0, rss_pool: 3, bookmarks: 0, rss_rest: 0 },
    backoff_until: null,
  };
  const pausedNew = {
    ...runningOld,
    seq: 6,
    phase: "paused",
    active_tier: null,
    current_title: null,
    remaining: { active_search: 0, rss_pool: 0, bookmarks: 0, rss_rest: 0 },
  };
  assert.deepEqual(state.selectLatestTranslationStatus(pausedNew, runningOld), pausedNew);
  assert.deepEqual(state.selectLatestTranslationStatus(runningOld, pausedNew), pausedNew);
  assert.deepEqual(state.selectLatestTranslationStatus(null, pausedNew), pausedNew);
  assert.deepEqual(state.selectLatestTranslationStatus(pausedNew, null), pausedNew);
});

test("Slice 7: URL origin change detection and Content Profile rules validation for auto-save", () => {
  assert.equal(
    state.hasUrlOriginChanged("https://openrouter.ai/api/v1", "https://openrouter.ai/api/v2"),
    false
  );
  assert.equal(
    state.hasUrlOriginChanged("https://openrouter.ai/api/v1", "https://api.openai.com/v1"),
    true
  );
  assert.equal(state.hasUrlOriginChanged("https://openrouter.ai/api/v1", ""), true);
  assert.equal(state.hasUrlOriginChanged("", "https://api.openai.com/v1"), false);

  const validCp = {
    default_profile: "tech-news",
    daily_max_items: 30,
    max_topic_ratio: 0.25,
    load_errors: [],
    profiles: [
      {
        id: "tech-news",
        name: "Tech News",
        display_name: "科技新闻",
        origin: "builtin",
        definition_json: "{}",
        match_md: "",
        analysis_md: "",
        enrichment_md: "",
        rules: {
          enabled: true,
          min_score: 6.5,
          decay_half_life_days: 3,
          tools_web_search: true,
          tools_history_search: false,
          tools_max_requests: 2,
          quota_max_daily_items: 10,
          quota_max_topic_ratio: 0.3,
          quota_max_per_source: 5,
        },
      },
    ],
  };
  assert.equal(state.validateContentProfilesRules(validCp).valid, true);

  assert.equal(
    state.validateContentProfilesRules({ ...validCp, daily_max_items: 0 }).valid,
    false
  );
  assert.equal(
    state.validateContentProfilesRules({ ...validCp, max_topic_ratio: 1.5 }).valid,
    false
  );
  assert.equal(
    state.validateContentProfilesRules({
      ...validCp,
      profiles: [
        { ...validCp.profiles[0], rules: { ...validCp.profiles[0].rules, min_score: 12 } },
      ],
    }).valid,
    false
  );
  assert.equal(
    state.validateContentProfilesRules({
      ...validCp,
      profiles: [
        { ...validCp.profiles[0], rules: { ...validCp.profiles[0].rules, decay_half_life_days: 0.1 } },
      ],
    }).valid,
    false
  );
});

test("Slice 8 (i18n): settingsState pure helpers accept optional translator and stay backwards-compatible", () => {
  const calls = [];
  const stubT = (key, params) => {
    calls.push([key, params]);
    return params ? `${key}(${JSON.stringify(params)})` : `[${key}]`;
  };

  const subviews = state.getLocalizedSettingsSubviews(stubT);
  assert.deepEqual(
    subviews.map((s) => s.id),
    ["collection", "models", "content_profiles", "recommendation", "storage_appearance"]
  );
  assert.equal(subviews[0].label, "[settingsCore.subview.collection]");
  assert.equal(subviews[4].label, "[settingsCore.subview.storage_appearance]");

  const recErrs = state.validateRecommendationConfig(
    {
      prefilter_budget_k: 0,
      rerank_budget_m: 0,
      rank_weights: {
        quality: -1,
        local_interest: 0,
        llm_semantic: 0,
        info_gain: 0,
        exploration: 0,
      },
      feedback_weights: {
        like: 1,
        favorite: 1,
        external_bookmark: 1,
        effective_read: 0.6,
        click: 0.2,
        disagree: 0.2,
        dislike: -0.5,
        not_interested: 1.5,
        ignored_impression: 0.05,
      },
    },
    stubT
  );
  assert.equal(recErrs.valid, false);
  assert.ok(recErrs.errors.includes("[settingsCore.validation.rec.prefilterK]"));
  assert.ok(recErrs.errors.includes("[settingsCore.validation.rec.rerankM]"));
  assert.ok(
    recErrs.errors.includes('settingsCore.validation.rec.rankWeightNonNegative({"key":"quality"})')
  );
  assert.ok(recErrs.errors.includes("[settingsCore.validation.rec.rankWeightSumPositive]"));
  assert.ok(
    recErrs.errors.includes('settingsCore.validation.rec.feedbackWeightNonNegative({"key":"dislike"})')
  );

  const cpErr = state.validateContentProfilesRules(
    {
      default_profile: "news",
      daily_max_items: 10,
      max_topic_ratio: 0.25,
      load_errors: [],
      profiles: [
        {
          id: "news",
          name: "News",
          display_name: "News",
          origin: "builtin",
          definition_json: "{}",
          match_md: "",
          analysis_md: "",
          enrichment_md: "",
          rules: {
            enabled: true,
            min_score: 11,
            decay_half_life_days: 7,
            tools_web_search: true,
            tools_history_search: false,
            tools_max_requests: 1,
            quota_max_daily_items: null,
            quota_max_topic_ratio: null,
            quota_max_per_source: null,
          },
        },
      ],
    },
    stubT
  );
  assert.equal(cpErr.valid, false);
  assert.equal(cpErr.error, 'settingsCore.validation.cp.minScore({"label":"News"})');

  const cards = state.buildEffectivenessCards(
    {
      days: 7,
      start_date: "2026-12-19",
      end_date: "2026-12-25",
      pool_size: 40,
      exposures: 30,
      clicks: 12,
      effective_reads: 9,
      likes: 6,
      dislikes: 3,
      not_interested: 1,
      disagrees: 2,
      bookmarks: 4,
      like_rate: 0.2,
      dislike_rate: 0.1,
      effective_read_rate: 0.3,
      avg_topic_dedup_ratio: 0.82,
      avg_pairwise_cosine_distance: 0.614,
      daily: [],
    },
    stubT
  );
  assert.equal(cards[0].label, "[settingsCore.metrics.likeRate]");
  assert.equal(
    cards[0].detail,
    'settingsCore.metrics.exposureRatio({"count":6,"exposures":30})'
  );
  assert.equal(cards[3].detail, 'settingsCore.metrics.poolSize({"count":40})');

  const rssStages = state.getLocalizedRssPipelineStages(stubT);
  assert.equal(rssStages.find((s) => s.id === "prefilter")?.label, "[shell.pipeline.stage.vector_prefilter]");
  assert.equal(rssStages.find((s) => s.id === "enrich")?.label, "[shell.pipeline.stage.deep_analysis]");

  const searchStages = state.getLocalizedActiveSearchPipelineStages(stubT);
  assert.equal(searchStages.find((s) => s.id === "active_search")?.label, "[shell.translationTier.active_search]");

  const interestStages = state.getLocalizedInterestPipelineStages(stubT);
  assert.equal(interestStages.find((s) => s.id === "corpus_scan")?.label, "[settingsSub.collection.stage.corpusScan]");

  const logLabels = state.getLocalizedLogStageLabels(stubT);
  assert.equal(logLabels["同步完成"], "[settingsSub.collection.logStage.syncDone]");
  assert.equal(logLabels.tq_item, "[settingsSub.collection.logStage.tqItem]");
  assert.equal(logLabels.tq_paused, "[settingsSub.collection.logStage.cancelled]");
  assert.equal(logLabels.rerank, "[shell.pipeline.stage.llm_rerank]");

  const tiers = state.getLocalizedTranslationTierLabels(stubT);
  assert.deepEqual(tiers, {
    active_search: "[shell.translationTier.active_search]",
    rss_pool: "[shell.translationTier.rss_pool]",
    bookmarks: "[shell.translationTier.bookmarks]",
    rss_rest: "[shell.translationTier.rss_rest]",
  });

  // Backwards-compatible defaults match zh-CN
  assert.equal(state.SETTINGS_SUBVIEWS[0].label, "采集源、进度与调度");
  assert.equal(state.LOG_STAGE_LABELS.translate, "内容翻译");
  assert.equal(state.TRANSLATION_TIER_LABELS.rss_pool, "RSS 推荐");
  assert.ok(calls.length > 0);
});
