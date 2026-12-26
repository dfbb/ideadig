# 翻译队列（独立后台内容翻译轨）规格说明书（Spec）

> 状态：ready-for-agent（仅本地 spec，不发布外部 issue）
> 词汇：严格使用 `GLOSSARY.md` 的 **翻译队列**、**内容翻译**、**免费翻译服务**、**文章**、**入选池**、**外部收藏**。
> 约束来源：ADR `docs/adr/0001-free-translate-and-free-llm-fallback.md`（单向无环兜底拓扑）+ 已与用户确认的 Q1–Q11 决策。
> 所有 Rust 构建/测试仅在 `mac-host` 执行（见 Testing Decisions）。

---

## Problem Statement

当前外文**文章**与**外部收藏**的**内容翻译**分散在三条互不协调的路径上：

- **RSS**：`TaskCoordinator::start_rss_translation_backfill_background` 只覆盖 `platform = 'rss'` 行，按 `in_pool DESC, feed_date DESC, fetched_at DESC` 批量回填（2 并发），无法与其它来源统一排序，主动搜索结果完全不在后台翻译范围内。
- **外部收藏**：`ColdStartService::sync_bookmarks_for_interests_with_progress`（`crates/ideadig-core/src/cold_start.rs`）在收藏同步线程内**内联阻塞**翻译，且使用 `ContentTranslator::with_free_translator(.., self.llm)`——免费层耗尽时会消耗用户付费主模型；冷启动/收藏抓取进度因此被翻译拖慢。
- **用户可见性为零**：设置页「采集进度」只有 4 张轨道卡片，用户无法知道有多少内容待译、正在翻哪篇、为何停住（免费服务冷却），也无法手动开始或中断；实时日志没有翻译分类。
- **清除冲突**：`clear_rss_feed` 会整体取消回填；`clear_active_search_feed` 与翻译完全无协调。

用户视角：刚采集的主动搜索与入选池**文章**迟迟不出中文标题；收藏抓取卡在「正在翻译英文收藏」；后台翻译偶尔花费主模型额度；不知道翻译是否在跑。

## Solution

新增第 5 条进程内独立异步轨 **翻译队列**（与 `interest_gen`、`daily_sync`(RSS)、`active_search`、`bookmark_sync` 并列）：

