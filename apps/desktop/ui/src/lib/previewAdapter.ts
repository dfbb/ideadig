import type { InvokeOptions } from "@tauri-apps/api/core";
import type {
  BlockRuleDto_Serialize,
  ContentProfilesStateDto_Serialize,
  DailyMetricsDto,
  EffectivenessSummaryDto,
  FeedFilterRequest_Deserialize,
  FeedItemDto_Serialize,
  InterestPersonaVersionDto_Serialize,
  InterestsConfigDto_Serialize,
  MethodologyDoc,
  PiSessionSummary_Serialize,
  PiSkillSummary,
  ProfileConfigDto_Serialize,
  ProfileScoringRuleVersionDto,
  ReadState,
  RecommenderEffectivenessResponse,
  SettingsConfig_Serialize,
  StorageDirectoriesStatus,
  StudioProject_Serialize,
  SubmitFeedbackResult_Serialize,
  TextDiffLineDto,
  UiPrefsDto_Serialize,
  LocaleMode,
  VersionDiffDto,
  VoteStateDto,
  WidgetOpenItemEvent,
  WikiPageDetail,
  commands,
} from "./bindings";
import { computeWidgetMinSize } from "./desktopShell";
import type {
  AnomalyNotificationEvent,
  ContentTranslationEvent,
  ContentTranslationStatus,
  GuiFeedReadStateEvent,
  InterestGenerationEvent,
  JobErrorEvent,
  PiApprovalRequestEvent,
  PiChatEvent,
  StudioEvent,
  SyncProgressEvent,
  WikiEvolvedEvent,
} from "./types";

type StripOptions<F> = F extends (...args: [...infer A, InvokeOptions?]) => infer R
  ? (...args: A) => R
  : F;

export type TransportAdapter = {
  [K in keyof typeof commands]: StripOptions<(typeof commands)[K]>;
};

export type PreviewEventMap = {
  sync_progress: SyncProgressEvent;
  active_search_progress: SyncProgressEvent;
  bookmark_sync_progress: SyncProgressEvent;
  wiki_evolved: WikiEvolvedEvent;
  pi_chat_event: PiChatEvent;
  pi_approval_request: PiApprovalRequestEvent;
  studio_event: StudioEvent;
  job_error: JobErrorEvent;
  interest_generation_event: InterestGenerationEvent;
  ui_prefs_updated: UiPrefsDto_Serialize;
  rss_feed_cleared: null;
  widget_item_read: string;
  gui_feed_read_state: GuiFeedReadStateEvent;
  widget_open_feed_item: WidgetOpenItemEvent;
  feed_titles_translated: number;
  content_translation_progress: ContentTranslationEvent;
  anomaly_notification: AnomalyNotificationEvent;
};

export type PreviewEventEmitter = <K extends keyof PreviewEventMap>(
  event: K,
  payload: PreviewEventMap[K]
) => void;

const MAX_RETAINED_VERSIONS = 30;
const PREVIEW_DATA_ROOT_DEFAULT = "~/Library/Application Support/IdeaDig";

function createDefaultTranslationStatus(): ContentTranslationStatus {
  return {
    seq: 0,
    phase: "idle",
    run_id: null,
    completed: 0,
    total: 0,
    succeeded: 0,
    failed: 0,
    active_tier: null,
    current_title: null,
    remaining: {
      active_search: 0,
      rss_pool: 0,
      bookmarks: 0,
      rss_rest: 0,
    },
    backoff_until: null,
  };
}

function formatLocalDate(d: Date): string {
  const yyyy = d.getFullYear();
  const mm = String(d.getMonth() + 1).padStart(2, "0");
  const dd = String(d.getDate()).padStart(2, "0");
  return `${yyyy}-${mm}-${dd}`;
}

function todayLocalDate(): string {
  return formatLocalDate(new Date());
}

function shiftLocalDate(ymd: string, deltaDays: number): string {
  const parts = ymd.split("-").map(Number);
  if (parts.length !== 3 || parts.some((n) => Number.isNaN(n))) {
    return todayLocalDate();
  }
  const dt = new Date(parts[0], parts[1] - 1, parts[2]);
  dt.setDate(dt.getDate() + deltaDays);
  return formatLocalDate(dt);
}

function computeLineDiff(
  fromVersion: number,
  toVersion: number,
  fromText: string,
  toText: string
): VersionDiffDto {
  const oldLines = fromText.split("\n");
  const newLines = toText.split("\n");
  const lines: TextDiffLineDto[] = [];
  const maxLen = Math.max(oldLines.length, newLines.length);
  for (let i = 0; i < maxLen; i += 1) {
    const a = oldLines[i];
    const b = newLines[i];
    if (a === b && a !== undefined) {
      lines.push({ kind: "unchanged", text: a });
    } else {
      if (a !== undefined) lines.push({ kind: "removed", text: a });
      if (b !== undefined) lines.push({ kind: "added", text: b });
    }
  }
  return { from_version: fromVersion, to_version: toVersion, lines };
}

function buildPreviewSubdirectories(root: string) {
  return [
    {
      name: "config",
      label: "配置与画像",
      description: "settings / profile / interests / methodology / 加密密钥",
      path: `${root}/config`,
    },
    {
      name: "db",
      label: "数据库（SQLite）",
      description: "ideadig.db（文章、入选池、反馈记录、画像版本与向量缓存）",
      path: `${root}/db`,
    },
    {
      name: "wiki",
      label: "LLM Wiki 知识库",
      description: "Git 管理的 Markdown Wiki 页面与 Schema 定义",
      path: `${root}/wiki`,
    },
    {
      name: "cache",
      label: "缓存与索引",
      description: "Wiki 全文检索索引、arXiv PDF 缓存与社媒 WebCLI 状态",
      path: `${root}/cache`,
    },
    {
      name: "media",
      label: "社媒图片媒体",
      description: "微博、知乎、Twitter/X 本地化缓存的 MD5 命名图片资源",
      path: `${root}/media`,
    },
    {
      name: "uploads",
      label: "个人上传文档",
      description: "手动上传的 Markdown / PDF / DOCX / TXT 等个人写作文档",
      path: `${root}/uploads`,
    },
    {
      name: "exports",
      label: "创作导出",
      description: "文稿工作室导出的 Markdown / DOCX / PPTX 成果与项目元数据",
      path: `${root}/exports`,
    },
    {
      name: "sessions",
      label: "Pi Agent 会话",
      description: "对话与文稿工作室的 Pi Agent 会话索引与运行记录",
      path: `${root}/sessions`,
    },
  ];
}

function createInitialFeed(today: string): FeedItemDto_Serialize[] {
  const fetchedPrefix = `${today}T07:0`;
  return [
    {
      id: "feed-1",
      source_id: "src-arxiv",
      external_id: "2612.04192",
      canonical_url: "https://arxiv.org/abs/2612.04192",
      cluster_id: "cluster-1",
      cluster_primary_id: null,
      cluster_related: [
        {
          id: "feed-1-rel-1",
          title: "HN Discussion: Four-Layer Memory for Personal Agents",
          translated_title: null,
          platform: "hn",
          source_title: "Hacker News",
          canonical_url: "https://news.ycombinator.com/item?id=42899001",
          published_at: `${today}T06:40:00Z`,
        },
      ],
      cluster_sources: ["arXiv cs.AI", "Hacker News"],
      simhash_hex: "0a4f9c21d3e78102",
      title: "Epistemic Separation in Long-Horizon Personal Knowledge Agents",
      translated_title: "长周期个人知识库 Agent 中的认知边界分离",
      author: "L. Chen, M. Park",
      source_title: "arXiv cs.AI",
      platform: "arxiv",
      published_at: `${today}T06:20:00Z`,
      fetched_at: `${fetchedPrefix}2:00Z`,
      raw_text:
        "We evaluate long-horizon personal knowledge graphs updated by LLM agents over 180 days. Separating observational facts, third-party claims, user stances, and model inferences reduces stance drift by 64% and halves citation hallucination.",
      translated_text:
        "我们对由 LLM Agent 在 180 天内持续更新的长周期个人知识图谱进行了评估。将客观事实、第三方观点、用户立场与模型推论分区存储后，立场漂移降低了 64%，引用幻觉减半。",
      full_text_fetched: false,
      can_translate: true,
      summary_md:
        "论文对连续 180 天演化的个人知识库 Agent 进行对照实验，验证将客观事实、外部观点、个人立场与 AI 推论分区存储后，立场漂移下降 64%，出处幻觉减半。",
      summary_one_liner: "分区存储四层认知边界使 180 天立场漂移下降 64%。",
      recommend_reason: "与「LLM Wiki 演化」长期兴趣高度吻合，一手实验信息增量极高。",
      methodology_notes: [
        {
          method: "证伪主义",
          insight: "实验仅在单语言英文语料测试，需检验中英混排语料下 BM25 召回是否出现断层。",
        },
        {
          method: "第一性原理",
          insight: "把「存储 schema 约束」前置为写锁校验，比事后 Prompt 纠偏成本更低且确定性更强。",
        },
      ],
      topics: ["knowledge-agents", "llm-memory"],
      keywords: ["epistemic separation", "personal wiki", "citation hallucination"],
      claims: ["四层认知隔离在 180 天内将立场漂移降低 64%"],
      innovation: "提出写锁级 schema 隔离替代纯提示词约束",
      quality_score_10: 9.2,
      importance_score_10: 9.0,
      originality_score_10: 8.8,
      info_gain_score_10: 9.0,
      quality_10: 9.0,
      score_quality: 0.9,
      score_local_interest: 0.92,
      score_llm_semantic: 0.91,
      score_info_gain: 0.88,
      score_explore: 0.34,
      score_freshness: 0.96,
      score_penalty: 0.0,
      rank_score: 0.85,
      is_bookmark: false,
      bookmarked_in_app: false,
      in_pool: true,
      read_state: "unread",
      vote_state: null,
      effective_read: false,
      dwell_secs: null,
      scroll_progress: null,
      exposed_at: null,
      clicked_at: null,
      is_arxiv: true,
      feed_date: today,
      widget_clicked: false,
      profile_id: "tech-news",
      profile_score: 9.0,
      profile_reason: "方法论严谨，具备 180 天对照实验数据。",
      tags: ["llm-memory", "knowledge-agents"],
      enrichment: null,
    },
    {
      id: "feed-2",
      source_id: "src-hn",
      external_id: "hn-42881012",
      canonical_url: "https://news.ycombinator.com/item?id=42881012",
      cluster_id: "cluster-2",
      cluster_primary_id: null,
      cluster_related: [],
      cluster_sources: ["Hacker News", "Twitter"],
      simhash_hex: "19bf44e20c7788a1",
      title: "Local-First Desktop Tools Are Winning Back Heavy Knowledge Workers",
      translated_title: null,
      author: "d_harper",
      source_title: "Hacker News",
      platform: "hn",
      published_at: `${today}T03:10:00Z`,
      fetched_at: `${fetchedPrefix}3:00Z`,
      raw_text:
        "Heavy writers and researchers are moving back to local SQLite and plain Markdown repositories. Fast offline search, Git auditability, and predictable latency beat cloud-only wrappers.",
      translated_text: null,
      full_text_fetched: true,
      can_translate: false,
      summary_md:
        "深度知识工作者正回流至本地 SQLite 与纯 Markdown 仓库，离线检索速度、Git 可审计性与可预测延迟成为核心胜负手。",
      summary_one_liner: "本地 SQLite + Markdown 正因延迟与可审计性赢得重度用户回流。",
      recommend_reason: "命中「Local-First 桌面架构」兴趣方向，贴合系统架构实践。",
      methodology_notes: [
        {
          method: "二阶效应",
          insight: "数据本地化后，桌面端内嵌 Agent 可以零延迟直连索引，而非受制于云端 RAG 同步周期。",
        },
      ],
      topics: ["local-first", "desktop-apps"],
      keywords: ["sqlite", "markdown", "git auditability"],
      claims: ["离线检索速度与 Git 可审计性击败纯云端套壳工具"],
      innovation: null,
      quality_score_10: 8.2,
      importance_score_10: 8.0,
      originality_score_10: 7.5,
      info_gain_score_10: 7.6,
      quality_10: 7.9,
      score_quality: 0.79,
      score_local_interest: 0.85,
      score_llm_semantic: 0.82,
      score_info_gain: 0.72,
      score_explore: 0.42,
      score_freshness: 0.94,
      score_penalty: 0.0,
      rank_score: 0.77,
      is_bookmark: false,
      bookmarked_in_app: false,
      in_pool: true,
      read_state: "unread",
      vote_state: null,
      effective_read: false,
      dwell_secs: null,
      scroll_progress: null,
      exposed_at: null,
      clicked_at: null,
      is_arxiv: false,
      feed_date: today,
      widget_clicked: false,
      profile_id: "tech-news",
      profile_score: 7.9,
      profile_reason: "具备一线工程观察与明确技术对比。",
      tags: ["local-first", "desktop-apps"],
      enrichment: null,
    },
    {
      id: "feed-3",
      source_id: "src-rss-systems",
      external_id: "rss-992104",
      canonical_url: "https://systems.example.com/posts/incremental-adagrad-ranking",
      cluster_id: null,
      cluster_primary_id: null,
      cluster_related: [],
      cluster_sources: ["Systems Weekly"],
      simhash_hex: "5c813300fa12de44",
      title: "On-Device Rocchio + AdaGrad Blending for Cold-Start Feed Ranking",
      translated_title: "端侧 Rocchio 与 AdaGrad 融合在冷启动推荐排序中的实践",
      author: "k.tanaka",
      source_title: "Systems Weekly",
      platform: "rss",
      published_at: `${today}T05:15:00Z`,
      fetched_at: `${fetchedPrefix}4:00Z`,
      raw_text:
        "Blending a unit-norm Rocchio prototype with an AdaGrad logistic model using r = n / (n + 20) keeps cold-start ranking responsive on CPU without external feature stores.",
      translated_text:
        "通过 r = n / (n + 20) 将单位化 Rocchio 原型与 AdaGrad 逻辑回归融合，可在纯 CPU 端保持冷启动实时响应，无需外部特征库。",
      full_text_fetched: true,
      can_translate: true,
      summary_md:
        "文章对比冷启动阶段原型向量与增量逻辑回归的融合曲线，给出在纯 CPU 上实现即时反馈重排的工程方案。",
      summary_one_liner: "n/(n+20) 融合公式让冷启动首条反馈即可驱动端侧重排。",
      recommend_reason: "与个性化本地模型演化直接相关，给出可复现数值指标。",
      methodology_notes: [
        {
          method: "贝叶斯更新",
          insight: "将冷启动先验 S0 与日内增量解耦，可避免低样本期权重剧烈震荡。",
        },
      ],
      topics: ["ranking-systems", "online-learning"],
      keywords: ["rocchio", "adagrad", "linucb"],
      claims: ["r = n/(n+20) 可在低样本期平滑过渡至逻辑回归"],
      innovation: "LinUCB 纯不确定度探索无需依赖批次归一化",
      quality_score_10: 8.6,
      importance_score_10: 8.4,
      originality_score_10: 8.5,
      info_gain_score_10: 8.4,
      quality_10: 8.5,
      score_quality: 0.85,
      score_local_interest: 0.81,
      score_llm_semantic: 0.84,
      score_info_gain: 0.8,
      score_explore: 0.56,
      score_freshness: 0.95,
      score_penalty: 0.0,
      rank_score: 0.74,
      is_bookmark: false,
      bookmarked_in_app: false,
      in_pool: true,
      read_state: "unread",
      vote_state: null,
      effective_read: false,
      dwell_secs: null,
      scroll_progress: null,
      exposed_at: null,
      clicked_at: null,
      is_arxiv: false,
      feed_date: today,
      widget_clicked: false,
      profile_id: "tech-news",
      profile_score: 8.5,
      profile_reason: "直接可复现的排序工程实践。",
      tags: ["ranking-systems", "online-learning"],
      enrichment: null,
    },
    {
      id: "feed-bm-1",
      source_id: "src-twitter-bm",
      external_id: "tw-18900123",
      canonical_url: "https://x.com/researcher/status/18900123",
      cluster_id: null,
      cluster_primary_id: null,
      cluster_related: [],
      cluster_sources: ["Twitter 收藏"],
      simhash_hex: null,
      title: "Compact Multilingual Embedding Models for On-Device Prefiltering",
      translated_title: "面向端侧初筛的轻量多语言 Embedding 模型",
      author: "@researcher",
      source_title: "Twitter 收藏",
      platform: "twitter",
      published_at: `${shiftLocalDate(today, -1)}T19:40:00Z`,
      fetched_at: `${fetchedPrefix}5:00Z`,
      raw_text:
        "Using a 64M int8 multilingual embedding encoder on CPU prefilters candidate feeds before any LLM call, cutting token cost by over 80%.",
      translated_text:
        "在任何 LLM 调用前使用 64M int8 多语言 Embedding 编码器在 CPU 上完成候选初筛，可将 token 成本降低 80% 以上。",
      full_text_fetched: true,
      can_translate: true,
      summary_md:
        "来自 Twitter 外部收藏：仅作为强正反馈样本注入本地兴趣模型与知识库，不进入推荐排序。",
      summary_one_liner: "64M int8 本地编码器可在调用 LLM 前完成高召回初筛。",
      recommend_reason: "外部收藏样本（不参与推荐排序）。",
      methodology_notes: [],
      topics: ["embeddings", "efficiency"],
      keywords: ["blink", "int8", "prefiltering"],
      claims: ["CPU 向量初筛可减少 80% 以上 LLM token 消耗"],
      innovation: null,
      quality_score_10: null,
      importance_score_10: null,
      originality_score_10: null,
      info_gain_score_10: null,
      quality_10: null,
      score_quality: null,
      score_local_interest: null,
      score_llm_semantic: null,
      score_info_gain: null,
      score_explore: null,
      score_freshness: null,
      score_penalty: null,
      rank_score: null,
      is_bookmark: true,
      bookmarked_in_app: false,
      in_pool: false,
      read_state: "read",
      vote_state: null,
      effective_read: false,
      dwell_secs: null,
      scroll_progress: null,
      exposed_at: null,
      clicked_at: null,
      is_arxiv: false,
      feed_date: today,
      widget_clicked: false,
      profile_id: null,
      profile_score: null,
      profile_reason: "",
      tags: ["embeddings"],
      enrichment: null,
    },
  ];
}

