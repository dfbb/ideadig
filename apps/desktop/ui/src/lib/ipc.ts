import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { isTauriRuntime } from "./desktopShell";
import type {
  AcceptInterestCandidateRequest,
  ApiConnectivityResult,
  AppStatus,
  ChromeBridgeDiagnostics,
  ColdStartResult,
  CorpusHit,
  CorpusSearchRequest,
  CreateDocBlueprintRequest,
  DailySyncResult,
  ExportDocRequest,
  ExportDocResult,
  FeedComment,
  FeedFilterRequest,
  FeedItem,
  GenerateDocDraftRequest,
  HydrateItemRequest,
  HydrateItemResult,
  ImportOpmlRequest,
  ImportOpmlResult,
  InterestGenerationEvent,
  InterestsConfig,
  JobErrorEvent,
  JobRunRecord,
  LoadCommentsRequest,
  MethodologyDoc,
  OpenExternalPathRequest,
  PickDirectoryRequest,
  PiAbortSessionRequest,
  PiApprovalRequestEvent,
  PiChatEvent,
  PiConfirmEvolutionRequest,
  PiConfirmEvolutionResult,
  PiRespondApprovalRequest,
  PiSendMessageRequest,
  PiSendMessageResult,
  PiSessionSummary,
  PiSkillSummary,
  ProfileConfig,
  ResolveProfileSuggestionRequest,
  RunColdStartRequest,
  SettingsConfig,
  StartPptxRequest,
  StartPptxResult,
  StorageDirectoriesStatus,
  StudioEvent,
  StudioProject,
  SubmitFeedbackRequest,
  SubmitFeedbackResult,
  SyncBookmarksResult,
  SyncProgressEvent,
  TestApiConnectivityRequest,
  TriggerDailySyncRequest,
  TriggerPlatformLoginRequest,
  TriggerPlatformLoginResult,
  UpdateStorageDirectoryRequest,
  UpdateStorageDirectoryResult,
  UploadPersonalDocRequest,
  UploadPersonalDocResult,
  WikiCommitEntry,
  WikiEvolvedEvent,
  WikiGraph,
  WikiGraphRequest,
  WikiHistoryRequest,
  WikiListRequest,
  WikiPageDetail,
  WikiPageSummary,
  WikiSearchHit,
  WikiSearchRequest,
} from "./types";

// ---------------------------------------------------------------------------
// In-browser preview fallback store (used ONLY when running outside Tauri)
// ---------------------------------------------------------------------------

type EventMap = {
  sync_progress: SyncProgressEvent;
  wiki_evolved: WikiEvolvedEvent;
  pi_chat_event: PiChatEvent;
  pi_approval_request: PiApprovalRequestEvent;
  studio_event: StudioEvent;
  job_error: JobErrorEvent;
  interest_generation_event: InterestGenerationEvent;
};

type EventName = keyof EventMap;

const localListeners = new Map<EventName, Set<(payload: unknown) => void>>();

function emitLocalEvent<K extends EventName>(event: K, payload: EventMap[K]): void {
  const set = localListeners.get(event);
  if (!set) return;
  for (const handler of set) {
    handler(payload);
  }
}

const previewFeed: FeedItem[] = [
  {
    id: "feed-1",
    source_id: "src-arxiv",
    external_id: "2612.04192",
    canonical_url: "https://arxiv.org/abs/2612.04192",
    cluster_id: "cluster-1",
    cluster_sources: ["arXiv cs.AI", "Hacker News"],
    title: "Epistemic Separation in Long-Horizon Personal Knowledge Agents",
    author: "L. Chen, M. Park",
    platform: "arxiv",
    published_at: "2026-12-19T06:20:00Z",
    fetched_at: "2026-12-19T07:02:00Z",
    raw_text:
      "We evaluate long-horizon personal knowledge graphs updated by LLM agents over 180 days. Separating observational facts, third-party claims, user stances, and model inferences reduces stance drift by 64% and halves citation hallucination.",
    full_text_fetched: false,
    summary_md:
      "论文对连续 180 天演化的个人知识库 Agent 进行对照实验，验证将客观事实、外部观点、个人立场与 AI 推论分区存储后，立场漂移下降 64%，出处幻觉减半。",
    recommend_reason: "命中「个人知识工程 / LLM Wiki 演化」高权重点（0.92），信息增量极高。",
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
    jev_relevant: 0.94,
    jev_info_gain: 0.88,
    jev_matched_node: "node-llm-wiki",
    jev_matched_direction: "dir-ai-workbench",
    jev_novel_signal: 0.32,
    jev_degraded: false,
    rank_score: 0.91,
    is_bookmark: false,
    read_state: "unread",
    is_arxiv: true,
  },
  {
    id: "feed-2",
    source_id: "src-hn",
    external_id: "hn-42881012",
    canonical_url: "https://news.ycombinator.com/item?id=42881012",
    cluster_id: "cluster-2",
    cluster_sources: ["Hacker News", "Twitter"],
    title: "Local-First Desktop Tools Are Winning Back Heavy Knowledge Workers",
    author: "d_harper",
    platform: "hn",
    published_at: "2026-12-19T03:10:00Z",
    fetched_at: "2026-12-19T07:03:00Z",
    raw_text:
      "Heavy writers and researchers are moving back to local SQLite and plain Markdown repositories. Fast offline search, Git auditability, and predictable latency beat cloud-only wrappers.",
    full_text_fetched: true,
    summary_md:
      "深度知识工作者正回流至本地 SQLite 与纯 Markdown 仓库，离线检索速度、Git 可审计性与可预测延迟成为核心胜负手。",
    recommend_reason: "命中「Local-First 软件架构」方向，与已有个人立场高度呼应。",
    methodology_notes: [
      {
        method: "二阶效应",
        insight: "数据本地化后，桌面端内嵌 Agent 可以零延迟直连索引，而非受制于云端 RAG 同步周期。",
      },
    ],
    jev_relevant: 0.86,
    jev_info_gain: 0.72,
    jev_matched_node: "node-local-first",
    jev_matched_direction: "dir-ai-workbench",
    jev_novel_signal: 0.21,
    jev_degraded: false,
    rank_score: 0.82,
    is_bookmark: false,
    read_state: "unread",
    is_arxiv: false,
  },
  {
    id: "feed-3",
    source_id: "src-twitter-bm",
    external_id: "tw-18900123",
    canonical_url: "https://x.com/researcher/status/18900123",
    cluster_id: null,
    cluster_sources: ["Twitter 收藏"],
    title: "Structured Decision Models (JEV) Cut Daily Feed Filtering Cost by 14x",
    author: "@researcher",
    platform: "twitter",
    published_at: "2026-12-18T19:40:00Z",
    fetched_at: "2026-12-19T07:05:00Z",
    raw_text:
      "Using a single multi-question decision pass (noul/choice/score) replaces four sequential LLM prompts while outputting calibrated probabilities suitable for ranking pipelines.",
    full_text_fetched: true,
    summary_md:
      "用单次多问结构化决策模型替代多轮串联 Prompt 初筛，可在降低 14 倍成本的同时输出可直接参与排序的校准概率。",
    recommend_reason: "来自 Twitter 外部收藏，已自动归入「信息筛选与排序」并写入客观事实层。",
    methodology_notes: [
      {
        method: "贝叶斯更新",
        insight: "单次输出校准概率后，可将历史反馈先验与单篇增量清晰解耦。",
      },
    ],
    jev_relevant: 0.89,
    jev_info_gain: 0.79,
    jev_matched_node: "node-ranking",
    jev_matched_direction: "dir-info-diet",
    jev_novel_signal: 0.45,
    jev_degraded: false,
    rank_score: 0.85,
    is_bookmark: true,
    read_state: "read",
    is_arxiv: false,
  },
];