- 各采集轨在持久化完成后只做一件事——向**翻译队列**提交来源；队列以 SQLite `feed_items.translated_title / translated_text` 为唯一事实源，按 **P0 主动搜索 > P1 RSS 入选池 > P2 外部收藏 > P3 RSS 其余**的优先级、单 worker 串行消费，每完成一篇（或一个 ≤12 条的标题小批）即检查是否有更高优先级任务插队。
- 后台**只用免费翻译服务**（`ContentTranslator::free_only`），零付费主模型调用；阅读页手动「翻译」保持现有交互直连路径（`Priority::Interactive` + 主模型兜底）。
- 设置页新增第 5 张卡片 **内容翻译进度（独立线程）**（状态、`completed/total` 进度条、当前来源与标题、四档剩余数、**立即翻译**/**中断**按钮），实时日志新增第 6 个页签 **内容翻译**。
- 清除 RSS / 主动搜索时只驱逐对应来源的排队项并取消属于该来源的在途项，其它来源不受影响；仅存储迁移、`stop_scheduler`/退出时整体取消并清空队列。

## User Stories

1. 作为读者，我希望主动搜索刚入库的外文**文章**最先得到中文标题与正文，以便第一时间浏览新搜索结果。
2. 作为读者，我希望 RSS **入选池**中的外文**文章**按「推荐日期新→排序分高」顺序优先翻译，以便今日阅读流尽快全中文。
3. 作为读者，我希望**外部收藏**在同步后自动排队翻译，而不是阻塞收藏抓取进度。
4. 作为读者，我希望非入选池的 RSS 文章也最终被翻译，但不抢占更重要内容。
5. 作为读者，我希望 RSS 采集进行中如果主动搜索完成，翻译立即切换到主动搜索结果（任务级插队），以便高价值内容不被长尾 RSS 堵住。
6. 作为读者，我希望一篇正文翻译中途不被打断（插队只发生在篇与篇之间），以便不浪费已完成的分块。
7. 作为读者，我希望只有外文标题的条目以小批（≤12 条）合并翻译，以便提升吞吐。
8. 作为读者，我希望已是中文的内容、未转写的 YouTube 正文占位不被送去翻译，以便不浪费免费额度。
9. 作为付费主模型用户，我希望后台翻译绝不调用我的主模型，以便不产生意外费用。
10. 作为读者，我希望阅读页手动点击「翻译」仍然立即执行，并在免费层耗尽时回退主模型，以便单篇阅读始终可用。
11. 作为读者，我希望同一篇文章被重复提交时不会重复排队，若以更高优先级（如从 RSS 其余进入入选池）或更新的排序分再次提交则原地提升位置。
12. 作为读者，我希望应用重启后未翻译完的内容自动续上，无需额外队列表。
13. 作为读者，我希望免费翻译服务恢复（测试通过、重置冷却、修改免费翻译配置）后翻译自动继续。
14. 作为读者，我希望调度器周期性补扫遗漏的未译内容，但在我手动中断或服务冷却期间不自动恢复。
15. 作为用户，我希望在设置页看到 **内容翻译进度（独立线程）** 卡片的状态徽标（翻译中/冷却中/已中断/已完成/空闲）。
16. 作为用户，我希望看到 `completed/total` 进度条，且本轮运行中新入队的内容会让分母增长。
17. 作为用户，我希望队列清空后卡片冻结显示本轮成功/失败数，直到下一轮从 `0/N` 开始。
18. 作为用户，我希望看到当前正在翻译的来源档位与标题。
19. 作为用户，我希望看到 `主动搜索 / RSS 推荐 / 外部收藏 / RSS 其余` 四档剩余数。
20. 作为用户，我希望点击 **立即翻译** 清除暂停/冷却/失败跳过集，重新扫描并立即开始；若无待译内容则提示「已全部翻译」。
21. 作为用户，我希望点击 **中断** 取消在途翻译、清空队列并保持暂停，调度器不会自动恢复。
22. 作为用户，我希望暂停后，新的采集提交、免费服务测试/重置或重启会自动解除暂停。
23. 作为用户，我希望单篇翻译失败只记录日志并在本会话跳过，不阻塞后续内容。
24. 作为用户，我希望免费翻译服务整体不可用时队列进入 5 分钟冷却并在卡片显示恢复时间，而不是反复失败刷日志。
25. 作为用户，我希望在实时日志 **内容翻译** 页签看到入队批次、连通性探测、单篇/标题批完成、单篇失败、冷却退避、插队切换与本轮汇总。
26. 作为用户，我希望翻译进行中也能清除 RSS 或主动搜索内容，被清除来源的排队项立即移出、在途项立即取消且绝不回写已删除行，其它来源继续。
27. 作为用户，我希望切换存储目录或退出应用时翻译整体停止并清空，避免写入旧库。
28. 作为读者，我希望翻译完成后阅读流与 RSS 小组件自动刷新显示中文标题（沿用 `feed_titles_translated` 事件）。
29. 作为开发者，我希望所有生产者只调用一个 `submit_translation(trigger)` 接口，而不必了解排序与去重细节。
30. 作为开发者，我希望队列的排序/去重/插队/分母规则是纯内存模块，可脱离 IO 单测。
31. 作为开发者，我希望通过内存 `HostEvent` adapter + 桩免费翻译传输在无窗口环境验证整条轨道行为。

---

## Implementation Decisions

> 说明：协调者要求本 spec 引用经核实的现有文件与符号，因此与 `/to-spec` 模板「不写路径」的默认不同，下文保留路径/符号并内联少量决定性类型形状。

### 1. 模块与 seam

| 模块 | 位置 | 职责 | 接口深度 |
|---|---|---|---|
| **TranslationQueue**（新，纯内存） | `crates/ideadig-core/src/translation_queue.rs` | 四档有序队列、去重、跨档提升、原地重排、按来源驱逐、取下一单元（正文单篇 / ≤12 标题批）、插队判定、运行计数（动态分母） | 内部 seam，无 IO，单测覆盖全部规则 |
| **item_translation_need + 队列翻译单元**（改） | `crates/ideadig-core/src/translation.rs` | 来源无关的翻译需求判定；单篇正文 / 标题批的免费翻译与落库 | 两个方法 |
| **list_untranslated_items**（改） | `crates/ideadig-core/src/db.rs` | 按档位 SQL 排序扫描未译行，返回轻量队列条目 | 一个方法 |
| **翻译队列轨**（新，替换 RSS 回填） | `apps/desktop/src-tauri/src/task_coordinator.rs` | worker 生命周期、探测/退避/暂停、失败跳过集、来源驱逐、事件广播 | **外部 seam**：4 个公共方法 |
| **事件端口** | `apps/desktop/src-tauri/src/host_event.rs` | 新增 `HostEventMessage::ContentTranslation(..)` → Tauri 事件 `content_translation_progress` | 1 个变体 |
| **IPC DTO / 命令** | `apps/desktop/src-tauri/src/commands.rs` | `AppStatus.content_translation`、`trigger_content_translation`、`pause_content_translation` | 2 命令 + 1 字段 |
| **UI** | `CollectionScheduleSubview.tsx`、`SettingsView.tsx`、`App.tsx`、`lib/ipc.ts`、`lib/types.ts`、`lib/previewAdapter.ts`、`settingsState.ts` | 第 5 张卡片 + 第 6 个日志页签 | props 4 个 |

唯一外部测试 seam 为 `TaskCoordinator` 的翻译轨公共方法（配合 `MemoryHostEventAdapter` 与桩免费翻译传输）；`TranslationQueue` 为其内部 seam。不引入新 trait。

### 2. 核心类型（`ideadig-core`，由 `lib.rs` 导出）

```rust
/// 优先级档位；派生 Ord：值越小优先级越高。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TranslationTier { ActiveSearch = 0, RssPool = 1, Bookmarks = 2, RssRest = 3 }
impl TranslationTier {
    pub const ALL: [Self; 4];                 // P0→P3
    pub fn source(self) -> TranslationSource;
    pub fn label(self) -> &'static str;       // 主动搜索 / RSS 推荐 / 外部收藏 / RSS 其余
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TranslationSource { ActiveSearch, Rss, Bookmarks }
impl TranslationSource { pub fn tiers(self) -> &'static [TranslationTier]; } // Rss => [RssPool, RssRest]

pub struct QueueEntry { pub id: String, pub tier: TranslationTier, pub title: String, pub title_only: bool }

pub struct QueueUnit {
    pub tier: TranslationTier,
    pub entries: Vec<QueueEntry>,                 // 1 条正文，或 1..=12 条 title_only
    pub preempted_from: Option<TranslationTier>,  // 上一单元档位仍有剩余且本单元档位更高时为 Some
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TierCounts { pub active_search: u32, pub rss_pool: u32, pub bookmarks: u32, pub rss_rest: u32 }

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunStats { pub completed: u32, pub total: u32, pub succeeded: u32, pub failed: u32 }

pub enum UnitItemOutcome { Translated, Failed, Skipped }   // Skipped：行已删/已译/raw_text 变化/无需翻译

impl TranslationQueue {
    pub fn submit(&mut self, tier: TranslationTier, ordered: Vec<QueueEntry>) -> u32; // 返回新增（非重复）数
    pub fn next_unit(&mut self) -> Option<QueueUnit>;   // 置为在途
    pub fn finish_unit(&mut self, outcomes: &[UnitItemOutcome]); // 清在途 + 计数
    pub fn abort_unit(&mut self);                        // 来源驱逐取消在途：清在途 + total -= 单元条数
    pub fn evict_source(&mut self, source: TranslationSource) -> u32; // 仅排队项
    pub fn in_flight(&self) -> Option<(TranslationTier, &str /*首条标题*/, usize /*条数*/)>;
    pub fn begin_run(&mut self);                         // run_active = true；stats = {0, len, 0, 0}
    pub fn end_run(&mut self);                           // run_active = false；冻结 stats
    pub fn stats(&self) -> &RunStats;
    pub fn remaining(&self) -> TierCounts;
    pub fn clear(&mut self);                             // 清排队 + 在途；不动 stats
    pub fn is_empty(&self) -> bool;                      // 无排队且无在途
}
```

`item_translation_need`：将 `rss_row_translation_need` / `RssTranslationNeed` 重命名为 `item_translation_need(row: &FeedItemRow) -> ItemTranslationNeed { needs_body, needs_title }`，逻辑不变但不再隐含 RSS：

- `needs_body = 无 translated_text && raw_text 非空 && !(YouTube && !full_text_fetched) && needs_zh_translation(title, raw_text)`
- `needs_title = 无 translated_title && needs_title_zh_translation(title)`
- `QueueEntry.title_only = !needs_body && needs_title`

### 3. 档位扫描 SQL（`Database::list_untranslated_items`）

```rust
pub fn list_untranslated_items(&self, tier: TranslationTier, exclude_ids: &HashSet<String>) -> Result<Vec<QueueEntry>>;
```

公共未译谓词（沿用现 `list_untranslated_rss_items`）：
`((trim(raw_text) != '' AND (translated_text IS NULL OR trim(translated_text) = '')) OR (trim(title) != '' AND (translated_title IS NULL OR trim(translated_title) = '')))`

| 档位 | 来源谓词 | ORDER BY |
|---|---|---|
| P0 `ActiveSearch` | `is_bookmark = 0 AND platform != 'rss'` | `in_pool DESC, CASE WHEN in_pool = 1 THEN rank_score END DESC, fetched_at DESC` |
| P1 `RssPool` | `is_bookmark = 0 AND platform = 'rss' AND in_pool = 1` | `COALESCE(feed_date,'') DESC, rank_score DESC, fetched_at DESC` |
| P2 `Bookmarks` | `is_bookmark = 1 AND read_state != 'useless'` | `fetched_at DESC` |
| P3 `RssRest` | `is_bookmark = 0 AND platform = 'rss' AND in_pool = 0` | `COALESCE(feed_date,'') DESC, fetched_at DESC` |

SQL 结果在 Rust 侧经 `item_translation_need(&row).any()` 过滤并跳过 `exclude_ids`（会话失败集），只返回 `QueueEntry`（不保留 `raw_text`）。无 limit：整档扫描。来源分类与 `clear_fetched_rss_items`（`is_bookmark = 0 AND platform = 'rss'`）/ `clear_fetched_active_search_items`（`is_bookmark = 0 AND platform != 'rss'`）的删除谓词严格一致。

### 4. 队列内存规则（`TranslationQueue`）

- **去重键**：`item_id`，范围 = 排队项 ∪ 在途项。在途项被再次提交时忽略。
- **同档重排**（rank_score 更新的原地提升）：`submit(tier, ordered)` 后该档顺序 = `ordered` 顺序，随后接上该档原有但不在 `ordered` 中的条目（保持原相对顺序）。
- **跨档提升**：若 id 已在优先级更低的档位，从原档移除并插入新档（不计入 `total` 增量）；若已在更高档位，忽略（永不降级）。
- **动态分母**：仅 `run_active`（`begin_run` 后、`end_run` 前）时：每个新增非重复 id 使 `total += 1`；`evict_source` 使 `total -= 驱逐数`；`abort_unit` 使 `total -= 在途条数`。`run_active == false` 时 `submit`/`evict_source` 不动 `stats`（冻结上一轮）。`finish_unit` 对每条 `completed += 1`，`Translated → succeeded += 1`，`Failed → failed += 1`，`Skipped` 只计 `completed`。
- **取单元**：取最高非空档队首；若队首为正文条目则单元 = 该条；若为 `title_only`，取该档队首起**连续**的 `title_only` 条目，最多 `QUEUE_TITLE_BATCH_MAX = 12`。
- **插队判定**：记录上一单元档位；若本单元档位更高且上一档位仍有排队项，`preempted_from = Some(上一档位)`。插队只发生在单元之间（正文单篇内的多 slot 批量照旧，不被打断）。

### 5. 翻译队列轨（`TaskCoordinator`）

新增字段（替换 `rss_translate_running` / `rss_translate_cancel` / `rss_translate_backoff_until`）：

```rust
translation: Arc<Mutex<TranslationTrack>>,   // 叶子锁：持有期间不得获取其它锁，不跨 await