function createInitialWikiPages(): Record<string, WikiPageDetail> {
  return {
    "claims/epistemic-separation": {
      id: "claims/epistemic-separation",
      path: "claims/epistemic-separation.md",
      page_type: "claim",
      title: "个人知识库必须严格隔离四层认知边界",
      directions: ["AI 个人工作台", "信息饮食"],
      confidence: 0.88,
      updated_at: "2026-12-19T07:15:00Z",
      methodologies_applied: ["第一性原理", "证伪主义", "贝叶斯更新"],
      sources: [
        {
          id: "S1",
          kind: "personal_doc",
          title: "关于个人知识系统演化的笔记.md",
          locator: "personal/notes/wiki-evolution.md",
          captured_at: "2026-12-10T10:00:00Z",
        },
        {
          id: "S2",
          kind: "feed_item",
          title: "Epistemic Separation in Long-Horizon Personal Knowledge Agents",
          locator: "https://arxiv.org/abs/2612.04192",
          captured_at: "2026-12-19T07:02:00Z",
        },
      ],
      links: [
        { target: "concepts/local-first-wiki", relation: "builds_on" },
        { target: "contradictions/bookmark-vs-stance", relation: "supports" },
        { target: "opportunities/skill-driven-studio", relation: "inspires" },
      ],
      markdown: `# 个人知识库必须严格隔离四层认知边界

## 客观事实 [FACT]
- 180 天长周期个人知识库对照实验显示，隔离客观事实、外部观点、个人立场与 AI 推论可将立场漂移降低 64% [S2]。
- 个人历史文档库当前包含 67 篇原始 Markdown 写作，已全部建立 SHA-256 校验与 FTS5 索引 [S1]。

## 外部观点 [EXT_VIEW]
- L. Chen 等人认为，仅靠系统提示词约束难以阻止长期摘要把作者观点误记为用户立场，必须在存储 schema 与写入管线层面强制分区 [S2]。

## 个人立场 [MY_STANCE]
- 外部社媒收藏只代表强关注信号，绝不能自动推定为本人赞同或长期立场 [S1]。
- 知识库由 AI 串行维护，但所有长期世界观与立场变动必须经本人显式确认后才写入 profile.yaml [S1]。

## AI 方法论推论 [AI_INFERENCE]
- **第一性原理**：将写锁、Schema 校验与内嵌 Git 提交统一收敛到单一 \`WikiUpdater\` 队列，可以消除多入口并发覆盖。
- **证伪条件**：若中英双语语料下四层结构导致检索碎片化、召回率下降超过 15%，则需要引入跨段摘要索引补偿。`,
    },
    "concepts/local-first-wiki": {
      id: "concepts/local-first-wiki",
      path: "concepts/local-first-wiki.md",
      page_type: "concept",
      title: "Local-First 嵌入式 Git 知识库",
      directions: ["AI 个人工作台"],
      confidence: 0.84,
      updated_at: "2026-12-18T18:00:00Z",
      methodologies_applied: ["第一性原理", "二阶效应"],
      sources: [
        {
          id: "S1",
          kind: "feed_item",
          title: "Local-First Desktop Tools Are Winning Back Heavy Knowledge Workers",
          locator: "https://news.ycombinator.com/item?id=42881012",
          captured_at: "2026-12-19T07:03:00Z",
        },
      ],
      links: [{ target: "claims/epistemic-separation", relation: "supports" }],
      markdown: `# Local-First 嵌入式 Git 知识库

## 客观事实 [FACT]
- 通过静态编译 \`libgit2\` 与 Tantivy Jieba 索引，可在零外部 CLI 依赖的前提下完成毫秒级中文检索与完整 Diff 留痕 [S1]。

## 个人立场 [MY_STANCE]
- 个人认知资产必须以人类可读的纯文本 Markdown 存于本机目录，随时可迁移审计。`,
    },
    "contradictions/bookmark-vs-stance": {
      id: "contradictions/bookmark-vs-stance",
      path: "contradictions/bookmark-vs-stance.md",
      page_type: "contradiction",
      title: "外部收藏与个人真实立场的张力",
      directions: ["信息饮食"],
      confidence: 0.76,
      updated_at: "2026-12-18T12:30:00Z",
      methodologies_applied: ["证伪主义"],
      sources: [
        {
          id: "S1",
          kind: "bookmark",
          title: "Compact Multilingual Embedding Models for On-Device Prefiltering",
          locator: "https://x.com/researcher/status/18900123",
          captured_at: "2026-12-19T07:05:00Z",
        },
      ],
      links: [{ target: "claims/epistemic-separation", relation: "contradicts" }],
      markdown: `# 外部收藏与个人真实立场的张力

## 客观事实 [FACT]
- 外部收藏常包含反方观点或待验证案例，直接写入立场容易引发回音室效应 [S1]。

## 个人立场 [MY_STANCE]
- 外部收藏仅作为强正反馈样本，不进入推荐排序也不改写用户立场。`,
    },
    "opportunities/skill-driven-studio": {
      id: "opportunities/skill-driven-studio",
      path: "opportunities/skill-driven-studio.md",
      page_type: "opportunity",
      title: "基于个人规范的 Skills 化研究与 PPT 生成",
      directions: ["AI 个人工作台"],
      confidence: 0.79,
      updated_at: "2026-12-17T21:10:00Z",
      methodologies_applied: ["跨域迁移"],
      sources: [
        {
          id: "S1",
          kind: "personal_doc",
          title: "PPT写作风格指导方针与结构规范.md",
          locator: "personal/think/PPT写作风格指导方针与结构规范.md",
          captured_at: "2026-12-10T10:05:00Z",
        },
      ],
      links: [{ target: "claims/epistemic-separation", relation: "builds_on" }],
      markdown: `# 基于个人规范的 Skills 化研究与 PPT 生成

## 客观事实 [FACT]
- 本地语料中包含完整的《PPT写作风格指导方针与结构规范.md》 [S1]。`,
    },
  };
}