const previewWikiPages: Record<string, WikiPageDetail> = {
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
- L. Chen 等人（2026-12）认为，仅靠系统提示词约束难以阻止长期摘要把作者观点误记为用户立场，必须在存储 schema 与写入管线层面强制分区 [S2]。

## 个人立场 [MY_STANCE]
- 外部社媒收藏只代表「值得关注的信息信号」，绝不能自动推定为本人赞同或长期立场 [S1]。
- 知识库由 AI 串行维护，但所有长期世界观与立场变动必须经本人显式确认后才写入 profile.yaml [S1]。

## AI 方法论推论 [AI_INFERENCE]
- **第一性原理**：将写锁、Schema 校验与内嵌 Git 提交统一收敛到单一 \`WikiUpdater\` 队列，可以消除多入口并发覆盖。
- **证伪条件**：若中英双语语料下四层结构导致检索碎片化、召回率下降超过 15%，则需要引入跨段摘要索引补偿。

## 观点演化记录
- \`2026-12-19\`（置信度 \`0.81 -> 0.88\`）：引入 [S2] 长周期对照实验证据，支持写锁级 schema 隔离。
- \`2026-12-10\`（初始基线 \`0.81\`）：由个人历史文档 [S1] 冷启动生成。`,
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

## 外部观点 [EXT_VIEW]
- Hacker News 社区讨论指出，本地 SQLite + Markdown 架构在长期数据主权与低延迟体验上显著优于纯云端封装 [S1]。

## 个人立场 [MY_STANCE]
- 个人认知资产必须以人类可读的纯文本 Markdown 存于本机目录，随时可迁移审计。

## AI 方法论推论 [AI_INFERENCE]
- **二阶效应**：当知识库与桌面 Agent 处于同一进程空间时，工具调用可绕过 HTTP 往返，使多跳概念推理流畅自然。`,
  },
  "contradictions/bookmark-vs-stance": {
    id: "contradictions/bookmark-vs-stance",
    path: "contradictions/bookmark-vs-stance.md",
    page_type: "contradiction",
    title: "高赞收藏与个人真实立场的张力",
    directions: ["信息饮食"],
    confidence: 0.76,
    updated_at: "2026-12-18T12:30:00Z",
    methodologies_applied: ["证伪主义"],
    sources: [
      {
        id: "S1",
        kind: "bookmark",
        title: "Structured Decision Models (JEV) Cut Daily Feed Filtering Cost by 14x",
        locator: "https://x.com/researcher/status/18900123",
        captured_at: "2026-12-19T07:05:00Z",
      },
    ],
    links: [{ target: "claims/epistemic-separation", relation: "contradicts" }],
    markdown: `# 高赞收藏与个人真实立场的张力

## 客观事实 [FACT]
- 外部收藏常包含反方观点或待验证案例，直接映射为偏好权重容易引发回音室效应 [S1]。

## 外部观点 [EXT_VIEW]
- 多数推荐系统将「收藏」等同于强正向赞同信号，但研究型用户大量收藏反面样本用于日后批判。

## 个人立场 [MY_STANCE]
- 收藏仅提升主题兴趣权重（+0.06），严禁改写个人立场分区。

## AI 方法论推论 [AI_INFERENCE]
- **证伪主义**：在「反对」动作中保留并微增兴趣权重（+0.03），可以持续追踪高质量反方论据而非屏蔽该议题。`,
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
- 本地语料中包含完整的《PPT写作风格指导方针与结构规范.md》，定义了论点先行、单页一核心信息与视觉克制原则 [S1]。

## 个人立场 [MY_STANCE]
- 创作台必须遵循「先大纲确认、再沙盒生成」的两步式闸门，避免 AI 跳过思考直接吐出模板化幻灯片 [S1]。

## AI 方法论推论 [AI_INFERENCE]
- **跨域迁移**：将软件工程中的沙盒构建流水线迁移至 \`/skill:pptx\`，既可产出真实 OOXML \`.pptx\`，又能隔离密钥与文件系统写权限。`,
  },
};

let previewInterests: InterestsConfig = {
  directions: [
    {
      id: "dir-ai-workbench",
      name: "AI 个人工作台",
      description: "本地优先、长周期个人知识库、内嵌 Agent 与 Skills 架构",
      nodes: [
        {
          id: "node-llm-wiki",
          name: "LLM Wiki 演化",
          origin: "seed",
        },
        {
          id: "node-local-first",
          name: "Local-First 桌面架构",
          origin: "user",
        },
      ],
    },
    {
      id: "dir-info-diet",
      name: "信息饮食与筛选",
      description: "高信噪比信息流、决策模型初筛与反回音室排序",
      nodes: [
        {
          id: "node-ranking",
          name: "JEV 决策初筛与排序",
          origin: "seed",
        },
      ],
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
      created_at: "2026-12-19T07:08:00Z",
    },
  ],
};

let previewProfile: ProfileConfig = {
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
      position: "外部收藏只强化关注方向，绝不自动写入个人立场。",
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
    excerpts: [
      "好的工具不替你思考，而是把重复检索与整理压缩到毫秒级，把注意力还给判断本身。",
    ],
  },
  pending_suggestions: [
    {
      id: "sug-1",
      kind: "stance_update",
      summary: "建议将「LLM Wiki 四层认知隔离」的置信度从 0.81 升级为 0.88，并补充长周期实验出处。",
      detail_json: JSON.stringify({ stance_id: "st-2", confidence: 0.88 }),
      source_ref: "claims/epistemic-separation",
      status: "pending",
      created_at: "2026-12-19T07:16:00Z",
    },
  ],
};