struct TranslationTrack {
    queue: TranslationQueue,
    phase: TranslationPhase,                  // Idle | Running | Backoff { until } | Paused | Done
    worker_alive: bool,
    worker_gen: u64,                          // 代数围栏：pause / cancel 时 += 1 且置 worker_alive = false
    run_id: Option<String>,
    failed_ids: HashSet<String>,              // 会话失败跳过集
    run_cancel: Option<CancellationToken>,    // 暂停 / 全量取消
    unit_cancel: Option<(TranslationSource, CancellationToken)>, // 在途单元，按来源取消
}
```

公共接口（外部 seam）：

```rust
pub enum TranslationTrigger {
    Startup,                         // 应用启动、存储目录重载完成
    SchedulerTick,
    FreeServiceRecovered,            // run_free_services_test 通过 / reset_free_service_cooldowns / apply_settings 免费翻译配置变更
    Manual,                          // 立即翻译
    Collected(TranslationSource),    // 采集轨持久化完成
}
pub struct TranslationSubmitResult { pub pending: u32, pub started: bool }

pub async fn submit_translation(self: &Arc<Self>, trigger: TranslationTrigger) -> Result<TranslationSubmitResult, String>;
pub fn pause_translation(&self) -> u32;                                  // 中断；返回清空数
pub fn evict_translation_source(&self, source: TranslationSource) -> u32; // 清除来源
pub fn translation_snapshot(&self) -> ContentTranslationStatus;         // 供 AppStatus（§10 DTO）
fn cancel_translation_queue(&self);                                      // 私有：全量取消 + 清空
```

**触发矩阵**（`submit_translation`；存储迁移中一律 `Err("存储目录正在切换中…")`）：

| Trigger | 前置跳过条件 | 清暂停 | 清冷却 | 清 failed_ids | 扫描档位 | 启动 worker |
|---|---|---|---|---|---|---|
| `Startup` | — | ✓（重置整个 track） | ✓ | ✓ | P0→P3 | 有待译即启动 |
| `SchedulerTick` | 暂停中 / 冷却未到期 / worker 运行中 | ✗ | 到期则清 | ✗ | P0→P3 | 有待译即启动 |
| `FreeServiceRecovered` | — | ✓ | ✓ | ✓ | P0→P3 | 有待译即启动 |
| `Manual` | — | ✓ | ✓ | ✓ | P0→P3 | 有待译即启动；`pending == 0` 时发 `tq_idle`「已全部翻译」 |
| `Collected(src)` | — | ✓ | ✗ | ✗ | `src.tiers()` | 非冷却期即启动；运行中则并入（分母增长） |

`submit_translation` 流程：

1. 加锁：跳过判定、按矩阵清暂停/冷却/failed_ids，记 `gen = worker_gen`、克隆 `failed_ids`；解锁。
2. 经 `tokio::task::spawn_blocking` 调 `coord.db().list_untranslated_items(tier, &failed_ids)` 扫描各档。
3. 重新加锁：若 `worker_gen != gen`（扫描期间发生暂停 / 全量取消 / 存储迁移），丢弃扫描结果，返回 `{pending: 0, started: false}`。否则按 P0→P3 逐档 `queue.submit`，每批新增 > 0 时发 `tq_enqueue` 日志（如「外部收藏提交 8 篇待译（P2），队列共 40 篇」）。若需启动且 `!worker_alive`：**持锁内**执行 `queue.begin_run()`、新 `run_id`、新 `run_cancel`、`phase = Running`、`worker_alive = true`，并以当前 `worker_gen` 作为 `my_gen` `tokio::spawn` worker。`pending` = 提交后 `queue.remaining()` 合计。

扫描期间的来源驱逐不设围栏：被删行即便入队，也会在 Worker 步骤 3 重读时判为 `Skipped`，不写库。

**Worker 循环**（`tokio::spawn`；每次加锁先判 `worker_gen != my_gen` → 立即退出且不修改任何状态）：

1. `probe_free_translator(&ft, Some(run_cancel))` 并发 `tq_probe`。失败 → `queue.end_run()`、`phase = Backoff { until: now + 300s }`、`worker_alive = false`，发 `tq_backoff`（warn），队列保留，退出。
2. 加锁 `queue.next_unit()`；`None` → `queue.end_run()`、`phase = Done`、`worker_alive = false`，发 `tq_completed`「本轮完成：成功 X，失败 Y」，退出。`preempted_from` 为 Some 时发 `tq_preempt`「[主动搜索] 插队，暂停 [RSS 其余]」。设置 `unit_cancel = (tier.source(), token)`。
3. 解锁后经 `spawn_blocking` 用 `get_feed_item(id)` 重读行（取最新 `raw_text`）；行不存在或 `item_translation_need` 为空 → `Skipped`。
4. 翻译：`ContentTranslator::free_only(ft)`——正文调 `translate_queue_body`，标题批调 `translate_queue_titles`（见 §6）。
5. 加锁 `finish_unit`；`Failed` 加入 `failed_ids`；发 `tq_item` / `tq_titles` / `tq_failed`（warn）；有成功写入时发 `HostEventMessage::FeedTitlesTranslated`（沿用现节流：每 5 条或 ≥3s 一次，轮末必发）。
6. 单元返回 `Cancelled`：若 `worker_gen != my_gen`（暂停/全量取消，已自行清空并广播）→ 退出；否则为来源驱逐 → 加锁 `queue.abort_unit()`，不计失败、继续下一单元。
7. 连续失败单元数达 3（沿用 `RSS_BACKFILL_CONSECUTIVE_FAILURE_LIMIT`，改名 `QUEUE_CONSECUTIVE_FAILURE_LIMIT`）→ 重新 `probe_free_translator`：失败 → Backoff（同步骤 1，队列保留）；通过 → 计数清零继续（判定为单篇失败）。

```mermaid
stateDiagram-v2
    [*] --> Idle
    Idle --> Running: submit 且有待译
    Done --> Running: submit 且有待译（新一轮 0/N）
    Running --> Done: 队列排空（冻结成功/失败）
    Running --> Backoff: 探测失败 / 连续失败后复探失败
    Backoff --> Running: Manual / FreeServiceRecovered / 到期后 SchedulerTick
    Running --> Paused: 中断
    Backoff --> Paused: 中断
    Paused --> Running: Manual / FreeServiceRecovered / Collected / Startup
    Running --> Idle: stop_scheduler / 存储迁移（全量取消）