function createDailyEffectiveness(endDate: string, days: number): EffectivenessSummaryDto {
  const daily: DailyMetricsDto[] = [];
  let pool_size = 0;
  let exposures = 0;
  let clicks = 0;
  let effective_reads = 0;
  let likes = 0;
  let dislikes = 0;
  let not_interested = 0;
  let disagrees = 0;
  let bookmarks = 0;
  let topicSum = 0;
  let cosineSum = 0;

  for (let i = days - 1; i >= 0; i -= 1) {
    const metric_date = shiftLocalDate(endDate, -i);
    const wave = (days - i) % 5;
    const rowPool = 20 + wave * 2;
    const rowExp = rowPool - 2;
    const rowClicks = 7 + wave;
    const rowEff = 4 + (wave % 3);
    const rowLikes = 2 + (wave % 2);
    const rowDislikes = wave === 4 ? 1 : 0;
    const rowNotInt = wave === 3 ? 1 : 0;
    const rowDisagree = wave === 2 ? 1 : 0;
    const rowBm = 1 + (wave % 2);
    const rowTopicDedup = Number((0.72 + wave * 0.03).toFixed(2));
    const rowCosine = Number((0.48 + wave * 0.04).toFixed(2));

    pool_size += rowPool;
    exposures += rowExp;
    clicks += rowClicks;
    effective_reads += rowEff;
    likes += rowLikes;
    dislikes += rowDislikes;
    not_interested += rowNotInt;
    disagrees += rowDisagree;
    bookmarks += rowBm;
    topicSum += rowTopicDedup;
    cosineSum += rowCosine;

    daily.push({
      metric_date,
      pool_size: rowPool,
      exposures: rowExp,
      clicks: rowClicks,
      effective_reads: rowEff,
      likes: rowLikes,
      dislikes: rowDislikes,
      not_interested: rowNotInt,
      disagrees: rowDisagree,
      bookmarks: rowBm,
      topic_dedup_ratio: rowTopicDedup,
      avg_pairwise_cosine_distance: rowCosine,
      updated_at: `${metric_date}T23:55:00Z`,
    });
  }

  return {
    days,
    start_date: shiftLocalDate(endDate, -(days - 1)),
    end_date: endDate,
    pool_size,
    exposures,
    clicks,
    effective_reads,
    likes,
    dislikes,
    not_interested,
    disagrees,
    bookmarks,
    like_rate: exposures > 0 ? likes / exposures : null,
    dislike_rate: exposures > 0 ? (dislikes + not_interested) / exposures : null,
    effective_read_rate: exposures > 0 ? effective_reads / exposures : null,
    avg_topic_dedup_ratio: days > 0 ? topicSum / days : null,
    avg_pairwise_cosine_distance: days > 0 ? cosineSum / days : null,
    daily,
  };
}