let previewMethodology: MethodologyDoc = {
  content_md: `# 个人思维方法论（8 大核心透镜）

1. **第一性原理**：剥离行业惯例，回到物理、成本与系统边界的根本约束。
2. **证伪主义**：对每一个强主张追问「什么证据出现会让我改变想法」。
3. **贝叶斯更新**：把新证据视为似然比更新，区分先验置信度与单次观察。
4. **二阶效应**：不仅看直接收益，更追踪激励结构与 6 个月后的系统反作用。
5. **反演思维**：先列举导致失败的必然条件，再逆向规避。
6. **跨域迁移**：从成熟学科（工程、经济、生物）借用可验证的结构模型。
7. **信息增量检验**：过滤重复表述，只记录真正改变决策分布的新信息。
8. **立场与事实解耦**：先确认「发生了什么」，再讨论「他人怎么看」与「我如何判断」。
`,
  updated_at: "2026-12-19T07:00:00Z",
};

let previewSettings: SettingsConfig = {
  rss_feeds: [
    {
      id: "rss-1",
      title: "Hacker News Frontpage",
      xml_url: "https://hnrss.org/frontpage",
      category: "Tech",
      enabled: true,
      last_sync_at: "2026-12-19T07:01:00Z",
      last_error: null,
    },
    {
      id: "rss-2",
      title: "arXiv cs.AI Recent",
      xml_url: "https://export.arxiv.org/rss/cs.AI",
      category: "Research",
      enabled: true,
      last_sync_at: "2026-12-19T07:01:30Z",
      last_error: null,
    },
  ],
  active_search_platforms: [
    { platform: "twitter", enabled: true },
    { platform: "zhihu", enabled: true },
    { platform: "reddit", enabled: true },
    { platform: "hn", enabled: true },
    { platform: "arxiv", enabled: true },
    { platform: "youtube", enabled: true },
  ],
  bookmark_platforms: [
    { platform: "twitter", enabled: true },
    { platform: "zhihu", enabled: true },
    { platform: "weibo", enabled: true },
    { platform: "reddit", enabled: true },
  ],
  max_bookmarks_per_platform: 500,
  corpus_dirs: ["/Users/dfbb/Sites/apps/ideadig/tests/data/personal"],
  skill_dirs: ["<data_dir>/skills"],
  llm_base_url: "https://openrouter.ai/api/v1",
  llm_model: "qwen/qwen4-35b-a3b",
  llm_api_key_configured: true,
  jev_mode: "local_cpu",
  jev_base_url: "https://openrouter.ai/api/v1",
  jev_model: "blink-multilingual-64M-int8",
  jev_api_key_configured: false,
  schedule_cron: "0 7 * * *",
  schedule_time_label: "每日 07:00",
  tray_enabled: true,
  catch_up_on_start: true,
  theme: "light",
};

const PREVIEW_DATA_ROOT_DEFAULT = "~/Library/Application Support/IdeaDig";

let previewStorageDirs: StorageDirectoriesStatus = {
  bootstrap_config_path: `${PREVIEW_DATA_ROOT_DEFAULT}/bootstrap.toml`,
  entries: [
    {
      kind: "data_root",
      label: "数据主目录",
      description: "应用默认根数据目录（未单独覆盖的子目录将自动跟随主目录）",
      current_path: PREVIEW_DATA_ROOT_DEFAULT,
      default_path: PREVIEW_DATA_ROOT_DEFAULT,
      is_custom: false,
      requires_restart: true,
    },
    {
      kind: "db",
      label: "数据库目录",
      description: "SQLite 元数据、阅读流、收藏索引与任务日志",
      current_path: `${PREVIEW_DATA_ROOT_DEFAULT}/db`,
      default_path: `${PREVIEW_DATA_ROOT_DEFAULT}/db`,
      is_custom: false,
      requires_restart: false,
    },
    {
      kind: "wiki",
      label: "Wiki 知识库目录",
      description: "四层认知隔离 Markdown 知识库与内置 Git 版本仓库",
      current_path: `${PREVIEW_DATA_ROOT_DEFAULT}/wiki`,
      default_path: `${PREVIEW_DATA_ROOT_DEFAULT}/wiki`,
      is_custom: false,
      requires_restart: false,
    },
    {
      kind: "cache",
      label: "缓存目录",
      description: "RSS 条件请求缓存、抓取临时文件与本地索引缓存",
      current_path: `${PREVIEW_DATA_ROOT_DEFAULT}/cache`,
      default_path: `${PREVIEW_DATA_ROOT_DEFAULT}/cache`,
      is_custom: false,
      requires_restart: false,
    },
    {
      kind: "media",
      label: "社媒图片目录",
      description: "微博、知乎、Twitter 等社媒收藏本地化 MD5 媒体图片",
      current_path: `${PREVIEW_DATA_ROOT_DEFAULT}/media`,
      default_path: `${PREVIEW_DATA_ROOT_DEFAULT}/media`,
      is_custom: false,
      requires_restart: false,
    },
    {
      kind: "uploads",
      label: "上传文档目录",
      description: "手动上传的个人写作、演讲稿与 PDF/Word 参考资料",
      current_path: `${PREVIEW_DATA_ROOT_DEFAULT}/uploads`,
      default_path: `${PREVIEW_DATA_ROOT_DEFAULT}/uploads`,
      is_custom: false,
      requires_restart: false,
    },
    {
      kind: "exports",
      label: "导出产物目录",
      description: "创作台生成的文章、报告与 PPTX 演示文稿输出目录",
      current_path: `${PREVIEW_DATA_ROOT_DEFAULT}/exports`,
      default_path: `${PREVIEW_DATA_ROOT_DEFAULT}/exports`,
      is_custom: false,
      requires_restart: false,
    },
    {
      kind: "sessions",
      label: "会话目录",
      description: "Pi Agent 对话历史、工作区上下文与工具执行记录",
      current_path: `${PREVIEW_DATA_ROOT_DEFAULT}/sessions`,
      default_path: `${PREVIEW_DATA_ROOT_DEFAULT}/sessions`,
      is_custom: false,
      requires_restart: true,
    },
  ],
};

const previewProjects: StudioProject[] = [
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
    draft_md: `# 为什么个人知识库需要四层认知隔离

当 AI 开始替你持续总结每日阅读流时，真正危险的不是漏掉信息，而是系统在三个月后把「别人的观点」静默写成了「你的立场」 [1]。

## 一、单层摘要的隐性漂移

在长周期对照实验中，未区分认知层级的知识库在 180 天内立场漂移高出 64% [2]。外部社媒收藏往往包含反面样本与待验证线索，一旦直接参与立场归纳，就会系统性扭曲用户画像。

## 二、四层边界与单一写锁

将每篇 Wiki 划分为 \`[FACT]\`、\`[EXT_VIEW]\`、\`[MY_STANCE]\` 与 \`[AI_INFERENCE]\` 四个受 Schema 校验的分区，并由内嵌 \`git2\` 记录每次演化的 Diff，既保持了 AI 自动化维护的低摩擦，又守住了个人判断的权威边界。`,
    pptx_phase: null,
    pptx_outline: [],
    pptx_path: null,
    pptx_slide_summaries: [],
    last_export_path: null,
    updated_at: "2026-12-19T08:10:00Z",
  },
];