```

`Backoff` 期间 `Collected` 只入队不启动；`Paused` 期间 `SchedulerTick` 不扫描不恢复。

### 6. 队列翻译单元（`ContentTranslator`，替换 `translate_rss_backfill_rows` / `RssBackfillResult`）

```rust
pub async fn translate_queue_body(&self, db: &Database, row: &FeedItemRow, cancel: CancellationToken) -> QueueItemOutcome;
pub async fn translate_queue_titles(&self, db: &Database, rows: &[FeedItemRow], cancel: CancellationToken) -> Vec<(String, QueueItemOutcome)>;
pub enum QueueItemOutcome { Translated, Failed(String), Skipped, Cancelled }
```

- 正文：`translate_item_internal(kind, title, raw_text, Some(MAX_AUTO_TRANSLATE_CHARS), has_translated_title, Priority::Batch, Some(cancel))`，保留单篇内多 slot 批量；落库 `update_feed_item_translation(id, raw_text, ..)`：`Ok(true)` → Translated；`Ok(false)`（raw_text 并发变化）或 `Err(CoreError::NotFound)`（行已删）→ Skipped；正文译文为空仅有标题 → `update_feed_item_translated_titles_batch`。
- 标题批：`translate_batch_slots(TranslateBatchRequest { texts ≤ 12, Priority::Batch, BatchMode::Standard, cancel })`，清洗沿用 `normalize_single_line_title` / `clean_translated_title_line`；逐条落库 `update_feed_item_translated_titles_batch(&[(id, zh)])`（签名不变）：返回 `1` → Translated，`0`（行已删 / 已有译名）→ Skipped；该条无译文 → Failed。
- 取消：翻译调用返回后（无论 `Ok` 或 `Err`）、任何落库前先判 `cancel.is_cancelled()` → `Cancelled`，**不写库**。不依赖错误类型：`translate_item_internal` 把取消转为 `CoreError::Llm` 字符串，且最后一批返回 `Ok` 后取消时仍返回 `Ok`。
- 后台 worker 只构造 `ContentTranslator::free_only`（Q4：零付费主模型）。

### 7. 生产者接入点（精确调用位置）

| 生产者 | 位置 | 改动 |
|---|---|---|
| 主动搜索 | `start_active_search_background` 的 `Some(Ok(stats))` 且 `!stats.active_search_all_skipped` 分支（`RecommenderPipeline` 已持久化） | 追加 `submit_translation(Collected(ActiveSearch))` → P0 |
| RSS | `start_rss_sync_background` 的 `Some(Ok(stats))` 分支（`in_pool`/`rank_score` 已落库） | 以 `submit_translation(Collected(Rss))` 替换 `start_rss_translation_backfill_background("rss_sync_completed", ..)` → P1+P3 |
| 收藏抓取 | `start_bookmark_sync_background` 的 `Some(Ok(summary))` 分支内 `if has_synced { set_interest_inputs_dirty(true) }` 块中，即串行 `run_pending_wiki` 循环**之前** | 追加 `submit_translation(Collected(Bookmarks))` → P2 |
| 冷启动收藏 | `run_interest_generation_loop` 中 `bm_report_slot...take()` 得到 `bm_summary` 且 `synced_item_ids` 非空 | 追加 `submit_translation(Collected(Bookmarks))` |
| 冷启动内联翻译 | `cold_start.rs::sync_bookmarks_for_interests_with_progress` 中 `// Auto-translate newly synced ...` 整段（`bookmarks_to_translate` 收集 + `translate_feed_rows` + `"bookmark_cluster"` 翻译进度） | **删除**；随之删除仅此处使用的 `ColdStartService.free_translator` 字段、`with_free_translator` 构建器及其调用（`state.rs` 构建 `ColdStartService` 处、`translation_free_fidelity_tests.rs::cold_start_service_supports_free_translator`）；`translate_feed_rows` 若无其它调用一并删除 |
| 调度 tick | `restart_scheduler` 循环末尾（位于 quiet/存储迁移跳过之后） | 以 `submit_translation(SchedulerTick)` 替换 `start_rss_translation_backfill_background("scheduler_tick", ..)` |
| 启动 | `lib.rs` setup | 以 `tokio::spawn` 调 `submit_translation(Startup)` 替换 `trigger_rss_translation_backfill("startup", ..)` |
| 存储重载 | `state.rs::reload_storage_paths` 末尾的 `"storage_reloaded"` 回填 | **删除**（此时调用方仍持迁移守卫，`submit_translation` 必返 `Err`）；改在 `commands.rs::apply_storage_directory_update` 成功路径（路径重映射与 `cleanup_sources` 之后、`build_app_status` 之前）显式 `drop(_migration_guard)`，再 `tokio::spawn` 调 `submit_translation(Startup)`。失败回滚路径不触发，由下次 `SchedulerTick` 补扫 |
| 免费服务测试 | `commands.rs::run_free_services_test`（`translate_ok && !has_draft_override`） | `FreeServiceRecovered` |
| 重置冷却 | `commands.rs::reset_free_service_cooldowns` | `FreeServiceRecovered` |
| 保存设置 | `commands.rs::apply_settings` | 仅当 `deeplx_urls` 变化（与 `prev_deeplx_urls` 比较）、提供了 `deeplx_token_input`，或 `free_llm_fallback_enabled` / `free_llm_auto_discover` 与保存前值不同（新增 `prev_free_llm_fallback_enabled` / `prev_free_llm_auto_discover`，与 `prev_deeplx_urls` 同处捕获）时 `FreeServiceRecovered`；否则不触发 |
| 阅读页手动翻译 | `commands.rs::translate_feed_item` | 直连路径保持不变；删除末尾 `trigger_rss_translation_backfill("manual_translate_succeeded", ..)` |