export function createPreviewAdapter(emitLocalEvent: PreviewEventEmitter): TransportAdapter {
  const today = todayLocalDate();
  let previewFeed: FeedItemDto_Serialize[] = createInitialFeed(today);
  const previewWikiPages: Record<string, WikiPageDetail> = createInitialWikiPages();
  let previewBlockRules: BlockRuleDto_Serialize[] = [];
  const exposureKeys = new Set<string>();
  let effectiveInteractionsSincePersona = 2;
  let previewTranslationSeq = 0;

  let previewInterests: InterestsConfigDto_Serialize = {
    custom_keywords: [],
    directions: [
      {
        id: "dir-ai-workbench",
        name: "AI 个人工作台",
        description: "本地优先、长周期个人知识库、内嵌 Agent 与 Skills 架构",
        nodes: [
          { id: "node-llm-wiki", name: "LLM Wiki 演化", origin: "seed" },
          { id: "node-local-first", name: "Local-First 桌面架构", origin: "user" },
        ],
      },
      {
        id: "dir-info-diet",
        name: "信息饮食与筛选",
        description: "高信噪比信息流、向量初筛与反回音室排序",
        nodes: [{ id: "node-ranking", name: "端侧向量初筛与排序", origin: "seed" }],
      },
    ],
    pending_candidates: [
      {
        id: "cand-1",
        proposed_name: "macOS Seatbelt / OS 级 Agent 沙盒",
        suggested_direction_id: "dir-ai-workbench",
        rationale: "近期 3 篇高增量技术文章讨论本地代码执行 Agent 的最小权限沙盒与环境变量隔离。",
        source_title: "Sandboxing Local Tool-Using Agents on macOS",
        novel_signal: 0.86,
        created_at: `${today}T07:08:00Z`,
      },
    ],
  };

  let previewProfile: ProfileConfigDto_Serialize = {
    worldview: [
      "高信噪比输入与持续书面输出是个人认知复利的核心飞轮。",
      "所有长期知识系统都必须把「事实、他见、己见、推论」拆开记录，避免记忆污染。",
    ],
    stances: [
      {
        id: "st-1",
        position: "个人知识库应由 AI 串行维护底层 Markdown 与 Git 留痕，用户只做高杠杆的反馈、对话追问与原则确认。",
        evidence_refs: ["personal/notes/wiki-evolution.md"],
      },
      {
        id: "st-2",
        position: "外部收藏只作为强正反馈样本，绝不自动写入个人立场。",
        evidence_refs: ["claims/epistemic-separation"],
      },
    ],
    criteria: [
      "优先保留提供一手数据、反直觉机制或可复现实验的内容。",
      "警惕无出处二手转述、情绪化宏大叙事与缺少证伪条件的结论。",
    ],
    writing_style: {
      tone: "克制、结构清晰、结论先行、避免空洞修辞。",
      structure_preferences: ["开篇直给核心判断", "用对照与反例支撑论点", "结尾给出可执行检验条件"],
      ppt_guidelines: "遵循《PPT写作风格指导方针与结构规范.md》：每页只讲一个清晰结论，标题即主张，图表服务于对比。",
      excerpts: ["好的工具不替你思考，而是把重复检索与整理压缩到毫秒级，把注意力还给判断本身。"],
    },
    pending_suggestions: [
      {
        id: "sug-1",
        kind: "stance_update",
        summary: "建议将「LLM Wiki 四层认知隔离」的置信度从 0.81 升级为 0.88，并补充长周期实验出处。",
        detail_json: JSON.stringify({ stance_id: "st-2", confidence: 0.88 }),
        source_ref: "claims/epistemic-separation",
        status: "pending",
        created_at: `${today}T07:16:00Z`,
      },
    ],
  };

  let previewPersonaVersions: InterestPersonaVersionDto_Serialize[] = [
    {
      version: 1,
      content_md: "# 兴趣画像 v1\n\n## 长期兴趣\n- Local-First 软件架构\n- 个人知识库与 Agent 记忆隔离",
      structured_json: JSON.stringify({ long_term: ["local-first", "knowledge-agents"] }),
      effective_n_baseline: 0,
      trigger_reason: "bootstrap",
      is_active: false,
      created_at: `${shiftLocalDate(today, -3)}T08:00:00Z`,
    },
    {
      version: 2,
      content_md:
        "# 兴趣画像 v2\n\n## 长期兴趣\n- Local-First 软件架构\n- 个人知识库与 Agent 记忆隔离\n## 短期兴趣\n- 端侧 Rocchio + AdaGrad 实时重排\n## 质量要求\n- 优先一手实验数据与可复现方案",
      structured_json: JSON.stringify({
        long_term: ["local-first", "knowledge-agents"],
        short_term: ["online-learning"],
      }),
      effective_n_baseline: 12,
      trigger_reason: "auto",
      is_active: true,
      created_at: `${today}T07:10:00Z`,
    },
  ];

  const previewProfileRuleVersions: Record<string, ProfileScoringRuleVersionDto[]> = {
    "tech-news": [
      {
        profile_id: "tech-news",
        version: 1,
        rules_md: "- 优先包含基准测试与工程权衡的一手技术报道。",
        effective_n_baseline: 0,
        trigger_reason: "bootstrap",
        is_active: false,
        created_at: `${shiftLocalDate(today, -3)}T08:00:00Z`,
      },
      {
        profile_id: "tech-news",
        version: 2,
        rules_md:
          "- 优先包含基准测试与工程权衡的一手技术报道。\n- 降低纯营销发布稿与无实验复现声明的新闻得分。",
        effective_n_baseline: 12,
        trigger_reason: "auto",
        is_active: true,
        created_at: `${today}T07:10:00Z`,
      },
    ],
  };

  let previewMethodology: MethodologyDoc = {
    content_md: `# 个人思维方法论（8 大核心透镜）\n\n1. **第一性原理**\n2. **证伪主义**\n3. **贝叶斯更新**\n4. **二阶效应**\n5. **反演思维**\n6. **跨域迁移**\n7. **信息增量检验**\n8. **立场与事实解耦**\n`,
    updated_at: `${today}T07:00:00Z`,
  };

  let previewSettings: SettingsConfig_Serialize = {
    rss_feeds: [
      {
        id: "rss-1",
        title: "Hacker News Frontpage",
        xml_url: "https://hnrss.org/frontpage",
        category: "Tech",
        enabled: true,
        last_sync_at: `${today}T07:01:00Z`,
        last_error: null,
        profile_route: null,
      },
      {
        id: "rss-2",
        title: "arXiv cs.AI Recent",
        xml_url: "https://export.arxiv.org/rss/cs.AI",
        category: "Research",
        enabled: true,
        last_sync_at: `${today}T07:01:30Z`,
        last_error: null,
        profile_route: null,
      },
    ],
    active_search_platforms: [
      { platform: "twitter", enabled: true, profile_route: null },
      { platform: "zhihu", enabled: true, profile_route: null },
      { platform: "reddit", enabled: true, profile_route: null },
      { platform: "hn", enabled: true, profile_route: null },
      { platform: "arxiv", enabled: true, profile_route: null },
      { platform: "youtube", enabled: true, profile_route: null },
    ],
    active_search_max_per_hour: 15,
    active_search_interval_mins: 2,
    bookmark_platforms: [
      { platform: "twitter", enabled: true, profile_route: null },
      { platform: "zhihu", enabled: true, profile_route: null },
      { platform: "weibo", enabled: true, profile_route: null },
      { platform: "reddit", enabled: true, profile_route: null },
    ],
    bookmark_platform_stats: [
      { platform: "twitter", fetched_count: 18, remote_total: 42 },
      { platform: "zhihu", fetched_count: 14, remote_total: 36 },
      { platform: "weibo", fetched_count: 10, remote_total: 25 },
      { platform: "reddit", fetched_count: 0, remote_total: null },
    ],
    max_bookmarks_per_platform: 500,
    corpus_dirs: ["/Users/dfbb/Sites/apps/ideadig/tests/data/personal"],
    skill_dirs: ["<data_dir>/skills"],
    llm_base_url: "https://openrouter.ai/api/v1",
    llm_model: "qwen/qwen4-35b-a3b:floor",
    llm_api_key_configured: true,
    asr_base_url: "https://openrouter.ai/api/v1",
    asr_model: "cohere/transcribe-2-nano:floor",
    asr_api_key_configured: false,
    local_llm_base_url: "",
    local_llm_model: "",
    local_llm_api_key_configured: false,
    local_llm_available: true,
    local_asr_base_url: "",
    local_asr_model: "",
    local_asr_api_key_configured: false,
    local_asr_available: true,
    free_llm_fallback_enabled: true,
    free_llm_auto_discover: true,
    deeplx_urls: [],
    deeplx_token_configured: false,
    free_service_health: {
      free_translate_available_count: 21,
      free_translate_cooling_count: 0,
      deeplx_active: false,
      free_llm_available_count: 7,
      free_llm_cooling_count: 0,
      free_llm_discovered_count: 2,
    },
    recommendation: {
      prefilter_budget_k: 200,
      rerank_budget_m: 60,
      rank_weights: {
        quality: 0.25,
        local_interest: 0.3,
        llm_semantic: 0.25,
        info_gain: 0.1,
        exploration: 0.1,
      },
      feedback_weights: {
        like: 1.0,
        favorite: 1.0,
        external_bookmark: 1.0,
        effective_read: 0.6,
        click: 0.2,
        disagree: 0.2,
        dislike: 1.0,
        not_interested: 1.5,
        ignored_impression: 0.05,
      },
    },
    schedule_cron: "0 7 * * *",
    schedule_time_label: "每日 07:00",
    rss_interval_mins: 60,
    bookmark_interval_mins: 240,
    active_search_schedule_mins: 720,
    diting_auto_update: true,
    debug_recommendation_log: false,
    tray_enabled: true,
    catch_up_on_start: true,
    theme: "light",
    desktop_widget_enabled: false,
    ui_font_family: "",
    ui_font_size: 13,
    widget_font_family: "",
    widget_font_size: 14,
    widget_feed_mode: "all",
    widget_page_interval_secs: 8,
  };
  let previewLocale: LocaleMode = "auto";

  let previewWidgetBounds: { x: number | null; y: number | null; width: number; height: number } = {
    x: null,
    y: null,
    width: 360,
    height: 438,
  };
  let previewDragAnchor: { seq: number; x: number; y: number } | null = null;

  let previewStorageDirs: StorageDirectoriesStatus = {
    bootstrap_config_path: `${PREVIEW_DATA_ROOT_DEFAULT}/storage.json`,
    current_path: PREVIEW_DATA_ROOT_DEFAULT,
    default_path: PREVIEW_DATA_ROOT_DEFAULT,
    is_custom: false,
    requires_restart: true,
    subdirectories: buildPreviewSubdirectories(PREVIEW_DATA_ROOT_DEFAULT),
  };

  const previewProjects: StudioProject_Serialize[] = [
    {
      id: "proj-doc-1",
      topic: "为什么个人知识库需要四层认知隔离",
      output_kind: "article",
      pi_session_id: null,
      blueprint: {
        thesis: "将客观事实、外部观点、个人立场与 AI 推论在存储层强隔离，是长周期 AI 知识库不漂移的前提。",
        methodology_lenses: ["第一性原理", "证伪主义"],
        sections: [
          {
            id: "sec-1",
            heading: "一、云端笔记与单层摘要为何在 90 天后失效",
            key_points: ["立场漂移与出处失真", "外部收藏污染个人画像"],
            citations: ["W:claims/epistemic-separation", "S:2612.04192"],
          },
          {
            id: "sec-2",
            heading: "二、四层边界 + 单一写锁的工程解法",
            key_points: ["WikiUpdater 串行校验", "内嵌 git2 可审计演化"],
            citations: ["W:concepts/local-first-wiki"],
          },
        ],
        counter_arguments: ["分区是否增加阅读负担？通过只读彩色边条而非手写模板消除成本。"],
        references: [
          { id: "W1", label: "个人知识库必须严格隔离四层认知边界", locator: "claims/epistemic-separation.md" },
          { id: "S1", label: "Epistemic Separation in Long-Horizon Agents", locator: "https://arxiv.org/abs/2612.04192" },
        ],
      },
      draft_md: `# 为什么个人知识库需要四层认知隔离\n\n当 AI 开始替你持续总结每日阅读流时，真正危险的不是漏掉信息，而是系统把「别人的观点」静默写成了「你的立场」 [1]。`,
      pptx_phase: null,
      pptx_outline: [],
      pptx_path: null,
      pptx_slide_summaries: [],
      last_export_path: null,
      updated_at: `${today}T08:10:00Z`,
    },
  ];

  const previewSkills: PiSkillSummary[] = [
    { name: "pptx", description: "结合个人 PPT 规范与 Wiki 证据分步生成大纲与 .pptx", source_path: "skills/pptx/SKILL.md", builtin: true },
    { name: "methodology-deep-dive", description: "按 methodology.md 8 大方法论做多维度深度推演", source_path: "skills/methodology-deep-dive/SKILL.md", builtin: true },
    { name: "contradiction-audit", description: "审计指定方向下的主张与矛盾页，提出证伪检验", source_path: "skills/contradiction-audit/SKILL.md", builtin: true },
    { name: "topic-research", description: "联动 Wiki 现有认知与实时社媒检索补充一手证据", source_path: "skills/topic-research/SKILL.md", builtin: true },
    { name: "writing-coach", description: "结合个人文风样本与引用出处打磨文章/演讲结构", source_path: "skills/writing-coach/SKILL.md", builtin: true },
  ];

  const previewSessions: PiSessionSummary_Serialize[] = [
    {
      session_id: "sess-default",
      title: "审视四层认知隔离的反例",
      mode: "wiki_chat",
      updated_at: `${today}T08:30:00Z`,
      message_count: 2,
      active_skill: "contradiction-audit",
    },
  ];

  let previewContentProfiles: ContentProfilesStateDto_Serialize = {
    default_profile: "tech-news",
    daily_max_items: 40,
    max_topic_ratio: 0.25,
    load_errors: [],
    profiles: [
      {
        id: "tech-news",
        name: "Technology News",
        display_name: "科技新闻",
        display_names: {
          zh: "科技新闻",
          "zh-CN": "科技新闻",
          "zh-TW": "科技新聞",
          ja: "テクノロジーニュース",
          ko: "기술 뉴스",
          en: "Technology News",
        },
        origin: "builtin",
        definition_json: JSON.stringify(
          {
            id: "tech-news",
            name: "Technology News",
            display_names: { zh: "科技新闻" },
            match: "match.md",
            analysis: "analysis.md",
            enrichment: {
              prompt: "enrichment.md",
              blocks: [
                { id: "summary", type: "section", tools: [], primary: true },
                { id: "background", type: "section", tools: ["history_search", "web_search"] },
              ],
            },
          },
          null,
          2
        ),
        match_md: "# 目标\n筛选软件工程、AI/ML、计算机系统、开源与安全领域的高信噪比技术动态。",
        analysis_md: "# 目标\n按技术影响、新颖度与具体证据评分（0-10）。",
        enrichment_md: "# 目标\n输出仅基于证据的中文科技新闻卡片。",
        rules: {
          enabled: true,
          min_score: 7.0,
          decay_half_life_days: 3,
          tools_web_search: true,
          tools_history_search: true,
          tools_max_requests: 2,
          quota_max_daily_items: null,
          quota_max_topic_ratio: null,
          quota_max_per_source: null,
        },
      },
    ],
  };

  function currentUiPrefs(): UiPrefsDto_Serialize {
    return {
      theme: previewSettings.theme,
      locale: previewLocale,
      tray_enabled: previewSettings.tray_enabled,
      desktop_widget_enabled: previewSettings.desktop_widget_enabled,
      widget_x: previewWidgetBounds.x,
      widget_y: previewWidgetBounds.y,
      widget_width: previewWidgetBounds.width,
      widget_height: previewWidgetBounds.height,
      ui_font_family: previewSettings.ui_font_family,
      ui_font_size: previewSettings.ui_font_size,
      widget_font_family: previewSettings.widget_font_family,
      widget_font_size: previewSettings.widget_font_size,
      widget_feed_mode: previewSettings.widget_feed_mode,
      widget_page_interval_secs: previewSettings.widget_page_interval_secs,
    };
  }

  function isBlocked(item: FeedItemDto_Serialize): boolean {
    if (previewBlockRules.length === 0) return false;
    const sourceValues = [item.source_id, item.source_title ?? "", item.platform].map((s) =>
      s.toLowerCase()
    );
    const topicValues = item.topics.map((t) => t.toLowerCase());
    return previewBlockRules.some((rule) => {
      const target = rule.value.toLowerCase();
      if (rule.kind === "source") return sourceValues.includes(target);
      return topicValues.includes(target);
    });
  }

  function getPoolOrdered(feedDate: string | null): FeedItemDto_Serialize[] {
    return previewFeed
      .filter((i) => !i.is_bookmark && i.in_pool && !isBlocked(i) && (!feedDate || i.feed_date === feedDate))
      .sort((a, b) => {
        const aUnread = a.read_state === "unread" ? 0 : 1;
        const bUnread = b.read_state === "unread" ? 0 : 1;
        if (aUnread !== bUnread) return aUnread - bUnread;
        return (b.rank_score ?? 0) - (a.rank_score ?? 0);
      })
      .map((i) => ({ ...i }));
  }

  function applyFeedbackAdjustmentAndReorder(item: FeedItemDto_Serialize): FeedItemDto_Serialize[] {
    // Adjust only local preview interest signal on the affected item / shared-topic peers
    // so feedback visibly reorders the pool while preserving exact pool membership.
    const delta =
      item.vote_state === "like"
        ? 0.08
        : item.vote_state === "dislike"
          ? -0.2
          : item.vote_state === "not_interested"
            ? -0.35
            : item.vote_state === "disagree"
              ? 0.02
              : item.bookmarked_in_app
                ? 0.06
                : item.effective_read
                  ? 0.04
                  : 0;
    if (delta !== 0) {
      const topicSet = new Set(item.topics.map((t) => t.toLowerCase()));
      for (const peer of previewFeed) {
        if (peer.is_bookmark || !peer.in_pool) continue;
        const sharesTopic =
          peer.id === item.id || peer.topics.some((t) => topicSet.has(t.toLowerCase()));
        if (!sharesTopic) continue;
        const nextLocal = Math.min(
          1,
          Math.max(0, (peer.score_local_interest ?? 0.5) + (peer.id === item.id ? delta : delta * 0.5))
        );
        const nextPenalty =
          item.vote_state === "not_interested" && peer.id !== item.id
            ? Math.min(0.3, (peer.score_penalty ?? 0) + 0.15)
            : peer.score_penalty ?? 0;
        peer.score_local_interest = Number(nextLocal.toFixed(4));
        peer.score_penalty = Number(nextPenalty.toFixed(4));
        const base =
          0.25 * (peer.score_quality ?? 0) +
          0.3 * nextLocal +
          0.25 * (peer.score_llm_semantic ?? 0) +
          0.1 * (peer.score_info_gain ?? 0) +
          0.1 * (peer.score_explore ?? 0);
        peer.rank_score = Number(
          Math.max(0, base * (peer.score_freshness ?? 1) - nextPenalty).toFixed(4)
        );
      }
    }
    return getPoolOrdered(item.feed_date);
  }

  function buildFeedbackResult(
    item: FeedItemDto_Serialize,
    recorded: boolean,
    modelUpdated: boolean,
    reordered: boolean,
    wikiEnqueued: boolean,
    poolOrder: FeedItemDto_Serialize[] | null
  ): SubmitFeedbackResult_Serialize {
    return {
      item_id: item.id,
      recorded,
      read_state: item.read_state,
      vote_state: item.vote_state,
      bookmarked_in_app: item.bookmarked_in_app,
      effective_read: item.effective_read,
      dwell_secs: item.dwell_secs,
      scroll_progress: item.scroll_progress,
      model_updated: modelUpdated,
      reordered,
      wiki_enqueued: wikiEnqueued,
      pool_order: poolOrder,
    };
  }

  function readStateFromVote(item: FeedItemDto_Serialize): ReadState {
    if (item.vote_state) return item.vote_state;
    if (item.effective_read || item.clicked_at) return "read";
    return "unread";
  }

  function filterFeed(filter: FeedFilterRequest_Deserialize): FeedItemDto_Serialize[] {
    let items = previewFeed.filter((i) => !isBlocked(i));
    if (filter.tab === "bookmarks") {
      items = items.filter((i) => i.is_bookmark || i.bookmarked_in_app);
    } else {
      items = items.filter((i) => !i.is_bookmark);
      if (filter.date) {
        items = items.filter((i) => !i.feed_date || i.feed_date === filter.date);
      }
      if (filter.tab === "recommended") {
        items = getPoolOrdered(filter.date ?? null);
      } else if (filter.tab === "unread") {
        items = getPoolOrdered(filter.date ?? null).filter((i) => i.read_state === "unread");
      } else if (filter.tab === "high_gain") {
        items = items.filter((i) => (i.score_info_gain ?? 0) >= 0.75);
      } else if (filter.tab === "active_search") {
        items = items.filter((i) => i.platform.toLowerCase() !== "rss");
      }
    }
    if (filter.unread_only) {
      items = items.filter((i) => i.read_state === "unread");
    }
    if (filter.feedback) {
      const fb = filter.feedback.toLowerCase();
      items = items.filter((i) => i.vote_state === fb || i.read_state === fb);
    }
    if (filter.platform && filter.platform.trim()) {
      const target = filter.platform.trim().toLowerCase();
      items = items.filter((i) => i.platform.toLowerCase() === target);
    }
    if (filter.query && filter.query.trim()) {
      const q = filter.query.toLowerCase();
      items = items.filter(
        (i) =>
          i.title.toLowerCase().includes(q) ||
          (i.translated_title?.toLowerCase().includes(q) ?? false) ||
          i.summary_md.toLowerCase().includes(q) ||
          i.raw_text.toLowerCase().includes(q) ||
          (i.translated_text?.toLowerCase().includes(q) ?? false)
      );
    }
    const start = filter.offset ?? 0;
    return items.slice(start, start + (filter.limit ?? 100)).map((i) => ({ ...i }));
  }

  return {
    async getAppStatus() {
      const activePersona = previewPersonaVersions.find((v) => v.is_active) ?? null;
      return {
        initialized: true,
        interests_ready: previewInterests.directions.some((d) => d.nodes.length > 0),
        interest_gen_running: false,
        interest_gen_queued: 0,
        interest_gen_stage: null,
        data_dir: previewStorageDirs.current_path,
        corpus_count: 67,
        wiki_page_count: Object.keys(previewWikiPages).length,
        unread_feed_count: previewFeed.filter((i) => !i.is_bookmark && i.read_state === "unread").length,
        syncing: false,
        sync_stage: null,
        sync_progress_pct: null,
        active_search_running: false,
        active_search_stage: null,
        active_search_progress_pct: null,
        bookmark_sync_running: false,
        bookmark_sync_stage: null,
        bookmark_sync_progress_pct: null,
        persona_evolve_running: false,
        active_persona_version: activePersona ? activePersona.version : null,
        effective_interactions_since_persona: effectiveInteractionsSincePersona,
        next_scheduled_sync: "明日 07:00",
        last_sync_at: `${today}T07:06:00Z`,
        chrome_bridge_connected: true,
        diting_running: true,
        diting_version: "0.18.2",
        diting_source: "bundled",
        extension_connected: true,
        chrome_unauthenticated_platforms: [],
        pending_chrome_disconnect_dialog: false,
        content_translation: createDefaultTranslationStatus(),
      };
    },

    async runColdStart(req) {
      return {
        job_id: `job-cold-${Date.now()}`,
        ingested_docs: 67,
        bookmark_items: req.include_bookmarks ? 142 : 0,
        directions_created: previewInterests.directions.length,
        wiki_pages_created: Object.keys(previewWikiPages).length,
      };
    },

    async triggerDailySync() {
      const jobId = `job-sync-${Date.now()}`;
      emitLocalEvent("sync_progress", {
        job_id: jobId,
        stage: "prefilter",
        detail: "向量初筛（blink-multilingual-64M-int8）截断候选",
        completed: 1,
        total: 3,
      });
      await new Promise((r) => setTimeout(r, 120));
      emitLocalEvent("sync_progress", {
        job_id: jobId,
        stage: "rerank",
        detail: "理解与评分 / 粗排 / 精排完成",
        completed: 2,
        total: 3,
      });
      await new Promise((r) => setTimeout(r, 120));
      emitLocalEvent("sync_progress", {
        job_id: jobId,
        stage: "同步完成",
        detail: "入池 3 条高增量文章",
        completed: 3,
        total: 3,
      });
      return {
        job_id: jobId,
        fetched_total: 48,
        clustered_total: 29,
        selected_total: 3,
        new_bookmarks: 1,
      };
    },

    async listFeed(filter) {
      return filterFeed(filter);
    },

    async recordFeedExposure(req) {
      const item = previewFeed.find((i) => i.id === req.item_id);
      if (!item || (req.visible_secs ?? 0) < 1) {
        return { item_id: req.item_id, recorded: false };
      }
      const date = req.date || today;
      const key = `${date}:${req.item_id}`;
      if (exposureKeys.has(key)) {
        return { item_id: req.item_id, recorded: false };
      }
      exposureKeys.add(key);
      item.exposed_at = new Date().toISOString();
      return { item_id: req.item_id, recorded: true };
    },

    async recordWidgetClick(itemId) {
      const item = previewFeed.find((i) => i.id === itemId);
      if (!item) return false;
      const changed = !item.widget_clicked;
      item.widget_clicked = true;
      if (!item.clicked_at) item.clicked_at = new Date().toISOString();
      // Keep main-window read_state strictly isolated (do not mutate read_state or emit gui_feed_read_state).
      return changed;
    },

    async recordReadingProgress(req) {
      const item = previewFeed.find((i) => i.id === req.item_id);
      if (!item) {
        throw new Error(`未找到文章：${req.item_id}`);
      }
      if (!req.window_focused || !req.page_visible) {
        return buildFeedbackResult(item, false, false, false, false, null);
      }
      const nextDwell = Math.max(item.dwell_secs ?? 0, req.dwell_secs ?? 0);
      const nextScroll = Math.max(item.scroll_progress ?? 0, req.scroll_progress ?? 0);
      item.dwell_secs = nextDwell;
      item.scroll_progress = nextScroll;
      const threshold = Math.max(15, (req.estimated_read_secs ?? 60) * 0.3);
      const crossedEffective =
        !item.effective_read && (nextDwell >= threshold || nextScroll >= 0.6);
      if (crossedEffective) {
        item.effective_read = true;
        item.read_state = readStateFromVote(item);
        effectiveInteractionsSincePersona += 1;
        emitLocalEvent("gui_feed_read_state", { item_id: item.id, read_state: item.read_state });
        const poolOrder = item.in_pool ? applyFeedbackAdjustmentAndReorder(item) : null;
        return buildFeedbackResult(
          item,
          true,
          true,
          Boolean(poolOrder),
          (item.score_info_gain ?? 0) >= 0.75,
          poolOrder
        );
      }
      return buildFeedbackResult(item, true, false, false, false, null);
    },

    async submitFeedback(req) {
      const item = previewFeed.find((i) => i.id === req.item_id);
      if (!item) {
        throw new Error(`未找到文章：${req.item_id}`);
      }
      const prevVote = item.vote_state;
      let nextVote: VoteStateDto | null = prevVote;
      if (req.action === "like" || req.action === "dislike" || req.action === "not_interested" || req.action === "disagree") {
        nextVote = req.action;
      } else if (req.action === "clear_vote") {
        nextVote = null;
      } else if (req.action === "bookmark") {
        item.bookmarked_in_app = true;
      } else if (req.action === "unbookmark") {
        item.bookmarked_in_app = false;
      } else if (req.action === "click") {
        if (!item.clicked_at) item.clicked_at = new Date().toISOString();
      }
      item.vote_state = nextVote;
      item.read_state = readStateFromVote(item);
      if (req.action !== "click" && req.action !== "clear_vote" && req.action !== "unbookmark") {
        effectiveInteractionsSincePersona += 1;
      }
      emitLocalEvent("gui_feed_read_state", { item_id: item.id, read_state: item.read_state });
      const poolOrder = item.in_pool ? applyFeedbackAdjustmentAndReorder(item) : null;
      const wikiEnqueued = req.action === "like" || req.action === "disagree";
      return buildFeedbackResult(item, true, true, Boolean(poolOrder), wikiEnqueued, poolOrder);
    },

    async listBlockRules(kind) {
      if (!kind) return previewBlockRules.map((r) => ({ ...r }));
      return previewBlockRules.filter((r) => r.kind === kind).map((r) => ({ ...r }));
    },

    async addBlockRule(req) {
      const normalized = req.value.trim();
      const existing = previewBlockRules.find(
        (r) => r.kind === req.kind && r.value.toLowerCase() === normalized.toLowerCase()
      );
      if (existing) return { ...existing };
      const rule: BlockRuleDto_Serialize = {
        id: `blk-${Date.now()}-${previewBlockRules.length + 1}`,
        kind: req.kind,
        value: normalized,
        label: req.label ?? null,
        created_at: new Date().toISOString(),
      };
      previewBlockRules = [...previewBlockRules, rule];
      return { ...rule };
    },

    async removeBlockRule(id) {
      const before = previewBlockRules.length;
      previewBlockRules = previewBlockRules.filter((r) => r.id !== id);
      return previewBlockRules.length !== before;
    },

    async hydrateItem(req) {
      const item = previewFeed.find((i) => i.id === req.item_id);
      const extra = req.parse_arxiv_pdf
        ? "\n\n[PDF 深度解析摘要]\nSection 3 对比了单层摘要与四层分区在 180 天滚动更新中的误差累积曲线。"
        : "\n\n[全文补全内容]\n已完成正文抓取并更新本地缓存。";
      const full = (item?.raw_text ?? "") + extra;
      if (item) {
        item.raw_text = full;
        item.full_text_fetched = true;
      }
      return {
        item_id: req.item_id,
        full_text: full,
        full_text_fetched: true,
        char_count: full.length,
        translated_title: item?.translated_title ?? null,
        translated_text: item?.translated_text ?? null,
        can_translate: Boolean(item?.can_translate),
      };
    },

    async loadComments() {
      return [];
    },

    async wikiList(req) {
      return Object.values(previewWikiPages)
        .filter((p) => !req.page_type || p.page_type === req.page_type)
        .filter((p) => !req.direction || p.directions.includes(req.direction))
        .slice(0, req.limit ?? 500)
        .map((p) => ({
          id: p.id,
          path: p.path,
          page_type: p.page_type,
          title: p.title,
          directions: p.directions,
          confidence: p.confidence,
          updated_at: p.updated_at,
          source_count: p.sources.length,
        }));
    },

    async wikiRead(pageId) {
      return previewWikiPages[pageId] ?? Object.values(previewWikiPages)[0];
    },

    async wikiSearch(req) {
      const q = req.query.trim().toLowerCase();
      return Object.values(previewWikiPages)
        .filter((p) => !q || p.title.toLowerCase().includes(q) || p.markdown.toLowerCase().includes(q))
        .slice(0, req.limit ?? 12)
        .map((p, idx) => ({
          id: p.id,
          path: p.path,
          page_type: p.page_type,
          title: p.title,
          snippet: p.markdown.replace(/[#`*]/g, "").slice(0, 120),
          score: Number((1 - idx * 0.12).toFixed(2)),
        }));
    },

    async wikiGraph() {
      const nodes = Object.values(previewWikiPages).map((p) => ({
        id: p.id,
        title: p.title,
        page_type: p.page_type,
        confidence: p.confidence,
      }));
      const edges = Object.values(previewWikiPages).flatMap((p) =>
        p.links.map((l) => ({ source: p.id, target: l.target, relation: l.relation }))
      );
      return { nodes, edges };
    },

    async wikiHistory() {
      return [
        {
          oid: "a4f81c2e901234567890abcdef1234567890abcd",
          short_oid: "a4f81c2",
          summary: "wiki(evolve): 补充 180 天四层认知隔离对照实验证据 [S2]",
          timestamp: `${today}T07:15:00Z`,
          author: "WikiUpdater",
          files_changed: ["claims/epistemic-separation.md"],
          diff: "@@ -1,2 +1,3 @@\n+## 客观事实 [FACT]\n+- 隔离四层认知边界降低立场漂移 64% [S2]。",
        },
      ];
    },

    async corpusSearch(req) {
      const q = req.query.trim().toLowerCase();
      const hits = [
        {
          id: "doc-ppt-guide",
          path: "personal/think/PPT写作风格指导方针与结构规范.md",
          title: "PPT写作风格指导方针与结构规范.md",
          format: "md",
          origin: "watched_dir" as const,
          snippet: "每页仅保留一个核心主张，标题即结论；避免信息堆砌。",
          word_count: 1420,
          status: "active" as const,
        },
      ];
      return hits
        .filter((h) => !q || h.title.toLowerCase().includes(q) || h.snippet.toLowerCase().includes(q))
        .slice(0, req.limit ?? 10);
    },

    async uploadPersonalDoc(req) {
      return {
        doc_id: `doc-up-${Date.now()}`,
        stored_path: `<data_dir>/uploads/${req.file_name}`,
        title: req.file_name.replace(/\.[^.]+$/, ""),
        word_count: (req.content_text ?? "").length,
        wiki_enqueued: true,
      };
    },

    async piSendMessage(req) {
      const sessionId = req.session_id || `sess-${Date.now()}`;
      const turnId = `turn-${Date.now()}`;
      const feedRef = req.references?.find((r) => r.kind === "feed");
      const existing = previewSessions.find((s) => s.session_id === sessionId);
      if (!existing) {
        const title = feedRef
          ? `追问：${feedRef.title}`.slice(0, 36)
          : req.message.slice(0, 26);
        previewSessions.unshift({
          session_id: sessionId,
          title,
          mode: req.mode,
          updated_at: new Date().toISOString(),
          message_count: 1,
          active_skill: req.message.startsWith("/skill:")
            ? req.message.split(/\s+/)[0].replace("/skill:", "")
            : null,
        });
      } else {
        existing.message_count += 1;
        existing.updated_at = new Date().toISOString();
      }
      setTimeout(() => {
        emitLocalEvent("pi_chat_event", {
          session_id: sessionId,
          turn_id: turnId,
          kind: "delta",
          text: feedRef
            ? `已结合文章《${feedRef.title}》与你的知识库 [W:claims/epistemic-separation]，围绕「${req.message}」的拆解已就绪。`
            : `结合你的知识库 [W:claims/epistemic-separation]，关于「${req.message}」的推演已就绪。`,
        });
        emitLocalEvent("pi_chat_event", { session_id: sessionId, turn_id: turnId, kind: "done" });
      }, 150);
      return { session_id: sessionId, turn_id: turnId };
    },

    async piAbortSession() {
      return null;
    },

    async piListSkills() {
      return previewSkills;
    },

    async piListSessions(_previewOnly, sessionId) {
      return previewSessions.filter((s) => !sessionId || s.session_id === sessionId);
    },

    async piConfirmEvolution() {
      return {
        commit_oid: "e8c92f1",
        touched_pages: ["claims/epistemic-separation.md"],
      };
    },

    async piRespondApproval() {
      return null;
    },

    async studioListProjects(detailIds) {
      const ids = detailIds ?? [];
      return previewProjects.map((p, i) =>
        ids.includes(p.id) || (!ids.length && i === 0)
          ? p
          : { ...p, blueprint: null, draft_md: "", pptx_outline: [], pptx_slide_summaries: [] }
      );
    },

    async studioCreateDocBlueprint(req) {
      const project: StudioProject_Serialize = {
        id: `proj-${Date.now()}`,
        topic: req.topic,
        output_kind: req.output_kind,
        pi_session_id: null,
        blueprint: {
          thesis: `围绕「${req.topic}」建立可证伪分析框架。`,
          methodology_lenses: ["第一性原理", "二阶效应"],
          sections: [
            {
              id: "s1",
              heading: "一、问题定义与约束",
              key_points: ["明确边界条件"],
              citations:
                req.source_wiki_ids && req.source_wiki_ids.length
                  ? req.source_wiki_ids
                  : ["W:claims/epistemic-separation"],
            },
          ],
          counter_arguments: ["需检验在团队协作场景下的适用边界。"],
          references: [{ id: "W1", label: "四层认知边界", locator: "claims/epistemic-separation.md" }],
        },
        draft_md: "",
        pptx_phase: null,
        pptx_outline: [],
        pptx_path: null,
        pptx_slide_summaries: [],
        last_export_path: null,
        updated_at: new Date().toISOString(),
      };
      previewProjects.unshift(project);
      return project;
    },

    async studioGenerateDocDraft(req) {
      const proj = previewProjects.find((p) => p.id === req.project_id);
      const full = `# ${proj?.topic ?? "未命名文稿"}\n\n> 核心论点：${req.blueprint.thesis}\n`;
      if (proj) {
        proj.blueprint = req.blueprint;
        proj.draft_md = full;
        proj.updated_at = new Date().toISOString();
      }
      setTimeout(() => {
        emitLocalEvent("studio_event", { project_id: req.project_id, kind: "doc_delta", text: full });
        emitLocalEvent("studio_event", { project_id: req.project_id, kind: "doc_done" });
      }, 150);
      return null;
    },

    async studioExportDoc(req) {
      const out = req.output_path || `<data_dir>/exports/${req.project_id}.${req.format}`;
      const proj = previewProjects.find((p) => p.id === req.project_id);
      if (proj) proj.last_export_path = out;
      return { project_id: req.project_id, format: req.format, output_path: out };
    },

    async studioStartPptx(req) {
      const projectId = req.project_id || `proj-ppt-${Date.now()}`;
      const sessionId = `sess-ppt-${Date.now()}`;
      return { project_id: projectId, session_id: sessionId, phase: req.phase };
    },

    async getProfile() {
      return structuredClone(previewProfile);
    },

    async saveProfile(profile) {
      previewProfile = {
        ...previewProfile,
        ...structuredClone(profile),
        pending_suggestions: profile.pending_suggestions.map((s) => ({
          ...structuredClone(s),
          reason: s.reason ?? undefined,
          detail_json: s.detail_json ?? "{}",
        })),
      };
      return structuredClone(previewProfile);
    },

    async resolveProfileSuggestion(req) {
      previewProfile = {
        ...previewProfile,
        pending_suggestions: previewProfile.pending_suggestions.filter(
          (s) => s.id !== req.suggestion_id
        ),
      };
      return structuredClone(previewProfile);
    },

    async getInterests() {
      return structuredClone(previewInterests);
    },

    async saveInterests(interests) {
      previewInterests = {
        ...previewInterests,
        ...structuredClone(interests),
        custom_keywords: interests.custom_keywords ?? previewInterests.custom_keywords,
      };
      return structuredClone(previewInterests);
    },

    async acceptInterestCandidate(req) {
      const cand = previewInterests.pending_candidates.find((c) => c.id === req.candidate_id);
      if (cand && req.accept) {
        const targetDir =
          previewInterests.directions.find(
            (d) => d.id === (req.direction_id || cand.suggested_direction_id)
          ) ?? previewInterests.directions[0];
        if (targetDir) {
          targetDir.nodes.push({
            id: `node-${Date.now()}`,
            name: cand.proposed_name,
            origin: "discovered",
          });
        }
      }
      previewInterests.pending_candidates = previewInterests.pending_candidates.filter(
        (c) => c.id !== req.candidate_id
      );
      return structuredClone(previewInterests);
    },

    async listPersonaVersions(limit) {
      const sorted = [...previewPersonaVersions].sort((a, b) => b.version - a.version);
      return sorted.slice(0, limit ?? MAX_RETAINED_VERSIONS).map((v) => ({ ...v }));
    },

    async diffPersonaVersions(fromVersion, toVersion) {
      const from = previewPersonaVersions.find((v) => v.version === fromVersion);
      const to = previewPersonaVersions.find((v) => v.version === toVersion);
      return computeLineDiff(fromVersion, toVersion, from?.content_md ?? "", to?.content_md ?? "");
    },

    async rollbackPersonaVersion(version) {
      const target = previewPersonaVersions.find((v) => v.version === version);
      if (!target) {
        throw new Error(`未找到兴趣画像版本 v${version}`);
      }
      previewPersonaVersions = previewPersonaVersions.map((v) => ({
        ...v,
        is_active: v.version === version,
      }));
      const active = previewPersonaVersions.find((v) => v.version === version)!;
      return { ...active };
    },

    async listProfileRuleVersions(profileId, limit) {
      const list = previewProfileRuleVersions[profileId] ?? [];
      return [...list]
        .sort((a, b) => b.version - a.version)
        .slice(0, limit ?? MAX_RETAINED_VERSIONS)
        .map((v) => ({ ...v }));
    },

    async diffProfileRuleVersions(profileId, fromVersion, toVersion) {
      const list = previewProfileRuleVersions[profileId] ?? [];
      const from = list.find((v) => v.version === fromVersion);
      const to = list.find((v) => v.version === toVersion);
      return computeLineDiff(fromVersion, toVersion, from?.rules_md ?? "", to?.rules_md ?? "");
    },

    async rollbackProfileRuleVersion(profileId, version) {
      const list = previewProfileRuleVersions[profileId] ?? [];
      const target = list.find((v) => v.version === version);
      if (!target) {
        throw new Error(`未找到 ${profileId} 个性化评分规则版本 v${version}`);
      }
      previewProfileRuleVersions[profileId] = list.map((v) => ({
        ...v,
        is_active: v.version === version,
      }));
      return { ...previewProfileRuleVersions[profileId].find((v) => v.version === version)! };
    },

    async triggerPersonaEvolution() {
      const nextVer =
        previewPersonaVersions.reduce((max, v) => Math.max(max, v.version), 0) + 1;
      const now = new Date().toISOString();
      const newPersona: InterestPersonaVersionDto_Serialize = {
        version: nextVer,
        content_md: `# 兴趣画像 v${nextVer}\n\n## 长期兴趣\n- Local-First 软件架构\n- 个人知识库与 Agent 记忆隔离\n## 最新演化\n- 基于近阶段 ${effectiveInteractionsSincePersona} 篇有效交互更新`,
        structured_json: JSON.stringify({
          version: nextVer,
          effective_n: effectiveInteractionsSincePersona,
        }),
        effective_n_baseline: effectiveInteractionsSincePersona,
        trigger_reason: "manual",
        is_active: true,
        created_at: now,
      };
      previewPersonaVersions = [
        ...previewPersonaVersions.map((v) => ({ ...v, is_active: false })),
        newPersona,
      ].slice(-MAX_RETAINED_VERSIONS);

      const evolvedRules: ProfileScoringRuleVersionDto[] = [];
      for (const profile of previewContentProfiles.profiles) {
        const existing = previewProfileRuleVersions[profile.id] ?? [];
        const nextRuleVer = existing.reduce((max, v) => Math.max(max, v.version), 0) + 1;
        const newRule: ProfileScoringRuleVersionDto = {
          profile_id: profile.id,
          version: nextRuleVer,
          rules_md: `- 演化规则 v${nextRuleVer}：优先高信息增量与可复现数据，压制重复话题。`,
          effective_n_baseline: effectiveInteractionsSincePersona,
          trigger_reason: "manual",
          is_active: true,
          created_at: now,
        };
        previewProfileRuleVersions[profile.id] = [
          ...existing.map((v) => ({ ...v, is_active: false })),
          newRule,
        ].slice(-MAX_RETAINED_VERSIONS);
        evolvedRules.push({ ...newRule });
      }

      const baseline = effectiveInteractionsSincePersona;
      effectiveInteractionsSincePersona = 0;
      return {
        persona: { ...newPersona },
        profile_rules: evolvedRules,
        effective_n_baseline: baseline,
        feedback_items_count: previewFeed.filter((i) => i.vote_state || i.effective_read).length,
      };
    },

    async getRecommenderEffectiveness(endDate): Promise<RecommenderEffectivenessResponse> {
      const targetEnd = endDate || today;
      return {
        last_7_days: createDailyEffectiveness(targetEnd, 7),
        last_30_days: createDailyEffectiveness(targetEnd, 30),
      };
    },

    async getMethodology() {
      return { ...previewMethodology };
    },

    async saveMethodology(contentMd) {
      previewMethodology = { content_md: contentMd, updated_at: new Date().toISOString() };
      return { ...previewMethodology };
    },

    async getSettings() {
      return structuredClone(previewSettings);
    },

    async themePreference(theme) {
      if (theme) {
        previewSettings.theme = theme;
        emitLocalEvent("ui_prefs_updated", currentUiPrefs());
      }
      return previewSettings.theme;
    },

    async getUiAppearance() {
      return currentUiPrefs();
    },

    async updateUiAppearance(req) {
      if (req.theme != null) previewSettings.theme = req.theme;
      if (req.locale != null) previewLocale = req.locale;
      if (req.tray_enabled != null) previewSettings.tray_enabled = req.tray_enabled;
      if (req.desktop_widget_enabled != null) {
        previewSettings.desktop_widget_enabled = req.desktop_widget_enabled;
      }
      if (req.ui_font_family != null) previewSettings.ui_font_family = req.ui_font_family;
      if (req.ui_font_size != null) {
        previewSettings.ui_font_size = Math.min(18, Math.max(11, req.ui_font_size));
      }
      if (req.widget_font_family != null) {
        previewSettings.widget_font_family = req.widget_font_family;
      }
      if (req.widget_font_size != null) {
        previewSettings.widget_font_size = Math.min(24, Math.max(11, req.widget_font_size));
      }
      if (req.widget_feed_mode != null) {
        previewSettings.widget_feed_mode =
          req.widget_feed_mode === "recommended" ? "recommended" : "all";
      }
      if (req.widget_page_interval_secs != null) {
        previewSettings.widget_page_interval_secs = Math.min(
          300,
          Math.max(2, Math.round(req.widget_page_interval_secs))
        );
      }
      if (req.reset_widget_bounds) {
        previewWidgetBounds = { x: null, y: null, width: 360, height: 438 };
      }
      const { minWidth, minHeight } = computeWidgetMinSize(previewSettings.widget_font_size ?? 14);
      previewWidgetBounds.width = Math.max(minWidth, previewWidgetBounds.width);
      previewWidgetBounds.height = Math.max(minHeight, previewWidgetBounds.height);
      const snapshot = currentUiPrefs();
      emitLocalEvent("ui_prefs_updated", snapshot);
      return snapshot;
    },

    async resizeDesktopWidget(req) {
      const { minWidth, minHeight } = computeWidgetMinSize(previewSettings.widget_font_size ?? 14);
      previewWidgetBounds.width = Math.max(minWidth, req.width ?? previewWidgetBounds.width);
      previewWidgetBounds.height = Math.max(minHeight, req.height ?? previewWidgetBounds.height);
      return currentUiPrefs();
    },

    async moveDesktopWidget(req) {
      if (!previewDragAnchor || previewDragAnchor.seq !== req.drag_seq) {
        previewDragAnchor = {
          seq: req.drag_seq,
          x: previewWidgetBounds.x ?? 40,
          y: previewWidgetBounds.y ?? 48,
        };
      }
      const nx = previewDragAnchor.x + (req.dx ?? 0);
      const ny = previewDragAnchor.y + (req.dy ?? 0);
      if (req.persist) {
        previewWidgetBounds.x = nx;
        previewWidgetBounds.y = ny;
        previewDragAnchor = null;
      }
      return currentUiPrefs();
    },

    async openWidgetItemInMain(itemId) {
      const item = previewFeed.find((i) => i.id === itemId);
      if (!item) {
        throw new Error("未找到对应条目");
      }
      item.widget_clicked = true;
      const ev: WidgetOpenItemEvent = {
        item_id: item.id,
        feed_date: item.feed_date || today,
        target_tab: item.is_bookmark
          ? "bookmarks"
          : item.in_pool
            ? "recommended"
            : item.platform.toLowerCase() === "rss"
              ? "all"
              : "active_search",
        platform: item.platform,
      };
      emitLocalEvent("widget_open_feed_item", ev);
      return ev;
    },

    async markFeedItemReadQuiet(itemId, widgetOnly) {
      const item = previewFeed.find((i) => i.id === itemId);
      if (!item) return false;
      if (widgetOnly) {
        if (item.widget_clicked) return false;
        item.widget_clicked = true;
        return true;
      }
      if (item.read_state !== "unread") return false;
      item.read_state = "read";
      emitLocalEvent("widget_item_read", itemId);
      return true;
    },

    async saveSettings(settings) {
      const splitDeeplxUrls = (raw: string[] | null | undefined): string[] =>
        (raw ?? [])
          .flatMap((s) => s.split(/[,\n]/))
          .map((s) => s.trim())
          .filter(Boolean);
      const allShareOriginWith = (next: string[], prev: string[]): boolean => {
        if (next.length === 0 || prev.length === 0) return false;
        try {
          const prevOrigins = new Set(prev.map((u) => new URL(u).origin));
          return next.every((u) => prevOrigins.has(new URL(u).origin));
        } catch {
          return false;
        }
      };

      const incoming = structuredClone(settings);
      const normalizedDeeplxUrls = splitDeeplxUrls(incoming.deeplx_urls);
      const hasNewDeeplxToken = Boolean(incoming.deeplx_token_input?.trim());
      const deeplxTokenConfigured = hasNewDeeplxToken
        ? true
        : normalizedDeeplxUrls.length > 0 &&
            allShareOriginWith(normalizedDeeplxUrls, previewSettings.deeplx_urls)
          ? Boolean(previewSettings.deeplx_token_configured)
          : false;
      const clamped: SettingsConfig_Serialize = {
        ...previewSettings,
        ...incoming,
        rss_feeds: incoming.rss_feeds.map((f) => ({
          ...f,
          category: f.category ?? null,
          last_sync_at: f.last_sync_at ?? null,
          last_error: f.last_error ?? null,
          profile_route: f.profile_route ?? null,
        })),
        active_search_platforms: incoming.active_search_platforms.map((p) => ({
          ...p,
          profile_route: p.profile_route ?? null,
        })),
        bookmark_platforms: incoming.bookmark_platforms.map((p) => ({
          ...p,
          profile_route: p.profile_route ?? null,
        })),
        bookmark_platform_stats: (
          incoming.bookmark_platform_stats ?? previewSettings.bookmark_platform_stats
        ).map((s) => ({
          ...s,
          remote_total: s.remote_total ?? null,
        })),
        max_bookmarks_per_platform: Math.max(1, Math.min(500, incoming.max_bookmarks_per_platform)),
        recommendation: incoming.recommendation
          ? {
              prefilter_budget_k:
                incoming.recommendation.prefilter_budget_k ??
                previewSettings.recommendation.prefilter_budget_k,
              rerank_budget_m: incoming.recommendation.rerank_budget_m,
              rank_weights: {
                ...previewSettings.recommendation.rank_weights,
                ...incoming.recommendation.rank_weights,
              },
              feedback_weights: {
                ...previewSettings.recommendation.feedback_weights,
                ...incoming.recommendation.feedback_weights,
              },
            }
          : previewSettings.recommendation,
        llm_api_key_configured: incoming.llm_api_key_configured || Boolean(incoming.llm_api_key_input),
        asr_api_key_configured: incoming.asr_api_key_configured || Boolean(incoming.asr_api_key_input),
        llm_api_key_input: undefined,
        asr_api_key_input: undefined,
        local_llm_api_key_input: undefined,
        local_asr_api_key_input: undefined,
        local_llm_last_error: incoming.local_llm_last_error ?? undefined,
        local_asr_last_error: incoming.local_asr_last_error ?? undefined,
        deeplx_urls: normalizedDeeplxUrls,
        deeplx_token_configured: deeplxTokenConfigured,
        deeplx_token_input: undefined,
        free_service_health: {
          ...previewSettings.free_service_health,
          ...(incoming.free_service_health ?? {}),
          deeplx_active: normalizedDeeplxUrls.length > 0,
        },
      };
      previewSettings = clamped;
      return structuredClone(previewSettings);
    },

    async importOpml(req) {
      const matches = [...(req.opml_xml ?? "").matchAll(/xmlUrl="([^"]+)"/g)];
      let added = 0;
      for (const m of matches) {
        const url = m[1];
        if (!previewSettings.rss_feeds.some((f) => f.xml_url === url)) {
          previewSettings.rss_feeds.push({
            id: `rss-${Date.now()}-${added}`,
            title: url.replace(/^https?:\/\//, "").slice(0, 36),
            xml_url: url,
            category: "Imported",
            enabled: true,
            last_sync_at: null,
            last_error: null,
            profile_route: null,
          });
          added += 1;
        }
      }
      return { imported_count: added, total_feeds: previewSettings.rss_feeds.length };
    },

    async testApiConnectivity(req) {
      const isLocal = req?.target_tier === "local";
      return {
        llm_ok: true,
        llm_latency_ms: isLocal ? (req?.llm_model ? 65 : null) : 420,
        llm_message: isLocal
          ? req?.llm_model
            ? `本地 ${req.llm_model} 响应正常`
            : "未配置（自动使用外部模型）"
          : `${req?.llm_model?.trim() || previewSettings.llm_model} 响应正常`,
        asr_ok: true,
        asr_latency_ms: isLocal ? (req?.asr_model ? 48 : null) : 280,
        asr_message: isLocal
          ? req?.asr_model
            ? `本地 ${req.asr_model} 响应正常`
            : "未配置（自动使用外部模型）"
          : `${req?.asr_model?.trim() || previewSettings.asr_model} 鉴权正常`,
        embedder_ok: true,
        embedder_latency_ms: 14,
        embedder_message: "本地 CPU 向量编码器就绪：blink-multilingual-64M-int8（256维）",
      };
    },

    async testFreeServices(req) {
      const draftUrls = (req?.deeplx_urls ?? previewSettings.deeplx_urls)
        .flatMap((s) => s.split(/[,\n]/))
        .map((s) => s.trim())
        .filter(Boolean);
      const useDeeplx = draftUrls.length > 0;
      const llmEnabled = previewSettings.free_llm_fallback_enabled;
      return {
        translate_ok: true,
        translate_latency_ms: useDeeplx ? 92 : 185,
        translate_tier: useDeeplx ? "tier1" : "tier2",
        translate_provider: useDeeplx ? "self_hosted_deeplx" : "google_translate",
        translate_message: useDeeplx
          ? `自建 DeepLX 响应正常（${draftUrls[0]}）`
          : "免费网页翻译引擎响应正常",
        llm_ok: llmEnabled,
        llm_latency_ms: llmEnabled ? 310 : null,
        llm_tier: llmEnabled ? "primary" : null,
        llm_provider: llmEnabled ? "free_ai" : null,
        llm_message: llmEnabled ? "免费 LLM 主力池响应正常" : "已关闭免费 LLM 兜底",
      };
    },

    async discoverFreeLlmEndpoints() {
      const health = structuredClone(previewSettings.free_service_health);
      return {
        not_modified: false,
        candidates_found: 12,
        probed_count: 4,
        active_count: health.free_llm_discovered_count,
        health,
      };
    },

    async resetFreeServiceCooldowns() {
      previewSettings = {
        ...previewSettings,
        free_service_health: {
          ...previewSettings.free_service_health,
          free_translate_available_count: 21,
          free_translate_cooling_count: 0,
          free_llm_available_count: 7,
          free_llm_cooling_count: 0,
        },
      };
      return structuredClone(previewSettings.free_service_health);
    },

    async checkChromeBridge() {
      return {
        connected: true,
        endpoint: "http://127.0.0.1:19825",
        extension_version: "1.4.2",
        diting_running: true,
        diting_version: "0.18.2",
        diting_source: "bundled",
        extension_connected: true,
        diting_auto_update: previewSettings.diting_auto_update,
        platforms: [
          { platform: "twitter", logged_in: true, account_hint: "@dfbb", message: "会话有效" },
          { platform: "zhihu", logged_in: true, account_hint: "知乎已登录", message: "会话有效" },
          { platform: "weibo", logged_in: false, account_hint: null, message: "需要登录微博以同步收藏" },
          { platform: "reddit", logged_in: true, account_hint: "u/dfbb", message: "会话有效" },
        ],
        checked_at: new Date().toISOString(),
      };
    },

    async checkDitingUpdate() {
      return {
        current_version: "0.18.2",
        latest_version: "0.18.2",
        update_available: false,
        applied: false,
        hot_swapped: false,
        message: "当前已是最新版本 v0.18.2",
      };
    },

    async triggerPlatformLogin(req) {
      return {
        platform: req.platform,
        started: true,
        logged_in: true,
        message: `已在 Chrome 打开 ${req.platform} 登录页并刷新登录态`,
      };
    },

    async listJobRuns() {
      return [
        {
          id: "job-102",
          job_kind: "daily_sync",
          started_at: `${today}T07:00:02Z`,
          finished_at: `${today}T07:05:44Z`,
          status: "succeeded",
          stats_summary: "RSS 119 源 + 6 平台搜索 + 4 平台收藏，去重后 29 条，入选池 3 条",
          error_summary: null,
        },
        {
          id: "job-101",
          job_kind: "wiki_evolve",
          started_at: `${today}T07:14:50Z`,
          finished_at: `${today}T07:15:12Z`,
          status: "succeeded",
          stats_summary: "更新 1 篇 Wiki 页面，提交 git2 commit a4f81c2",
          error_summary: null,
        },
      ];
    },

    async openExternalPath(req) {
      if (
        typeof window !== "undefined" &&
        (req.target.startsWith("http://") || req.target.startsWith("https://"))
      ) {
        window.open(req.target, "_blank", "noopener,noreferrer");
      }
      return null;
    },

    async pickDirectory() {
      return null;
    },

    async syncSocialBookmarks(req) {
      return {
        fetched_count: 12,
        total_bookmarks: 42,
        bridge_connected: true,
        interest_gen_enqueued: true,
        interest_gen_queued_behind_active: false,
        message: req?.reset_existing
          ? "已清空旧收藏并重新抓取 12 条收藏（累计 42 条）"
          : "已抓取 12 条新收藏（累计 42 条）",
      };
    },

    async getStorageDirectories() {
      return structuredClone(previewStorageDirs);
    },

    async updateStorageDirectory(req) {
      const trimmed = req.new_path?.trim() || null;
      const nextPath = trimmed ?? previewStorageDirs.default_path;
      const isCustom = Boolean(trimmed && trimmed !== previewStorageDirs.default_path);
      previewStorageDirs = {
        ...previewStorageDirs,
        current_path: nextPath,
        is_custom: isCustom,
        subdirectories: buildPreviewSubdirectories(nextPath),
      };
      const movedItemsCount = req.move_existing_contents ? 12 : 0;
      return {
        directories: structuredClone(previewStorageDirs),
        app_status: {
          initialized: true,
          interests_ready: previewInterests.directions.some((d) => d.nodes.length > 0),
          interest_gen_running: false,
          interest_gen_queued: 0,
          interest_gen_stage: null,
          data_dir: previewStorageDirs.current_path,
          corpus_count: 67,
          wiki_page_count: Object.keys(previewWikiPages).length,
          unread_feed_count: previewFeed.filter((i) => !i.is_bookmark && i.read_state === "unread").length,
          syncing: false,
          sync_stage: null,
          sync_progress_pct: null,
          active_search_running: false,
          active_search_stage: null,
          active_search_progress_pct: null,
          bookmark_sync_running: false,
          bookmark_sync_stage: null,
          bookmark_sync_progress_pct: null,
          persona_evolve_running: false,
          active_persona_version:
            previewPersonaVersions.find((v) => v.is_active)?.version ?? null,
          effective_interactions_since_persona: effectiveInteractionsSincePersona,
          next_scheduled_sync: "明日 07:00",
          last_sync_at: `${today}T07:06:00Z`,
          chrome_bridge_connected: true,
          diting_running: true,
          diting_version: "0.18.2",
          diting_source: "bundled",
          extension_connected: true,
          chrome_unauthenticated_platforms: [],
          pending_chrome_disconnect_dialog: false,
          content_translation: createDefaultTranslationStatus(),
        },
        settings: structuredClone(previewSettings),
        moved_items_count: movedItemsCount,
        requires_restart: previewStorageDirs.requires_restart,
        restarting: Boolean(previewStorageDirs.requires_restart && req.restart_if_needed),
        message: req.move_existing_contents
          ? `已将数据主目录切换至 ${nextPath}（已迁移 ${movedItemsCount} 项内容）`
          : `已将数据主目录切换至 ${nextPath}（未移动原目录内容）`,
      };
    },

    async restartApp() {
      if (typeof window !== "undefined") window.location.reload();
      return null;
    },

    async listBookmarkTree(req) {
      const q = req.query?.trim().toLowerCase() ?? "";
      return previewFeed
        .filter((i) => i.is_bookmark && i.vote_state !== "dislike")
        .filter((i) => {
          if (!q) return true;
          return (
            i.title.toLowerCase().includes(q) ||
            (i.translated_title?.toLowerCase().includes(q) ?? false) ||
            i.summary_md.toLowerCase().includes(q) ||
            i.raw_text.toLowerCase().includes(q) ||
            (i.author?.toLowerCase().includes(q) ?? false)
          );
        })
        .map((i) => ({
          id: i.id,
          platform: i.platform,
          title: i.title,
          translated_title: i.translated_title,
          author: i.author,
          published_at: i.published_at,
          fetched_at: i.fetched_at,
          read_state: i.read_state,
        }));
    },

    async getFeedItemDetail(req) {
      const found = previewFeed.find((i) => i.id === req.item_id);
      if (!found) {
        throw new Error("未找到对应条目");
      }
      return { ...found };
    },

    async getItemFilterLog(req) {
      const found = req.item_id ? previewFeed.find((i) => i.id === req.item_id) : null;
      return {
        found: Boolean(found && !found.is_bookmark),
        log_file_path: found ? `<data_dir>/filter-logs/rss/${today}/${found.id}.json` : null,
        item_title: found?.title ?? null,
        canonical_url: found?.canonical_url ?? req.canonical_url ?? null,
        runs:
          found && !found.is_bookmark
            ? [
                {
                  run_id: "run-preview-1",
                  track: found.platform === "rss" ? "rss" : "active-search",
                  started_at: `${today}T07:02:00Z`,
                  feed_date: found.feed_date ?? today,
                  item_id: found.id,
                  final_outcome: found.in_pool ? "selected" : "filtered",
                  final_reason: found.recommend_reason,
                  final_profile_id: found.profile_id,
                  final_rank_score: found.rank_score,
                  log_file_path: `<data_dir>/filter-logs/rss/${today}/${found.id}.json`,
                  steps: [
                    {
                      stage: "prefilter",
                      stage_label: "向量初筛",
                      outcome: "pass",
                      algorithm: "blink-multilingual-64M-int8",
                      model: "blink-multilingual-64M-int8",
                      scores: [
                        {
                          key: "local_interest",
                          label: "本地兴趣分",
                          value: String(found.score_local_interest ?? 0),
                        },
                      ],
                      reason: "进入当日初筛预算 K",
                      prompt_system: null,
                      prompt_user: null,
                      raw_output: null,
                      batch_ref: null,
                      retried: false,
                      batch_error: null,
                      duration_ms: 12,
                      recorded_at: `${today}T07:02:01Z`,
                    },
                  ],
                },
              ]
            : [],
      };
    },

    async clearFetchedFeed() {
      const before = previewFeed.length;
      previewFeed = previewFeed.filter((i) => i.is_bookmark || i.platform !== "rss");
      const deleted_items = before - previewFeed.length;
      previewSettings = {
        ...previewSettings,
        rss_feeds: previewSettings.rss_feeds.map((f) => ({
          ...f,
          last_sync_at: null,
          last_error: null,
        })),
      };
      emitLocalEvent("rss_feed_cleared", null);
      return {
        deleted_items,
        reset_rss_sources: previewSettings.rss_feeds.length,
      };
    },

    async clearFetchedActiveSearch() {
      const before = previewFeed.length;
      previewFeed = previewFeed.filter((i) => i.is_bookmark || i.platform === "rss");
      return { deleted_items: before - previewFeed.length };
    },

    async triggerActiveSearch() {
      const jobId = `job-search-${Date.now()}`;
      emitLocalEvent("active_search_progress", {
        job_id: jobId,
        stage: "active_search",
        detail: "已启动独立线程执行 6 平台主动搜索…",
        completed: 1,
        total: 2,
      });
      await new Promise((r) => setTimeout(r, 120));
      emitLocalEvent("active_search_progress", {
        job_id: jobId,
        stage: "同步完成",
        detail: "6 平台主动搜索完成：获取 12 条，入池 2 条",
        completed: 1,
        total: 1,
      });
      return {
        job_id: jobId,
        started: true,
        message: "已启动独立线程执行 6 平台主动搜索",
      };
    },

    async listRssDirectoryTree(req) {
      const q = req.query?.trim().toLowerCase() ?? "";
      return previewFeed
        .filter((i) => !i.is_bookmark && i.platform === "rss")
        .filter((i) => {
          if (!q) return true;
          return (
            i.title.toLowerCase().includes(q) ||
            (i.translated_title?.toLowerCase().includes(q) ?? false) ||
            i.raw_text.toLowerCase().includes(q) ||
            (i.author?.toLowerCase().includes(q) ?? false)
          );
        })
        .map((i) => ({
          id: i.id,
          source_id: i.source_id,
          source_title: i.source_title ?? i.author ?? "RSS 订阅",
          source_category: null,
          feed_date: req.date,
          title: i.title,
          translated_title: i.translated_title,
          author: i.author,
          published_at: i.published_at,
          fetched_at: i.fetched_at,
          read_state: i.read_state,
          is_recommended: i.in_pool,
          url: i.canonical_url,
          widget_clicked: i.widget_clicked,
          rank_score: i.rank_score,
        }));
    },

    async translateItem(req) {
      const item = previewFeed.find((i) => i.id === req.item_id);
      if (!item) {
        throw new Error("未找到对应条目");
      }
      const translatedTitle = item.translated_title ?? `${item.title}（中文译文）`;
      const translatedText = item.translated_text ?? `【中文译文预览】\n\n${item.raw_text}`;
      item.translated_title = translatedTitle;
      item.translated_text = translatedText;
      item.full_text_fetched = true;
      return {
        item_id: item.id,
        translated_title: translatedTitle,
        translated_text: translatedText,
        full_text: item.raw_text,
        full_text_fetched: item.full_text_fetched,
      };
    },

    async cancelCollectionTask(req) {
      if (req.task === "cold_start") {
        emitLocalEvent("interest_generation_event", {
          kind: "cancelled",
          stage: "cancelled",
          detail: "已手动中断冷启动/关注点生成",
          completed: 0,
          total: 0,
          queued_count: 0,
          directions_count: previewInterests.directions.length,
          nodes_count:
            previewInterests.custom_keywords.length +
            previewInterests.directions.reduce((sum, d) => sum + d.nodes.length, 0),
          interests_ready:
            previewInterests.custom_keywords.length > 0 ||
            previewInterests.directions.some((d) => d.nodes.length > 0),
        });
      } else if (req.task === "rss_sync") {
        emitLocalEvent("sync_progress", {
          job_id: `cancel-${Date.now()}`,
          stage: "cancelled",
          detail: "已手动中断 RSS 采集",
          completed: 0,
          total: 0,
        });
      } else {
        emitLocalEvent("active_search_progress", {
          job_id: `cancel-${Date.now()}`,
          stage: "cancelled",
          detail: "已手动中断 6 平台主动搜索",
          completed: 0,
          total: 0,
        });
      }
      return {
        task: req.task,
        cancelled: true,
        message: "已发送中断信号",
      };
    },

    async clearGeneratedProfileAndWiki() {
      const preserved = previewInterests.custom_keywords.length;
      previewInterests = {
        custom_keywords: previewInterests.custom_keywords,
        directions: [],
        pending_candidates: [],
      };
      previewProfile = {
        worldview: [],
        stances: [],
        criteria: [],
        writing_style: { tone: "", structure_preferences: [], ppt_guidelines: "", excerpts: [] },
        pending_suggestions: [],
      };
      return {
        cleared_watched_docs: 0,
        preserved_custom_keywords: preserved,
      };
    },

    async dismissChromeDisconnectDialog() {
      return null;
    },

    async listContentProfiles() {
      return structuredClone(previewContentProfiles);
    },

    async saveContentProfile(req) {
      previewContentProfiles = {
        ...previewContentProfiles,
        profiles: previewContentProfiles.profiles.map((p) =>
          p.id === req.id
            ? {
                ...p,
                origin: p.origin === "builtin" ? "override" : p.origin,
                match_md: req.match_md,
                analysis_md: req.analysis_md,
                enrichment_md: req.enrichment_md,
              }
            : p
        ),
      };
      return structuredClone(previewContentProfiles);
    },

    async cloneContentProfile(sourceId, newId, newName) {
      const source = previewContentProfiles.profiles.find((p) => p.id === sourceId);
      if (!source) {
        throw new Error(`未找到源 Profile：${sourceId}`);
      }
      if (previewContentProfiles.profiles.some((p) => p.id === newId)) {
        throw new Error(`Profile ID 已存在：${newId}`);
      }
      let nextDef = source.definition_json;
      try {
        const parsed = JSON.parse(source.definition_json) as Record<string, unknown>;
        parsed.id = newId;
        parsed.name = newName;
        delete parsed.display_names;
        nextDef = JSON.stringify(parsed, null, 2);
      } catch {
        // Keep raw JSON text if preview fixture cannot parse.
      }
      previewContentProfiles = {
        ...previewContentProfiles,
        profiles: [
          ...previewContentProfiles.profiles,
          {
            ...structuredClone(source),
            id: newId,
            name: newName,
            display_name: newName,
            display_names: {},
            origin: "custom",
            definition_json: nextDef,
            rules: { ...source.rules, enabled: true },
          },
        ],
      };
      return structuredClone(previewContentProfiles);
    },

    async deleteContentProfile(id) {
      const target = previewContentProfiles.profiles.find((p) => p.id === id);
      if (!target) return structuredClone(previewContentProfiles);
      if (target.origin === "override") {
        previewContentProfiles = {
          ...previewContentProfiles,
          profiles: previewContentProfiles.profiles.map((p) =>
            p.id === id ? { ...p, origin: "builtin" } : p
          ),
        };
      } else {
        if (previewContentProfiles.default_profile === id) {
          throw new Error("不能删除当前默认 Profile");
        }
        previewContentProfiles = {
          ...previewContentProfiles,
          profiles: previewContentProfiles.profiles.filter((p) => p.id !== id),
        };
      }
      return structuredClone(previewContentProfiles);
    },

    async importContentProfile() {
      return structuredClone(previewContentProfiles);
    },

    async saveContentProfilesConfig(state) {
      const rulesById = new Map(state.profiles.map((p) => [p.id, p.rules]));
      previewContentProfiles = {
        ...previewContentProfiles,
        default_profile: state.default_profile,
        daily_max_items: state.daily_max_items,
        max_topic_ratio: state.max_topic_ratio,
        profiles: previewContentProfiles.profiles.map((p) => {
          const incoming = rulesById.get(p.id);
          return {
            ...p,
            rules: incoming
              ? {
                  ...p.rules,
                  ...incoming,
                }
              : p.rules,
          };
        }),
      };
      return structuredClone(previewContentProfiles);
    },

    async triggerContentTranslation() {
      previewTranslationSeq += 1;
      const status: ContentTranslationStatus = {
        ...createDefaultTranslationStatus(),
        seq: previewTranslationSeq,
        phase: "done",
        run_id: `preview-tq-${Date.now()}`,
      };
      emitLocalEvent("content_translation_progress", {
        stage: "tq_idle",
        detail: "已全部翻译",
        level: "info",
        status,
      });
      return {
        accepted: true,
        pending: 0,
        message: "已全部翻译",
      };
    },

    async pauseContentTranslation() {
      previewTranslationSeq += 1;
      const status: ContentTranslationStatus = {
        ...createDefaultTranslationStatus(),
        seq: previewTranslationSeq,
        phase: "paused",
      };
      emitLocalEvent("content_translation_progress", {
        stage: "tq_paused",
        detail: "已中断内容翻译",
        level: "info",
        status,
      });
      return {
        accepted: true,
        pending: 0,
        message: "已中断内容翻译",
      };
    },
  };
}