const previewSkills: PiSkillSummary[] = [
  { name: "pptx", description: "结合个人 PPT 规范与 Wiki 证据分步生成大纲与 .pptx", source_path: "skills/pptx/SKILL.md", builtin: true },
  { name: "methodology-deep-dive", description: "按 methodology.md 8 大方法论做多维度深度推演", source_path: "skills/methodology-deep-dive/SKILL.md", builtin: true },
  { name: "contradiction-audit", description: "审计指定方向下的主张与矛盾页，提出证伪检验", source_path: "skills/contradiction-audit/SKILL.md", builtin: true },
  { name: "topic-research", description: "联动 Wiki 现有认知与实时社媒检索补充一手证据", source_path: "skills/topic-research/SKILL.md", builtin: true },
  { name: "writing-coach", description: "结合个人文风样本与引用出处打磨文章/演讲结构", source_path: "skills/writing-coach/SKILL.md", builtin: true },
];

const previewSessions: PiSessionSummary[] = [
  {
    session_id: "sess-default",
    title: "审视四层认知隔离的反例",
    mode: "wiki_chat",
    updated_at: "2026-12-19T08:30:00Z",
    message_count: 2,
    active_skill: "contradiction-audit",
  },
];

// ---------------------------------------------------------------------------
// Generic Tauri invoke helper
// ---------------------------------------------------------------------------

async function callCommand<T>(cmd: string, args?: Record<string, unknown>, fallback?: () => T | Promise<T>): Promise<T> {
  if (isTauriRuntime()) {
    return invoke<T>(cmd, args);
  }
  if (fallback) {
    return fallback();
  }
  throw new Error(`Command "${cmd}" requires Tauri runtime`);
}

// ---------------------------------------------------------------------------
// 41 Frozen Tauri Commands
// ---------------------------------------------------------------------------

// 1. get_app_status
export function getAppStatus(): Promise<AppStatus> {
  return callCommand("get_app_status", undefined, () => ({
    initialized: true,
    interests_ready: previewInterests.directions.some((d) => d.nodes.length > 0),
    interest_gen_running: false,
    interest_gen_queued: 0,
    interest_gen_stage: null,
    data_dir:
      previewStorageDirs.entries.find((e) => e.kind === "data_root")?.current_path ??
      PREVIEW_DATA_ROOT_DEFAULT,
    corpus_count: 67,
    wiki_page_count: Object.keys(previewWikiPages).length,
    unread_feed_count: previewFeed.filter((i) => i.read_state === "unread").length,
    syncing: false,
    sync_stage: null,
    sync_progress_pct: null,
    jev_mode: previewSettings.jev_mode,
    jev_model: previewSettings.jev_model,
    jev_degraded: false,
    next_scheduled_sync: "明日 07:00",
    last_sync_at: "2026-12-19T07:06:00Z",
    chrome_bridge_connected: true,
  }));
}

// 2. run_cold_start
export function runColdStart(req: RunColdStartRequest): Promise<ColdStartResult> {
  return callCommand("run_cold_start", { req }, () => ({
    job_id: `job-cold-${Date.now()}`,
    ingested_docs: 67,
    bookmark_items: req.include_bookmarks ? 142 : 0,
    directions_created: previewInterests.directions.length,
    wiki_pages_created: Object.keys(previewWikiPages).length,
  }));
}

// 3. trigger_daily_sync
export function triggerDailySync(req: TriggerDailySyncRequest): Promise<DailySyncResult> {
  return callCommand("trigger_daily_sync", { req }, async () => {
    const jobId = `job-sync-${Date.now()}`;
    emitLocalEvent("sync_progress", {
      job_id: jobId,
      stage: "正在采集 RSS 与 6 平台线索",
      detail: "已拉取 119 源，准备去重聚类",
      completed: 1,
      total: 3,
      jev_degraded: false,
    });
    await new Promise((r) => setTimeout(r, 250));
    emitLocalEvent("sync_progress", {
      job_id: jobId,
      stage: "JEV 单次多问初筛",
      detail: "cloudflare/clef-flash 评估中",
      completed: 2,
      total: 3,
      jev_degraded: false,
    });
    await new Promise((r) => setTimeout(r, 250));
    emitLocalEvent("sync_progress", {
      job_id: jobId,
      stage: "同步完成",
      detail: "入流 3 条高增量内容",
      completed: 3,
      total: 3,
      jev_degraded: false,
    });
    return {
      job_id: jobId,
      fetched_total: 48,
      clustered_total: 29,
      passed_jev: 3,
      new_bookmarks: 1,
      jev_degraded: false,
    };
  });
}

// 4. list_feed
export function listFeed(filter: FeedFilterRequest): Promise<FeedItem[]> {
  return callCommand("list_feed", { filter }, () => {
    let items = [...previewFeed];
    if (filter.tab === "unread") items = items.filter((i) => i.read_state === "unread");
    else if (filter.tab === "high_gain") items = items.filter((i) => i.jev_info_gain >= 0.75);
    else if (filter.tab === "bookmarks") items = items.filter((i) => i.is_bookmark);
    else if (filter.tab === "direction" && filter.direction_id) {
      items = items.filter((i) => i.jev_matched_direction === filter.direction_id);
    }
    if (filter.platform && filter.platform.trim()) {
      const target = filter.platform.trim().toLowerCase();
      items = items.filter((i) => i.platform.toLowerCase() === target);
    }
    if (filter.query && filter.query.trim()) {
      const q = filter.query.toLowerCase();
      items = items.filter(
        (i) => i.title.toLowerCase().includes(q) || i.summary_md.toLowerCase().includes(q)
      );
    }
    return items;
  });
}

// 5. submit_feedback
export function submitFeedback(req: SubmitFeedbackRequest): Promise<SubmitFeedbackResult> {
  return callCommand("submit_feedback", { req }, () => {
    const item = previewFeed.find((i) => i.id === req.item_id);
    const nextState: SubmitFeedbackResult["read_state"] =
      req.action === "agree"
        ? "agreed"
        : req.action === "disagree"
          ? "disagreed"
          : req.action === "useless"
            ? "useless"
            : "read";
    if (item) {
      item.read_state = nextState;
    }
    return {
      item_id: req.item_id,
      read_state: nextState,
      wiki_enqueued: req.action === "agree" || req.action === "disagree" || req.action === "external_bookmark",
      updated_node_weight: 0.94,
    };
  });
}

// 6. hydrate_item
export function hydrateItem(req: HydrateItemRequest): Promise<HydrateItemResult> {
  return callCommand("hydrate_item", { req }, () => {
    const item = previewFeed.find((i) => i.id === req.item_id);
    const extra = req.parse_arxiv_pdf
      ? "\n\n[PDF 深度解析摘要]\nSection 3 对比了单层摘要与四层分区在 180 天滚动更新中的误差累积曲线，结果显示分区 Schema 校验将幻觉引用率从 11.4% 降至 5.2%。"
      : "\n\n[全文补全内容]\n已完成 Stage 2 正文抓取并更新本地缓存。";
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
    };
  });
}