`AppState` 中 `trigger_rss_translation_backfill` / `cancel_rss_translation_backfill` 替换为对上述 4 个 `TaskCoordinator` 方法的薄委托。

### 8. 清除与生命周期（Q8）

- `clear_rss_feed`：以 `evict_translation_source(Rss)` 替换 `cancel_rss_translation_backfill()`（在 DB 删除前调用）；`clear_active_search_feed`：在 DB 删除前调用 `evict_translation_source(ActiveSearch)`。两者均**不再因翻译队列运行而拒绝**（原有「采集进行中拒绝」检查保持）。`start_bookmark_sync_background(reset_existing = true)`：在 `clear_social_bookmarks()` 前调用 `evict_translation_source(Bookmarks)`（此处已持 `rss_status -> active_search_status -> bookmark_sync_status`，`translation` 作为叶子锁在其后获取，符合锁序）。
- `evict_translation_source(src)`：`queue.evict_source(src)` 移出排队项；若 `unit_cancel.0 == src` 则取消该 token；发 `tq_evicted`「RSS 已清除，移出 N 篇待译」。其它来源继续。
- 永不回写已删除行由两层保证：取消的单元不写库；驱逐与删除之间的竞态由 `update_feed_item_translation` 的 `NotFound` 与标题批 `WHERE id = ?` 的 0 行更新兜底（均映射为 Skipped）。
- 全量取消 + 清空（`cancel_translation_queue`：`worker_gen += 1`、`worker_alive = false`、取消 `run_cancel` 与 `unit_cancel`、`queue.clear()`、`queue.end_run()`、`phase = Idle`，发 `tq_cancelled`）仅在：`stop_scheduler`（覆盖 `stop_scheduler_and_watcher` / `shutdown_background_tasks` 退出路径与迁移内的停止）以及 `try_acquire_storage_migration` 成功获取守卫后。