// 7. load_comments
export function loadComments(req: LoadCommentsRequest): Promise<FeedComment[]> {
  return callCommand("load_comments", { req }, () => [
    {
      id: "c-1",
      author: "ml_systems",
      body: "The distinction between bookmarking as attention vs. endorsement is huge. My own RAG collapsed because it treated every saved contrarian post as my own opinion.",
      score: 42,
      created_at: "2026-12-19T06:45:00Z",
    },
    {
      id: "c-2",
      author: "zh_builder",
      body: "内嵌 libgit2 的做法很稳，每次 Wiki 更新都能直接看 Diff，比黑盒向量库可信得多。",
      score: 19,
      created_at: "2026-12-19T06:58:00Z",
    },
  ]);
}

// 8. wiki_list
export function wikiList(req?: WikiListRequest): Promise<WikiPageSummary[]> {
  return callCommand("wiki_list", { req: req ?? {} }, () => {
    return Object.values(previewWikiPages)
      .filter((p) => (!req?.page_type || p.page_type === req.page_type))
      .filter((p) => (!req?.direction || p.directions.includes(req.direction)))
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
  });
}

// 9. wiki_read
export function wikiRead(pageId: string): Promise<WikiPageDetail> {
  return callCommand("wiki_read", { page_id: pageId }, () => {
    const found = previewWikiPages[pageId] ?? Object.values(previewWikiPages)[0];
    return found;
  });
}

// 10. wiki_search
export function wikiSearch(req: WikiSearchRequest): Promise<WikiSearchHit[]> {
  return callCommand("wiki_search", { req }, () => {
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
  });
}

// 11. wiki_graph
export function wikiGraph(req?: WikiGraphRequest): Promise<WikiGraph> {
  return callCommand("wiki_graph", { req: req ?? {} }, () => {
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
  });
}

// 12. wiki_history
export function wikiHistory(req?: WikiHistoryRequest): Promise<WikiCommitEntry[]> {
  return callCommand("wiki_history", { req: req ?? {} }, () => [
    {
      oid: "a4f81c2e901234567890abcdef1234567890abcd",
      short_oid: "a4f81c2",
      summary: "wiki(evolve): 补充 180 天四层认知隔离对照实验证据 [S2]",
      timestamp: "2026-12-19T07:15:00Z",
      author: "WikiUpdater",
      files_changed: ["claims/epistemic-separation.md"],
      diff: `@@ -4,4 +4,5 @@
 ## 客观事实 [FACT]
+- 180 天长周期个人知识库对照实验显示，隔离客观事实、外部观点、个人立场与 AI 推论可将立场漂移降低 64% [S2]。
 - 个人历史文档库当前包含 67 篇原始 Markdown 写作，已全部建立 SHA-256 校验与 FTS5 索引 [S1]。
@@ -18,2 +19,3 @@
 ## 观点演化记录
+- \`2026-12-19\`（置信度 \`0.81 -> 0.88\`）：引入 [S2] 长周期对照实验证据。
 - \`2026-12-10\`（初始基线 \`0.81\`）：由个人历史文档 [S1] 冷启动生成。`,
    },
    {
      oid: "7b210e5a11223344556677889900aabbccddeeff",
      short_oid: "7b210e5",
      summary: "wiki(cold-start): 从个人历史文档初始化核心主张与概念",
      timestamp: "2026-12-10T10:12:00Z",
      author: "WikiUpdater",
      files_changed: ["claims/epistemic-separation.md", "concepts/local-first-wiki.md"],
      diff: `@@ -0,0 +1,6 @@
+# 个人知识库必须严格隔离四层认知边界
+## 个人立场 [MY_STANCE]
+- 外部社媒收藏只代表「值得关注的信息信号」，绝不能自动推定为本人赞同或长期立场 [S1]。`,
    },
  ]);
}

// 13. corpus_search
export function corpusSearch(req: CorpusSearchRequest): Promise<CorpusHit[]> {
  return callCommand("corpus_search", { req }, () => {
    const hits: CorpusHit[] = [
      {
        id: "doc-ppt-guide",
        path: "tests/data/personal/think/PPT写作风格指导方针与结构规范.md",
        title: "PPT写作风格指导方针与结构规范",
        format: "md",
        origin: "watched_dir",
        snippet: "结论先行，每页聚焦单一核心主张，标题直接表达观点而非泛化名词。",
        word_count: 2140,
        status: "active",
      },
      {
        id: "doc-wiki-note",
        path: "tests/data/personal/notes/wiki-evolution.md",
        title: "关于个人知识系统演化的笔记",
        format: "md",
        origin: "watched_dir",
        snippet: "把外部收藏与本人立场拆开，知识库才不会在长期同步后变成噪音合集。",
        word_count: 1480,
        status: "active",
      },
    ];
    const q = req.query.trim().toLowerCase();
    return hits.filter((h) => !q || h.title.toLowerCase().includes(q) || h.snippet.toLowerCase().includes(q));
  });
}

// 14. upload_personal_doc
export function uploadPersonalDoc(req: UploadPersonalDocRequest): Promise<UploadPersonalDocResult> {
  return callCommand("upload_personal_doc", { req }, () => ({
    doc_id: `doc-up-${Date.now()}`,
    stored_path: `<data_dir>/uploads/${req.file_name}`,
    title: req.file_name.replace(/\.[^.]+$/, ""),
    word_count: (req.content_text ?? "").length,
    wiki_enqueued: true,
  }));
}

// 15. pi_send_message
export function piSendMessage(req: PiSendMessageRequest): Promise<PiSendMessageResult> {
  return callCommand("pi_send_message", { req }, () => {
    const sessionId = req.session_id || `sess-${Date.now()}`;
    const turnId = `turn-${Date.now()}`;
    if (!previewSessions.find((s) => s.session_id === sessionId)) {
      previewSessions.unshift({
        session_id: sessionId,
        title: req.message.slice(0, 26),
        mode: req.mode,
        updated_at: new Date().toISOString(),
        message_count: 1,
        active_skill: req.message.startsWith("/skill:") ? req.message.split(/\s+/)[0].replace("/skill:", "") : null,
      });
    }
    setTimeout(() => {
      emitLocalEvent("pi_chat_event", {
        session_id: sessionId,
        turn_id: turnId,
        kind: "tool_start",
        tool_name: "wiki_search",
        tool_args: JSON.stringify({ query: req.message.slice(0, 40) }),
      });
      setTimeout(() => {
        emitLocalEvent("pi_chat_event", {
          session_id: sessionId,
          turn_id: turnId,
          kind: "tool_end",
          tool_name: "wiki_search",
          tool_output: "命中 2 篇相关 Wiki：claims/epistemic-separation, contradictions/bookmark-vs-stance",
        });
        emitLocalEvent("pi_chat_event", {
          session_id: sessionId,
          turn_id: turnId,
          kind: "citation",
          citation: {
            code: "W:claims/epistemic-separation",
            title: "个人知识库必须严格隔离四层认知边界",
            target_id: "claims/epistemic-separation",
            kind: "wiki",
          },
        });
        emitLocalEvent("pi_chat_event", {
          session_id: sessionId,
          turn_id: turnId,
          kind: "delta",
          text: `结合你的知识库 [W:claims/epistemic-separation] 与历史文档 [S:doc-ppt-guide]，关于「${req.message}」的核心推演如下：\n\n1. **事实锚点**：四层隔离在 180 天对照实验中显著降低立场漂移。\n2. **证伪检验**：建议追踪未来 30 天内「反对」类条目的二次引用率，验证反方信号是否真正进入创作输出。\n3. **下一步**：若你认可该补充推论，可点击下方「沉淀到知识库」经 WikiUpdater 校验提交。`,
        });
        emitLocalEvent("pi_chat_event", {
          session_id: sessionId,
          turn_id: turnId,
          kind: "evolution_proposal",
          proposal_summary: "补充「反方信号二次引用率」作为四层认知隔离的 30 天证伪检验指标",
        });
        emitLocalEvent("pi_chat_event", {
          session_id: sessionId,
          turn_id: turnId,
          kind: "done",
        });
      }, 280);
    }, 180);
    return { session_id: sessionId, turn_id: turnId };
  });
}

// 16. pi_abort_session
export function piAbortSession(req: PiAbortSessionRequest): Promise<void> {
  return callCommand("pi_abort_session", { req }, () => undefined);
}

// 17. pi_list_skills
export function piListSkills(): Promise<PiSkillSummary[]> {
  return callCommand("pi_list_skills", undefined, () => previewSkills);
}

// 18. pi_list_sessions
export function piListSessions(): Promise<PiSessionSummary[]> {
  return callCommand("pi_list_sessions", undefined, () => [...previewSessions]);
}

// 19. pi_confirm_evolution
export function piConfirmEvolution(req: PiConfirmEvolutionRequest): Promise<PiConfirmEvolutionResult> {
  return callCommand("pi_confirm_evolution", { req }, () => ({
    commit_oid: "e8c92f1",
    touched_pages: ["claims/epistemic-separation.md"],
  }));
}

// 20. pi_respond_approval
export function piRespondApproval(req: PiRespondApprovalRequest): Promise<void> {
  return callCommand("pi_respond_approval", { req }, () => undefined);
}

// 21. studio_list_projects
export function studioListProjects(): Promise<StudioProject[]> {
  return callCommand("studio_list_projects", undefined, () => [...previewProjects]);
}

// 22. studio_create_doc_blueprint
export function studioCreateDocBlueprint(req: CreateDocBlueprintRequest): Promise<StudioProject> {
  return callCommand("studio_create_doc_blueprint", { req }, () => {
    const project: StudioProject = {
      id: `proj-${Date.now()}`,
      topic: req.topic,
      output_kind: req.output_kind,
      pi_session_id: null,
      blueprint: {
        thesis: `围绕「${req.topic}」，结合个人立场与一手证据建立可证伪的分析框架。`,
        methodology_lenses: ["第一性原理", "二阶效应"],
        sections: [
          {
            id: "s1",
            heading: "一、问题定义与现实约束",
            key_points: ["明确边界条件", "剥离二手噪音"],
            citations: req.source_wiki_ids.length ? req.source_wiki_ids : ["W:claims/epistemic-separation"],
          },
          {
            id: "s2",
            heading: "二、核心机制与反方检验",
            key_points: ["关键权衡", "证伪指标"],
            citations: ["W:concepts/local-first-wiki"],
          },
        ],
        counter_arguments: ["需检验在团队协作场景下的适用边界。"],
        references: [{ id: "W1", label: "个人知识库必须严格隔离四层认知边界", locator: "claims/epistemic-separation.md" }],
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
  });
}

// 23. studio_generate_doc_draft
export function studioGenerateDocDraft(req: GenerateDocDraftRequest): Promise<void> {
  return callCommand("studio_generate_doc_draft", { req }, () => {
    const proj = previewProjects.find((p) => p.id === req.project_id);
    const full = `# ${proj?.topic ?? "未命名文稿"}\n\n> 核心论点：${req.blueprint.thesis}\n\n${req.blueprint.sections
      .map(
        (s) =>
          `## ${s.heading}\n\n${s.key_points.map((pt) => `- ${pt}`).join("\n")}\n\n基于知识库证据 [${s.citations.join(", ")}]，该环节应优先验证可观测结果而非停留于概念推演。`
      )
      .join("\n\n")}\n\n## 反方回应\n\n${req.blueprint.counter_arguments.map((c) => `- ${c}`).join("\n")}\n`;
    if (proj) {
      proj.blueprint = req.blueprint;
      proj.draft_md = full;
      proj.updated_at = new Date().toISOString();
    }
    setTimeout(() => {
      emitLocalEvent("studio_event", { project_id: req.project_id, kind: "doc_delta", text: full });
      emitLocalEvent("studio_event", { project_id: req.project_id, kind: "doc_done" });
    }, 200);
  });
}

// 24. studio_export_doc
export function studioExportDoc(req: ExportDocRequest): Promise<ExportDocResult> {
  return callCommand("studio_export_doc", { req }, () => {
    const out = req.output_path || `<data_dir>/exports/${req.project_id}.${req.format}`;
    const proj = previewProjects.find((p) => p.id === req.project_id);
    if (proj) proj.last_export_path = out;
    return { project_id: req.project_id, format: req.format, output_path: out };
  });
}