### 9. 失败、暂停与冷却（Q11）

- 单篇失败：日志 `tq_failed` + 加入 `failed_ids`；后续扫描排除；`Manual` / `FreeServiceRecovered` / `Startup`（重启）清空。
- 全局不可用：5 分钟冷却（`QUEUE_UNAVAILABLE_BACKOFF_SECS = 300`），快照带 `backoff_until`；`Manual` / `FreeServiceRecovered` 立即清除。
- **中断**（`pause_translation`）：`worker_gen += 1`、`worker_alive = false`、取消 `run_cancel`（含在途单元）、`queue.clear()`、`queue.end_run()`（冻结当前 `RunStats`）、`phase = Paused`、发 `tq_paused`。旧 worker 不被等待，由代数围栏自行无副作用退出，紧随其后的提交可立即拉起新 worker。

### 10. 事件、AppStatus 与 Tauri 命令（数值字段仅 `u32`，时间为 RFC3339 字符串）

`host_event.rs`（同 crate，已 `use crate::commands::*`，直接复用下方 DTO，不另建载荷类型与互转）：

```rust
HostEventMessage::ContentTranslation(ContentTranslationEvent)   // → app.emit("content_translation_progress", event)
```

`translation` 持锁期间只构造 `ContentTranslationStatus` 快照，解锁后再 `host_event.emit`。`current_title` 由 `queue.in_flight()` 生成：`n == 1` 为首条标题，`n > 1` 为「《首条》等 N 条标题」。

不扩展 `SyncTrack`：`SyncProgressEvent` 形状无法承载四档剩余数与冷却时间；翻译轨用独立事件名，进度卡与日志共用一个载荷。

`commands.rs` DTO（`Type` 导出到 `bindings.ts`；以下类型均派生 `PartialEq, Eq` 供 `MemoryHostEventAdapter` 断言，`ContentTranslationPhase` / `TranslationTierCounts` / `ContentTranslationStatus` 另派生 `Default` 供 `AppStatus` 默认值）：

```rust
#[serde(rename_all = "snake_case")] pub enum ContentTranslationPhase { #[default] Idle, Running, Backoff, Paused, Done }
#[serde(rename_all = "snake_case")] pub enum TranslationTierDto { ActiveSearch, RssPool, Bookmarks, RssRest }
pub struct TranslationTierCounts { pub active_search: u32, pub rss_pool: u32, pub bookmarks: u32, pub rss_rest: u32 }
pub struct ContentTranslationStatus {
    pub phase: ContentTranslationPhase, pub run_id: Option<String>,
    pub completed: u32, pub total: u32, pub succeeded: u32, pub failed: u32,
    pub active_tier: Option<TranslationTierDto>, pub current_title: Option<String>,
    pub remaining: TranslationTierCounts, pub backoff_until: Option<String>,
}
pub struct ContentTranslationEvent { pub stage: String, pub detail: String, pub level: String /* info|warn|error */, pub status: ContentTranslationStatus }
pub struct ContentTranslationActionResult { pub accepted: bool, pub pending: u32, pub message: String }
```

- `AppStatus` 新增 `#[serde(default)] pub content_translation: ContentTranslationStatus`，由 `build_app_status` 读取 `task_coordinator().translation_snapshot()`。
- 新命令（加入 `build_specta_builder` 的 `collect_commands!`）：
  - `trigger_content_translation()` → `submit_translation(Manual)`；`pending > 0` → `{accepted: true, message: "已开始翻译 N 篇待译内容"}`；`pending == 0` → `{accepted: true, pending: 0, message: "已全部翻译"}`；迁移中 → `Err`。
  - `pause_content_translation()` → `pause_translation()`；`{accepted: true, pending: 清空数, message: "已中断内容翻译"}`。
- 日志 stage 契约（`settingsState.ts::LOG_STAGE_LABELS` 新增）：`tq_enqueue` 入队、`tq_probe` 连通性探测、`tq_start` 开始翻译、`tq_item` 单篇完成、`tq_titles` 标题批完成、`tq_failed` 单篇失败、`tq_backoff` 冷却退避、`tq_preempt` 优先级切换、`tq_completed` 本轮完成、`tq_paused` 已中断、`tq_evicted` 来源清除、`tq_idle` 已全部翻译、`tq_cancelled` 已取消。

### 11. UI 契约