// 25. studio_start_pptx
export function studioStartPptx(req: StartPptxRequest): Promise<StartPptxResult> {
  return callCommand("studio_start_pptx", { req }, () => {
    const projectId = req.project_id || `proj-ppt-${Date.now()}`;
    const sessionId = `sess-ppt-${Date.now()}`;
    let proj = previewProjects.find((p) => p.id === projectId);
    if (!proj) {
      proj = {
        id: projectId,
        topic: req.topic,
        output_kind: "ppt",
        pi_session_id: sessionId,
        blueprint: null,
        draft_md: "",
        pptx_phase: req.phase,
        pptx_outline: [],
        pptx_path: null,
        pptx_slide_summaries: [],
        last_export_path: null,
        updated_at: new Date().toISOString(),
      };
      previewProjects.unshift(proj);
    }
    proj.pptx_phase = req.phase;
    if (req.phase === "outline") {
      const outline = [
        {
          index: 1,
          title: req.topic,
          core_claim: `面向 ${req.audience || "决策听众"} 的核心判断与框架总览`,
          visual_suggestion: "极简封面 + 一句话主张",
          citations: ["W:claims/epistemic-separation"],
          speaker_notes: "开场 30 秒直接抛出核心结论。",
        },
        {
          index: 2,
          title: "单层摘要为何导致认知漂移",
          core_claim: "180 天实验显示未分区知识库的立场漂移高出 64%",
          visual_suggestion: "双柱对比图（单层 vs 四层隔离）",
          citations: ["S:2612.04192"],
          speaker_notes: "强调外部收藏不等于本人赞同。",
        },
        {
          index: 3,
          title: "Local-First + 沙盒 Skills 闭环架构",
          core_claim: "SQLite FTS5 + 内嵌 git2 + 受限 python-pptx 沙盒实现高可靠输出",
          visual_suggestion: "三段式水平架构图",
          citations: ["W:concepts/local-first-wiki", "S:doc-ppt-guide"],
          speaker_notes: "说明为何坚持两步大纲闸门。",
        },
        {
          index: 4,
          title: "30 天验证指标与下一步行动",
          core_claim: "以反方二次引用率与写作采纳率作为核心度量",
          visual_suggestion: "3 列指标卡片表",
          citations: ["W:opportunities/skill-driven-studio"],
          speaker_notes: "收束至可执行检查点。",
        },
      ];
      proj.pptx_outline = outline;
      setTimeout(() => {
        emitLocalEvent("studio_event", { project_id: projectId, kind: "pptx_log", text: "已加载 /skill:pptx 与《PPT写作风格指导方针与结构规范.md》..." });
        emitLocalEvent("studio_event", { project_id: projectId, kind: "pptx_outline", outline });
      }, 220);
    } else {
      const targetPath = `<data_dir>/exports/studio-${projectId}/deck.pptx`;
      const summaries = (req.outline ?? proj.pptx_outline).map((s) => `P${s.index} ${s.title}：${s.core_claim}`);
      proj.pptx_path = targetPath;
      proj.pptx_slide_summaries = summaries;
      setTimeout(() => {
        emitLocalEvent("studio_event", {
          project_id: projectId,
          kind: "pptx_log",
          text: `[sandbox-exec] 正在隔离目录 exports/studio-${projectId}/ 执行 build_deck.py...`,
        });
        setTimeout(() => {
          emitLocalEvent("studio_event", {
            project_id: projectId,
            kind: "pptx_done",
            pptx_path: targetPath,
            slide_summaries: summaries,
          });
        }, 300);
      }, 200);
    }
    return { project_id: projectId, session_id: sessionId, phase: req.phase };
  });
}

// 26. get_profile
export function getProfile(): Promise<ProfileConfig> {
  return callCommand("get_profile", undefined, () => structuredClone(previewProfile));
}

// 27. save_profile
export function saveProfile(profile: ProfileConfig): Promise<ProfileConfig> {
  return callCommand("save_profile", { profile }, () => {
    previewProfile = structuredClone(profile);
    return structuredClone(previewProfile);
  });
}

// 28. resolve_profile_suggestion
export function resolveProfileSuggestion(req: ResolveProfileSuggestionRequest): Promise<ProfileConfig> {
  return callCommand("resolve_profile_suggestion", { req }, () => {
    previewProfile = {
      ...previewProfile,
      pending_suggestions: previewProfile.pending_suggestions.filter((s) => s.id !== req.suggestion_id),
    };
    return structuredClone(previewProfile);
  });
}

// 29. get_interests
export function getInterests(): Promise<InterestsConfig> {
  return callCommand("get_interests", undefined, () => structuredClone(previewInterests));
}

// 30. save_interests
export function saveInterests(interests: InterestsConfig): Promise<InterestsConfig> {
  return callCommand("save_interests", { interests }, () => {
    previewInterests = structuredClone(interests);
    return structuredClone(previewInterests);
  });
}

// 31. accept_interest_candidate
export function acceptInterestCandidate(req: AcceptInterestCandidateRequest): Promise<InterestsConfig> {
  return callCommand("accept_interest_candidate", { req }, () => {
    const cand = previewInterests.pending_candidates.find((c) => c.id === req.candidate_id);
    if (cand && req.accept) {
      const targetDir =
        previewInterests.directions.find((d) => d.id === (req.direction_id || cand.suggested_direction_id)) ??
        previewInterests.directions[0];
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
  });
}

// 32. get_methodology
export function getMethodology(): Promise<MethodologyDoc> {
  return callCommand("get_methodology", undefined, () => ({ ...previewMethodology }));
}

// 33. save_methodology
export function saveMethodology(contentMd: string): Promise<MethodologyDoc> {
  return callCommand("save_methodology", { content_md: contentMd }, () => {
    previewMethodology = { content_md: contentMd, updated_at: new Date().toISOString() };
    return { ...previewMethodology };
  });
}

// 34. get_settings
export function getSettings(): Promise<SettingsConfig> {
  return callCommand("get_settings", undefined, () => structuredClone(previewSettings));
}

// 35. save_settings
export function saveSettings(settings: SettingsConfig): Promise<SettingsConfig> {
  const clamped: SettingsConfig = {
    ...settings,
    max_bookmarks_per_platform: Math.max(1, Math.min(500, settings.max_bookmarks_per_platform)),
  };
  return callCommand("save_settings", { settings: clamped }, () => {
    previewSettings = {
      ...structuredClone(clamped),
      llm_api_key_configured: clamped.llm_api_key_configured || Boolean(clamped.llm_api_key_input),
      jev_api_key_configured: clamped.jev_api_key_configured || Boolean(clamped.jev_api_key_input),
      llm_api_key_input: undefined,
      jev_api_key_input: undefined,
    };
    return structuredClone(previewSettings);
  });
}

// 36. import_opml
export function importOpml(req: ImportOpmlRequest): Promise<ImportOpmlResult> {
  return callCommand("import_opml", { req }, () => {
    const xml = req.opml_xml ?? "";
    const matches = [...xml.matchAll(/xmlUrl="([^"]+)"/g)];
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
        });
        added += 1;
      }
    }
    return { imported_count: added, total_feeds: previewSettings.rss_feeds.length };
  });
}

// 37. test_api_connectivity
export function testApiConnectivity(
  req?: TestApiConnectivityRequest
): Promise<ApiConnectivityResult> {
  return callCommand("test_api_connectivity", { req: req ?? null }, () => ({
    llm_ok: true,
    llm_latency_ms: 420,
    llm_message: `${req?.llm_model?.trim() || previewSettings.llm_model} 响应正常`,
    jev_ok: true,
    jev_latency_ms: req?.jev_mode === "local_cpu" || (!req?.jev_mode && previewSettings.jev_mode === "local_cpu") ? 14 : 195,
    jev_message:
      req?.jev_mode === "local_cpu" || (!req?.jev_mode && previewSettings.jev_mode === "local_cpu")
        ? "本地 CPU 排序引擎就绪：blink-multilingual-64M-int8（256维，跨语言语义校验 0.56）"
        : `${req?.jev_model?.trim() || previewSettings.jev_model} /decisions 返回有效校准分`,
    jev_degraded: false,
  }));
}