- `lib/types.ts`：`SyncLogEntry.category` 增加 `"content_translation"`；新增 `ContentTranslationEvent` 接口（`status` 引用 `bindings.ts` 的 `ContentTranslationStatus`）。
- `lib/ipc.ts`：`onContentTranslationProgress`（订阅 `content_translation_progress`）、`triggerContentTranslation`、`pauseContentTranslation`。
- `lib/previewAdapter.ts`：`PreviewEventMap` 增加 `content_translation_progress`；实现两个新命令（模拟）；两处 mock `AppStatus` 补 `content_translation` 默认值。
- `App.tsx`：持有 `liveTranslation: ContentTranslationStatus | null`；每个事件追加一条 `SyncLogEntry { category: "content_translation", stage, detail, completed: status.completed, total: status.total, level }`（沿用 `slice(-399)` 上限）；`handleStorageDirectorySwitched` 与其它 `setLive*(null)` 一起调用 `setLiveTranslation(null)`。
- `SettingsView.tsx` → `CollectionScheduleSubview` 新 props：`translationStatus?: ContentTranslationStatus | null`（`liveTranslation ?? status?.content_translation`）、`translationActionPending?: boolean`、`onTriggerTranslation?: () => void`、`onPauseTranslation?: () => void`。
- **卡片**：位于「采集进度」页签、`4 平台外部收藏抓取进度（独立线程）` 之后，标题 **内容翻译进度（独立线程）**，副标题说明「仅使用免费翻译服务，按 主动搜索 > RSS 推荐 > 外部收藏 > RSS 其余 依次翻译标题与正文」；结构/样式复用现有轨道卡片（圆点 + 阶段名 + `completed/total (pct%)` + `h-2` 进度条）。
  - 徽标：`running` 翻译中（accent）· `backoff` 冷却中 · HH:MM 恢复（warning）· `paused` 已中断 · `done` 已完成 · 成功 X / 失败 Y（success）· `idle` 空闲；`trigger` 返回 `pending == 0` 时本地短暂（约 3s）显示「已全部翻译」并 `onNotify`。
  - 当前行：`[档位标签] current_title`（仅 running 时）。
  - 四档剩余：`主动搜索 n · RSS 推荐 n · 外部收藏 n · RSS 其余 n`。
  - 按钮：**立即翻译**（`Play`，`running` 或 pending 时禁用）；**中断**（`Square`，仅 `running`/`backoff` 或剩余 > 0 时可用）。
- **日志页签**：`logFilter` 联合类型与 `resolveCategory` 返回类型增加 `"content_translation"`，新增第 6 个页签 `内容翻译 (n)`；空态文案补充「内容翻译」。

### 12. 删除/重命名清单

`start_rss_translation_backfill_background`、`cancel_rss_translation_backfill`、`is_rss_translation_backfill_running`、`rss_translate_*` 三字段、`AppState::trigger_rss_translation_backfill` / `cancel_rss_translation_backfill`、`Database::list_untranslated_rss_items`（→ `list_untranslated_items`）、`ContentTranslator::translate_rss_backfill_rows` + `RssBackfillResult`（→ §6）、`rss_row_translation_need` + `RssTranslationNeed`（→ `item_translation_need` + `ItemTranslationNeed`）、`MAX_CONCURRENT_RSS_BACKFILL_ITEMS`（串行后不再需要）、冷启动内联翻译段（§7）。`lib.rs` 导出同步更新。

---

## Testing Decisions

### 原则

只经接口测外部行为：断言 SQLite 最终状态、`MemoryHostEventAdapter` 事件序列与快照，不断言内部字段。桩只放在已有传输 seam（免费翻译传输、本地 HTTP 桩），不新增 mock trait。

### Seam 与测试模块

1. **`TranslationQueue` 单测**（`translation_queue.rs` 内 `#[cfg(test)]`）：档位优先、去重、同档按新顺序原地重排、P3→P1 跨档提升且不计分母、不降级、连续 `title_only` ≤12 成批且不跨档、`preempted_from` 判定、`evict_source` 只动排队项并扣减 `total`、`abort_unit` 清在途并扣减 `total`、运行中新增使 `total` 增长、`end_run` 后 `submit` 不改冻结 `stats`、`begin_run` 从 `0/N` 开始、`in_flight` 返回条数、`clear`。
2. **核心翻译/扫描**（迁移 `crates/ideadig-core/tests/translation_free_fidelity_tests.rs::rss_backfill_translates_general_rss_and_title_only_without_primary_llm`，复用 `build_mock_free_translator`）：
   - `item_translation_need` 覆盖 RSS / 主动搜索 / 收藏；已是中文跳过；未转写 YouTube 只译标题。
   - `list_untranslated_items` 四档的来源谓词与 ORDER BY（播种不同 `in_pool`/`rank_score`/`feed_date`/`fetched_at`），`exclude_ids` 生效，P2 排除 `useless`。
   - `translate_queue_body` / `translate_queue_titles` 正常落库；行已删 → `Skipped` 且不报错；取消 → `Cancelled` 且不写库；标题批 ≤12 slots。
3. **`TaskCoordinator` 翻译轨集成**（`apps/desktop/src-tauri/tests/task_coordinator_tests.rs`，扩展 `setup_harness` 使其可注入以桩传输构建的 `FreeTranslator`，桩传输支持 `tokio::sync::Notify` 闸门与失败开关）：
   - 优先级/插队：P3 正文在途时 `Collected(ActiveSearch)` → 在途单元完成后下一单元为 P0，事件含 `tq_preempt`。
   - 去重与动态分母：运行中重复提交不变 `total`，新条目使 `total` 增长；排空后 `phase = done` 冻结成功/失败，下一轮从 `0/N`。
   - 清除：P3 在途时 `evict_translation_source(Rss)` → 在途取消、RSS 排队项清空、P0/P2 继续完成；被删行 `translated_*` 未写入。
   - 失败/冷却：单篇失败进入跳过集且不阻塞；探测失败 → `backoff` 且 `backoff_until ≈ now+300s`；`SchedulerTick` 在冷却/暂停中不启动；`Manual` 清冷却、失败集并重启。
   - 中断：`pause_translation` 清空队列、`phase = paused`；`SchedulerTick` 不恢复；`Collected(..)` 解除暂停；在途单元闸门未放行时 `pause` 后立即 `Manual` → 新 worker 启动并跑完，旧 worker 放行后不改状态。
   - 扫描围栏：`SchedulerTick` 扫描（`spawn_blocking` 闸门）期间 `pause_translation` → 扫描返回后不入队、不启动，`phase` 仍为 `paused`。
   - 收藏重置：P2 在途时 `start_bookmark_sync_background(reset_existing = true)` → 在途取消、P2 排队清空、`completed == total`。
   - 存储切换：`apply_storage_directory_update` 成功后新库未译行被 `Startup` 入队（不返回迁移中 `Err`）。
   - 全量取消：`stop_scheduler` 后队列空、`phase = idle`、发 `tq_cancelled`；迁移中 `submit_translation` 返回 `Err`。
   - 零付费：harness 主模型 base URL 指向本地 HTTP 桩，整轮翻译后桩记录的 LLM 请求数为 0。
   - 冷启动收藏不再内联翻译：`sync_bookmarks_for_interests_with_progress` 完成后行仍未译、无 `"正在翻译英文收藏"` 进度，随后 `Collected(Bookmarks)` 完成翻译。