// 38. check_chrome_bridge
export function checkChromeBridge(): Promise<ChromeBridgeDiagnostics> {
  return callCommand("check_chrome_bridge", undefined, () => ({
    connected: true,
    endpoint: "http://127.0.0.1:19825",
    extension_version: "1.4.2",
    platforms: [
      { platform: "twitter", logged_in: true, account_hint: "@dfbb", message: "会话有效" },
      { platform: "zhihu", logged_in: true, account_hint: "知乎已登录", message: "会话有效" },
      { platform: "weibo", logged_in: false, account_hint: null, message: "需要登录微博以同步收藏" },
      { platform: "reddit", logged_in: true, account_hint: "u/dfbb", message: "会话有效" },
    ],
    checked_at: new Date().toISOString(),
  }));
}

// 39. trigger_platform_login
export function triggerPlatformLogin(req: TriggerPlatformLoginRequest): Promise<TriggerPlatformLoginResult> {
  return callCommand("trigger_platform_login", { req }, () => ({
    platform: req.platform,
    started: true,
    logged_in: true,
    message: `已在 Chrome 打开 ${req.platform} 登录页并刷新登录态`,
  }));
}

// 40. list_job_runs
export function listJobRuns(limit = 20): Promise<JobRunRecord[]> {
  return callCommand("list_job_runs", { limit }, () => [
    {
      id: "job-102",
      job_kind: "daily_sync",
      started_at: "2026-12-19T07:00:02Z",
      finished_at: "2026-12-19T07:05:44Z",
      status: "succeeded",
      stats_summary: "RSS 119 源 + 6 平台搜索 + 4 平台收藏，去重后 29 条，JEV 放行 12 条",
      error_summary: null,
    },
    {
      id: "job-101",
      job_kind: "wiki_evolve",
      started_at: "2026-12-19T07:14:50Z",
      finished_at: "2026-12-19T07:15:12Z",
      status: "succeeded",
      stats_summary: "更新 1 篇 Wiki 页面，提交 git2 commit a4f81c2",
      error_summary: null,
    },
  ]);
}

// 41. open_external_path
export function openExternalPath(req: OpenExternalPathRequest): Promise<void> {
  return callCommand("open_external_path", { req }, () => {
    if (req.target.startsWith("http://") || req.target.startsWith("https://")) {
      window.open(req.target, "_blank", "noopener,noreferrer");
    }
  });
}

// 42. pick_directory
export function pickDirectory(req?: PickDirectoryRequest): Promise<string | null> {
  return callCommand("pick_directory", { req: req ?? null }, () => null);
}

// 43. sync_social_bookmarks
export function syncSocialBookmarks(): Promise<SyncBookmarksResult> {
  return callCommand("sync_social_bookmarks", undefined, () => ({
    fetched_count: 12,
    total_bookmarks: 42,
    bridge_connected: true,
    interest_gen_enqueued: true,
    interest_gen_queued_behind_active: false,
    message: "已抓取 12 条新收藏（累计 42 条），已自动启动关注点生成",
  }));
}

// 44. get_storage_directories
export function getStorageDirectories(): Promise<StorageDirectoriesStatus> {
  return callCommand("get_storage_directories", undefined, () =>
    structuredClone(previewStorageDirs)
  );
}

// 45. update_storage_directory
export function updateStorageDirectory(
  req: UpdateStorageDirectoryRequest
): Promise<UpdateStorageDirectoryResult> {
  return callCommand("update_storage_directory", { req }, async () => {
    const entry = previewStorageDirs.entries.find((e) => e.kind === req.kind);
    if (!entry) {
      throw new Error(`Unknown storage directory kind: ${req.kind}`);
    }
    const trimmed = req.new_path?.trim() || null;
    const nextPath = trimmed ?? entry.default_path;
    const isCustom = Boolean(trimmed && trimmed !== entry.default_path);
    entry.current_path = nextPath;
    entry.is_custom = isCustom;

    if (req.kind === "data_root") {
      for (const child of previewStorageDirs.entries) {
        if (child.kind === "data_root") continue;
        const nextDefault = `${nextPath}/${child.kind}`;
        child.default_path = nextDefault;
        if (!child.is_custom) {
          child.current_path = nextDefault;
        }
      }
    }

    const movedItemsCount = req.move_existing_contents ? 12 : 0;
    const appStatus = await getAppStatus();
    const restarting = Boolean(entry.requires_restart && req.restart_if_needed);
    return {
      directories: structuredClone(previewStorageDirs),
      app_status: appStatus,
      settings: structuredClone(previewSettings),
      moved_items_count: movedItemsCount,
      requires_restart: entry.requires_restart,
      restarting,
      message: req.move_existing_contents
        ? `已将「${entry.label}」切换至 ${nextPath}（已迁移 ${movedItemsCount} 项内容）`
        : `已将「${entry.label}」切换至 ${nextPath}（未移动原目录内容）`,
    };
  });
}

// 46. restart_app
export function restartApp(): Promise<void> {
  return callCommand("restart_app", undefined, () => {
    window.location.reload();
  });
}

// ---------------------------------------------------------------------------
// 6 Frozen Tauri Events
// ---------------------------------------------------------------------------

async function subscribeEvent<K extends EventName>(
  event: K,
  handler: (payload: EventMap[K]) => void
): Promise<UnlistenFn> {
  if (isTauriRuntime()) {
    return listen<EventMap[K]>(event, (ev) => handler(ev.payload));
  }
  const wrapped = (payload: unknown) => handler(payload as EventMap[K]);
  let set = localListeners.get(event);
  if (!set) {
    set = new Set();
    localListeners.set(event, set);
  }
  set.add(wrapped);
  return () => {
    set?.delete(wrapped);
  };
}

export const onSyncProgress = (h: (e: SyncProgressEvent) => void) => subscribeEvent("sync_progress", h);
export const onWikiEvolved = (h: (e: WikiEvolvedEvent) => void) => subscribeEvent("wiki_evolved", h);
export const onPiChatEvent = (h: (e: PiChatEvent) => void) => subscribeEvent("pi_chat_event", h);
export const onPiApprovalRequest = (h: (e: PiApprovalRequestEvent) => void) => subscribeEvent("pi_approval_request", h);
export const onStudioEvent = (h: (e: StudioEvent) => void) => subscribeEvent("studio_event", h);
export const onJobError = (h: (e: JobErrorEvent) => void) => subscribeEvent("job_error", h);
export const onInterestGeneration = (h: (e: InterestGenerationEvent) => void) =>
  subscribeEvent("interest_generation_event", h);