4. **契约**：`wiring_tests.rs::tauri_specta_exports_valid_typescript_and_matches_repo_bindings` 的 `expected_commands` 加入两个新命令并重新生成 `apps/desktop/ui/src/lib/bindings.ts`；`ipc-contract.test.mjs` Slice 4 命令数 `88 → 90`。

### Prior art

`task_coordinator_tests.rs`（`setup_harness` + `MemoryHostEventAdapter` + `wait_until` + 本地 HTTP 桩，如 `cancelling_slow_rss_sync_releases_lock_records_cancelled_event_and_allows_rerun`）；`translation_free_fidelity_tests.rs`（`build_mock_free_translator` / `MockDeepLxTransport` + 内存 SQLite）。

### 验证命令（仅在 `mac-host` 经 `mac-host` MCP `Shell` 执行，严禁本地 Linux 编译）

```bash
zsh -lic 'cd /Users/dfbb/Sites/apps/ideadig && cargo-reclaim . --all --yes \
  && cargo test -p ideadig-core translation_queue \
  && cargo test -p ideadig-core --test translation_free_fidelity_tests \
  && cargo test -p ideadig-desktop --test task_coordinator_tests \
  && cargo test -p ideadig-desktop --test wiring_tests \
  && cargo clippy -p ideadig-core -p ideadig-desktop --all-targets -- -D warnings \
  && pnpm --dir apps/desktop/ui build \
  && node --test apps/desktop/ui/src/lib/__tests__/ipc-contract.test.mjs'
```

---

## Acceptance Criteria

1. **Q1** `TaskCoordinator` 存在独立翻译轨（`translation` 状态 + 单 worker），与其它 4 轨互不阻塞；RSS 回填相关符号全部移除（§12）。
2. **Q2/Q7** 主动搜索成功完成后其未译条目进入 P0；RSS 完成后入选池进入 P1、其余进入 P3；收藏抓取与冷启动收藏同步后进入 P2；`cold_start.rs` 不再包含任何翻译调用；`translate_feed_item` 行为不变且不再触发队列。
3. **Q3** 四档 SQL 排序与 §3 完全一致；按 `item_id` 去重；更高档/新排序重提交原地提升；永不降级。
4. **Q10** worker 串行；正文单篇内多 slot 批量保留；`title_only` 同档连续 ≤12 成批；每单元之间重新选择最高档并在插队时记录 `tq_preempt`。
5. **Q4** 需求判定统一为 `item_translation_need`（三来源通用、跳过中文与未转写 YouTube 正文）；后台仅构造 `ContentTranslator::free_only`，测试证明主模型零请求。
6. **Q5** 无新增表；`Startup`、`FreeServiceRecovered`（测试通过/重置冷却/免费翻译配置变更）、未暂停且非冷却的 `SchedulerTick` 均按 P0→P3 重扫 SQLite 入队。
7. **Q8** 翻译运行中可清除 RSS / 主动搜索、可清空重抓外部收藏：仅驱逐对应来源排队项、仅取消属于该来源的在途项（`completed/total` 同步扣减）、已删除行零回写，其它来源继续；仅 `stop_scheduler`/退出与存储迁移执行全量取消清空。
8. **Q6** 设置页出现第 5 张卡片 **内容翻译进度（独立线程）**，含徽标、`completed/total` 进度条、当前档位+标题、四档剩余、**立即翻译**/**中断**。
9. **Q9** 实时日志出现第 6 个页签 **内容翻译**，覆盖 §10 全部 `tq_*` stage。
10. **Q11** 动态分母与冻结汇总符合 §4/§5；单篇失败入会话跳过集；全局不可用 5 分钟冷却并在卡片显示恢复时间；立即翻译清暂停/冷却/失败集→重扫→探测→开始或提示「已全部翻译」；中断取消在途、清空、置暂停且 tick 不自动恢复，仅立即翻译、新采集提交、免费服务测试/重置或重启解除。
11. `bindings.ts` 与 `build_specta_builder()` 一致；验证命令在 `mac-host` 全绿。

## Out of Scope

- 阅读页手动翻译（`translate_feed_item`）与 `hydrate_feed_item` 内的交互翻译路径的任何改动（除删除末尾回填触发）。
- 新增持久化队列表、跨重启保留失败集或运行统计。
- 多 worker 并发、按来源配额、翻译预算/限速设置项。
- 后台翻译前的正文抓取/YouTube 转写（队列只翻译已有正文）。
- `free-translate` / `free-llm` crate 内部、`SyncStatusPill` 及托盘/小组件 UI 改动（小组件仅沿用 `feed_titles_translated` 刷新）。
- `crates/ideadig-connectors/` 与 `crates/webcli/` 下 8 个既有未提交文件。
- `list_untranslated_active_search_title_items` / `translate_active_search_titles_batch`（仅测试使用）的清理。

## Further Notes

- 与 `/to-spec` 默认流程的差异：Q1–Q11 已由用户确认，故跳过 seam 确认与外部 issue 发布；按协调者要求保留了经核实的文件路径与符号。
- 锁顺序：`translation` 为叶子锁，追加到现有注释 `rss_status -> active_search_status -> bookmark_sync_status -> interest_queue` 之后：可在持有前述锁时获取（如 §8 收藏重置），持有 `translation` 时不得获取任何其它锁。
- 每单元重读 `coord.db()`，与 `replace_services` 存储切换后的 `RwLock<Arc<Database>>` 语义一致。
- `GLOSSARY.md` 已含 **翻译队列** 与更新后的 **内容翻译** 定义（当前工作区未提交改动），本 spec 与之对齐，无需新增 ADR。
