# 翻译队列（独立后台内容翻译轨）垂直切片 TDD 工单计划

> 依据规格：`docs/specs/translation-queue-spec.md`（已通过两轮审计，`#191` PASS）
> 领域词汇：严格遵循 `GLOSSARY.md`（**翻译队列**、**内容翻译**、**免费翻译服务**、**文章**、**入选池**、**外部收藏**）
> 追踪方式：仅本地 Markdown 工单计划（不创建外部 GitHub/Linear Issue）
> 构建约束：**所有 Rust 构建、测试与 Clippy 仅在 `mac-host` 经 `mac-host` MCP `Shell` 执行，且每次构建前必须先执行 `cargo-reclaim . --all --yes`**；严禁在本地 Linux 环境编译 Rust。

---

## 执行概览与波次编排（Execution Waves）

本方案将规格拆分为 **4 个高内聚、端到端可验证的垂直切片（`TQ-1` → `TQ-4`）**，按 **4 个顺序波次（Wave 1 → Wave 4）** 推进：

| Wave | Ticket | 阻塞依赖（Blocked by） | 垂直交付能力 | 并行性说明 |
|---|---|---|---|---|
| **Wave 1** | **TQ-1** | None（可立即启动） | `ideadig-core` 纯内存**翻译队列** + 四档 SQL 扫描 + 免费单篇/标题批翻译 + 解除冷启动内联翻译 | 单独执行；为整个 `src-tauri` 层提供领域类型与核心 API |
| **Wave 2** | **TQ-2** | `TQ-1` | `TaskCoordinator` 独立第 5 轨 + `HostEvent` 广播 + 全量采集生产者接入 + 驱逐/暂停/退避/围栏 + 10 项无头集成测试 | 单独执行；依赖 `TQ-1` 的 `ideadig-core` 新 API，替换旧 RSS 回填轨 |
| **Wave 3** | **TQ-3** | `TQ-2` | Tauri IPC 命令 + `AppStatus.content_translation` + 存储切换/清除/设置恢复钩子 + `bindings.ts` 自动重生成 + 前端 IPC/`previewAdapter` 契约 | 单独执行；确保 Rust Specta 生成物与前端 TS 契约在同一切片原子对齐、双端全绿 |
| **Wave 4** | **TQ-4** | `TQ-3` | 设置页第 5 张进度卡（**内容翻译进度（独立线程）**）+ 第 6 个实时日志页签（**内容翻译**）+ 全局事件流接线 + 全量终态回归 | 单独执行；依赖 `TQ-3` 的 `bindings.ts`、`types.ts`、`ipc.ts` |

### 为何 4 个波次严格串行（零文件冲突分析）

1. **Wave 1 (`TQ-1`) → Wave 2 (`TQ-2`)**：`TQ-2` 的 `task_coordinator.rs` 与 `state.rs` 直接消费 `TQ-1` 新增的 `TranslationQueue`、`TranslationTier`、`TranslationSource`、`list_untranslated_items`、`translate_queue_body`/`translate_queue_titles` 并移除旧符号。
2. **Wave 2 (`TQ-2`) → Wave 3 (`TQ-3`)**：`TQ-3` 的 IPC 命令与命令级生命周期钩子直接调用 `TQ-2` 的 4 个 `TaskCoordinator`/`AppState` 公共方法；`apps/desktop/src-tauri/src/commands.rs` 按 Wave 2 Phase 1（仅加 6 个 DTO 结构体并迁移 5 处旧回填调用，保 `wiring_tests` 与 `bindings.ts` 绿灯）→ Wave 3 Phase 2（暴露 2 个新命令、`AppStatus.content_translation` 与剩余命令钩子并重生成 `bindings.ts`）顺序交接，零并发冲突。
3. **Wave 3 (`TQ-3`) → Wave 4 (`TQ-4`)**：`TQ-3` 在重生成 `bindings.ts` 的同时原子更新 `ui/src/lib/{types.ts [Phase 1], ipc.ts, previewAdapter.ts, __tests__/ipc-contract.test.mjs}`，避免 `bindings.ts` 与前端契约脱节；同时将 `types.ts` 中 `SyncLogEntry["category"]` 扩展 `"content_translation"` 的 1 行改动放在 Wave 4 `TQ-4`（Phase 2）与 `CollectionScheduleSubview.tsx::resolveCategory` 同步落地，避免 `TQ-3` 运行 `pnpm --dir apps/desktop/ui build`（`tsc --noEmit`）时在 `CollectionScheduleSubview.tsx:1331` 触发 `TS2322`。`settingsState.ts` 的 12 条 `tq_*` 标签仅 ~25 行，合并在 `TQ-4` 交付避免过度碎片化。

---

## 文件所有权矩阵（File Ownership Map）

| Ticket | 独占 / 顺序拥有文件 |
|---|---|
| **TQ-1** (Wave 1) | `crates/ideadig-core/src/translation_queue.rs` **(NEW)**<br>`crates/ideadig-core/src/translation.rs`<br>`crates/ideadig-core/src/db.rs`<br>`crates/ideadig-core/src/cold_start.rs`<br>`crates/ideadig-core/src/lib.rs`<br>`crates/ideadig-core/tests/translation_free_fidelity_tests.rs` |
| **TQ-2** (Wave 2) | `apps/desktop/src-tauri/src/host_event.rs`<br>`apps/desktop/src-tauri/src/task_coordinator.rs`<br>`apps/desktop/src-tauri/src/state.rs`<br>`apps/desktop/src-tauri/src/lib.rs`<br>`apps/desktop/src-tauri/tests/task_coordinator_tests.rs`<br>`apps/desktop/src-tauri/src/commands.rs` *(Phase 1 — 顺序先于 TQ-3：仅增 §10 DTO 类型与替换 5 处旧 `trigger/cancel_rss_translation_backfill` 调用，不动 `AppStatus` 与 `build_specta_builder`)* |
| **TQ-3** (Wave 3) | `apps/desktop/src-tauri/src/commands.rs` *(Phase 2 — 顺序继 TQ-2 之后：`AppStatus.content_translation`、2 个新命令、`build_specta_builder` 及完整命令钩子)*<br>`apps/desktop/src-tauri/tests/wiring_tests.rs`<br>`apps/desktop/ui/src/lib/bindings.ts` *(由 `export_typescript_bindings` 自动重生成，严禁手改)*<br>`apps/desktop/ui/src/lib/types.ts` *(Phase 1 — 顺序先于 TQ-4：重导出 Specta 类型并新增 `ContentTranslationEvent`，暂不扩展 `SyncLogEntry["category"]`)*<br>`apps/desktop/ui/src/lib/ipc.ts`<br>`apps/desktop/ui/src/lib/previewAdapter.ts`<br>`apps/desktop/ui/src/lib/__tests__/ipc-contract.test.mjs` |
| **TQ-4** (Wave 4) | `apps/desktop/ui/src/lib/types.ts` *(Phase 2 — 顺序继 TQ-3 之后：为 `SyncLogEntry["category"]` 增加 `"content_translation"`)*<br>`apps/desktop/ui/src/views/settings/settingsState.ts`<br>`apps/desktop/ui/src/views/settings/__tests__/settings-state.test.mjs`<br>`apps/desktop/ui/src/App.tsx`<br>`apps/desktop/ui/src/views/SettingsView.tsx`<br>`apps/desktop/ui/src/views/settings/CollectionScheduleSubview.tsx` |

### 严禁触碰的既有未提交文件（Off-Limits）

工作区存在 **8 个既有未提交改动文件**（以及前期规格同步的 `GLOSSARY.md`），所有工单**严禁修改、格式化、暂存或回退**以下文件：

1. `crates/ideadig-connectors/src/arxiv.rs`
2. `crates/ideadig-connectors/src/social.rs`
3. `crates/ideadig-connectors/tests/connectors_tests.rs`
4. `crates/webcli/src/browser/cdp.rs`
5. `crates/webcli/src/browser/diting.rs`
6. `crates/webcli/src/browser/transport.rs`
7. `crates/webcli/src/lib.rs`
8. `crates/webcli/tests/diting_transport_fallback.rs`
9. `GLOSSARY.md`（既有规格对齐改动，保持原样）

同时严格遵守 Spec `Out of Scope`：不改动 `crates/free-translate/`、`crates/free-llm/`、`SyncStatusPill.tsx`、托盘/小组件 UI、阅读页手动翻译直连逻辑（`translate_feed_item` 仅删除末尾旧回填触发），不清理仅测试使用的 `list_untranslated_active_search_title_items` / `translate_active_search_titles_batch`。

---

## 工单明细（Vertical-Slice Tickets）

---

### TQ-1：`ideadig-core` 翻译队列内核、四档 SQL 扫描与免费单元翻译

- **Status**: `ready-for-agent`
- **Wave**: Wave 1
- **Blocked by**: None（可立即启动）
- **端到端交付行为（What to build）**：
  在 `ideadig-core` 中建成完整的**翻译队列**核心闭环：能够按 P0 主动搜索 > P1 RSS **入选池** > P2 **外部收藏** > P3 RSS 其余四档从 SQLite 扫描待译内容，在纯内存队列中完成去重、原地重排、跨档提升、动态分母、插队判定、来源驱逐与 ≤12 标题成批调度，通过**免费翻译服务**（`ContentTranslator::free_only`）执行单篇正文与标题批的取消安全落库，并彻底移除冷启动收藏同步内的阻塞式内联翻译。

#### File Ownership
- `crates/ideadig-core/src/translation_queue.rs` **(NEW)**
- `crates/ideadig-core/src/translation.rs`
- `crates/ideadig-core/src/db.rs`
- `crates/ideadig-core/src/cold_start.rs`
- `crates/ideadig-core/src/lib.rs`
- `crates/ideadig-core/tests/translation_free_fidelity_tests.rs`

#### Scope & Deliverables（对照 Spec 章节）
1. **纯内存队列模块**（Spec §1、§2、§4，`crates/ideadig-core/src/translation_queue.rs`）：
   - 实现 `TranslationTier`（`ActiveSearch = 0`、`RssPool = 1`、`Bookmarks = 2`、`RssRest = 3`；`ALL`、`source()`、`label()`）、`TranslationSource`（`ActiveSearch`、`Rss`、`Bookmarks`；`tiers()`）、`QueueEntry`、`QueueUnit`（含 `preempted_from: Option<TranslationTier>`）、`TierCounts`、`RunStats`、`UnitItemOutcome`（`Translated | Failed | Skipped`）、`pub const QUEUE_TITLE_BATCH_MAX: usize = 12`。
   - 实现 `TranslationQueue` 全部方法：`submit`、`next_unit`、`finish_unit`、`abort_unit`、`evict_source`、`in_flight`、`begin_run`、`end_run`、`stats`、`remaining`、`clear`、`is_empty`。
   - 严格实现 §4 规则：`item_id` 跨排队∪在途去重（在途重复提交忽略）；同档重提交按新顺序重排并将原档未出现项按原顺序接续其后；跨档只升不降（提升不增加 `total`）；仅 `run_active` 时动态增减 `total`（`end_run` 后冻结 `stats`）；取最高非空档队首（正文单篇或连续 ≤12 `title_only` 同档成批）；上一档位仍有排队项且新单元档位更高时置 `preempted_from = Some(prev_tier)`。
2. **统一需求判定与队列翻译单元**（Spec §2、§6、§12，`crates/ideadig-core/src/translation.rs`）：
   - 将 `RssTranslationNeed` / `rss_row_translation_need` 重命名为 `ItemTranslationNeed` / `item_translation_need`（来源无关，跳过已中文与未转写 YouTube 正文，`title_only = !needs_body && needs_title`）。
   - 将 `RSS_BACKFILL_CONSECUTIVE_FAILURE_LIMIT` 重命名并导出为 `pub const QUEUE_CONSECUTIVE_FAILURE_LIMIT: usize = 3`。
   - 新增 `QueueItemOutcome { Translated, Failed(String), Skipped, Cancelled }`、`ContentTranslator::translate_queue_body`（沿用 `translate_item_internal(..., Some(MAX_AUTO_TRANSLATE_CHARS), has_translated_title, Priority::Batch, Some(cancel))`；返回后落库前先判 `cancel.is_cancelled()` → `Cancelled` 零写库；`update_feed_item_translation` 返回 `Ok(false)` 或 `Err(CoreError::NotFound)` → `Skipped`；仅译出标题时走 `update_feed_item_translated_titles_batch`）与 `ContentTranslator::translate_queue_titles`（`translate_batch_slots` ≤12、`Priority::Batch`、`BatchMode::Standard`，沿用 `normalize_single_line_title`/`clean_translated_title_line`，落库前先判 `cancel.is_cancelled()`，逐条 `update_feed_item_translated_titles_batch` 映射 `1 => Translated` / `0 => Skipped` / 无译文 => `Failed`）。
   - 按 §12 删除 `MAX_CONCURRENT_RSS_BACKFILL_ITEMS`、`RssBackfillResult`、`translate_rss_backfill_rows` 及已无调用者的 `translate_feed_rows`。
3. **四档 SQL 扫描**（Spec §3、§12，`crates/ideadig-core/src/db.rs`）：
   - 将 `list_untranslated_rss_items` 替换为 `pub fn list_untranslated_items(&self, tier: TranslationTier, exclude_ids: &HashSet<String>) -> Result<Vec<QueueEntry>>`。
   - 精确实现 §3 公共未译谓词与 P0–P3 来源谓词及 `ORDER BY`（无 `LIMIT`，P2 排除 `read_state = 'useless'`，Rust 侧经 `item_translation_need(&row).any()` 与 `!exclude_ids.contains(&row.id)` 过滤并返回轻量 `QueueEntry`）。
4. **移除冷启动内联收藏翻译**（Spec §7、§12，`crates/ideadig-core/src/cold_start.rs`）：
   - 删除 `sync_bookmarks_for_interests_with_progress` 中 `// Auto-translate newly synced ...` 整段（`seen_translate_ids`、`bookmarks_to_translate`、`translate_feed_rows`、`"正在翻译英文收藏"` 进度上报）。
   - 删除 `ColdStartService.free_translator` 字段及 `with_free_translator` 构建器。
5. **导出同步**（Spec §2、§12，`crates/ideadig-core/src/lib.rs`）：
   - 声明 `pub mod translation_queue;` 并重导出全部新增核心类型与常量；移除 `RssBackfillResult`、`RssTranslationNeed`、`rss_row_translation_need`。

#### TDD Red → Green → Refactor Test Plan
1. **Red 阶段 — 纯内存队列单测**（`crates/ideadig-core/src/translation_queue.rs` 内 `#[cfg(test)]`）：
   - 先写覆盖 Testing Decisions §1 全部规则的单元测试（编译/运行红灯）：
     - 四档优先级 P0→P3 出队顺序；
     - `item_id` 排队去重与在途项重提交忽略；
     - 同档重提交按新序原地重排且保留原档其余项相对顺序；
     - P3→P1 跨档提升且不增加 `total`，P0→P3 永不降级；
     - 同档连续 `title_only` 最多 12 条成批，遇正文条目即截断且绝不跨档合并；
     - `preempted_from` 仅在更高档接管且原档仍有剩余时为 `Some(prev)`；
     - `evict_source(Rss)` 同时清 P1+P3 排队项、不动在途、运行中扣减 `total`；
     - `abort_unit` 清在途并按单元条数扣减 `total`；
     - 动态分母（运行中新增使 `total` 增长、`end_run` 后 `submit`/`evict_source` 不改冻结 `stats`、`begin_run` 重置 `0/N`）；
     - `finish_unit` 对 `Translated`/`Failed`/`Skipped` 计数、`in_flight` 返回 `(tier, first_title, len)`、`clear` 清空但保留 `stats`。
2. **Red 阶段 — 核心扫描与翻译集成测试**（`crates/ideadig-core/tests/translation_free_fidelity_tests.rs`）：
   - 删除 `cold_start_service_supports_free_translator`。
   - 迁移 `rss_backfill_translates_general_rss_and_title_only_without_primary_llm`（复用 `build_mock_free_translator` + 内存 SQLite）为 4 个针对 seam 的测试：
     - `item_translation_need_handles_three_sources_skips_zh_and_untranscribed_youtube`
     - `list_untranslated_items_enforces_four_tier_sql_predicates_order_and_exclusions`（播种不同 `in_pool`/`rank_score`/`feed_date`/`fetched_at`、`exclude_ids` 与 `read_state = 'useless'` 收藏）
     - `translate_queue_body_writes_skips_deleted_or_mutated_and_aborts_write_on_cancel`（含已删行 → `Skipped`、`raw_text` 并发变更 → `Skipped`、传输返回 `Ok` 后已取消 → `Cancelled` 且零写库）
     - `translate_queue_titles_batches_up_to_12_skips_deleted_and_aborts_write_on_cancel`
3. **Green → Refactor**：依次实现 `translation_queue.rs`、`translation.rs`、`db.rs`、`cold_start.rs`、`lib.rs`，全部跑绿后清理无用导入并消除所有 Clippy 警告（不留任何临时兼容 shim）。

#### Acceptance Criteria
- [ ] `TranslationQueue` 全部 14 项纯内存规则单测通过。
- [ ] `item_translation_need`、`list_untranslated_items`（P0–P3 谓词/排序/`exclude_ids`/排除 `useless`）、`translate_queue_body` 与 `translate_queue_titles`（取消零落库、删行 `Skipped`、≤12 标题批）测试全绿。
- [ ] `cold_start.rs` 不再包含任何翻译调用或 `free_translator` 字段；`ideadig-core` 旧 RSS 回填符号已按 Spec §12 清除。

#### Verification Commands（仅在 `mac-host` 经 `mac-host` MCP `Shell` 执行）
```bash
zsh -lic 'cd /Users/dfbb/Sites/apps/ideadig && cargo-reclaim . --all --yes \
  && cargo test -p ideadig-core translation_queue \
  && cargo test -p ideadig-core --test translation_free_fidelity_tests \
  && cargo test -p ideadig-core --test core_pipeline_tests \
  && cargo clippy -p ideadig-core --all-targets -- -D warnings'
```
> 注：因遵循 YAGNI 不保留废弃兼容层，`ideadig-desktop` 将在 Wave 2 `TQ-2` 完成迁移后恢复全 workspace 编译与测试。

---

### TQ-2：`TaskCoordinator` 独立第 5 翻译轨、生产者接入与无头集成测试

- **Status**: `ready-for-agent`
- **Wave**: Wave 2
- **Blocked by**: `TQ-1`
- **端到端交付行为（What to build）**：
  将后台 RSS 翻译回填全面替换为进程内独立第 5 条异步轨——**翻译队列**（单 worker 串行、仅用**免费翻译服务**、零付费主模型调用），把主动搜索、RSS、外部收藏、冷启动收藏、调度器 tick、应用启动与存储迁移/退出生命周期全部接入统一 seam，并通过无头 `MemoryHostEventAdapter` + 桩免费翻译传输验证插队、驱逐、中断、退避与双围栏并发安全。

#### File Ownership
- `apps/desktop/src-tauri/src/host_event.rs`
- `apps/desktop/src-tauri/src/task_coordinator.rs`
- `apps/desktop/src-tauri/src/state.rs`
- `apps/desktop/src-tauri/src/lib.rs`
- `apps/desktop/src-tauri/tests/task_coordinator_tests.rs`
- `apps/desktop/src-tauri/src/commands.rs` *(Phase 1 — 顺序先于 `TQ-3`：仅定义 §10 的 6 个 DTO 结构体并替换 5 处已删除的 `trigger/cancel_rss_translation_backfill` 调用以保证 `ideadig-desktop` 与现有 `bindings.ts` 保持编译与绿灯；不改动 `AppStatus` 字段与 `build_specta_builder`)*

#### Scope & Deliverables（对照 Spec 章节）
1. **DTO 类型与事件端口**（Spec §10，`commands.rs` Phase 1 + `host_event.rs`）：
   - 在 `commands.rs` 定义 `ContentTranslationPhase`、`TranslationTierDto`、`TranslationTierCounts`、`ContentTranslationStatus`、`ContentTranslationEvent`、`ContentTranslationActionResult`（全部派生 `Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type`，`ContentTranslationPhase`/`TranslationTierCounts`/`ContentTranslationStatus` 另派生 `Default`；数值仅 `u32`，`backoff_until: Option<String>` 为 RFC3339）。
   - 在 `host_event.rs` 新增 `HostEventMessage::ContentTranslation(ContentTranslationEvent)`，在 `TauriHostEventAdapter` 中转发至 `app.emit("content_translation_progress", event)`（直接复用 `crate::commands::ContentTranslationEvent`，不另建载荷类型）。
2. **`TaskCoordinator` 翻译队列轨与串行 Worker**（Spec §5、§8、§9、§10、§12，`task_coordinator.rs`）：
   - 移除 `rss_translate_running` / `rss_translate_cancel` / `rss_translate_backoff_until`、`start_rss_translation_backfill_background`、`cancel_rss_translation_backfill`、`is_rss_translation_backfill_running`。
   - 新增叶子锁 `translation: Arc<Mutex<TranslationTrack>>`（追加至锁序注释末尾 `... -> interest_queue -> translation`；绝不跨 `.await` 持锁，持锁期间仅构造 `ContentTranslationStatus` 快照，解锁后再 `host_event.emit`）。
   - 实现 4 个外部 seam 公共方法：`submit_translation(&Arc<Self>, TranslationTrigger)`、`pause_translation(&self) -> u32`、`evict_translation_source(&self, TranslationSource) -> u32`、`translation_snapshot(&self) -> ContentTranslationStatus`，及私有 `cancel_translation_queue(&self)`。
   - 实现 §5 触发矩阵（`Startup` / `SchedulerTick` / `FreeServiceRecovered` / `Manual` / `Collected(TranslationSource)`）、存储迁移中返回 `Err("存储目录正在切换中…")`、扫描围栏（`worker_gen` 校验丢弃过期扫描结果）与代数围栏（worker 每次加锁判 `worker_gen != my_gen` 立即无副作用退出）。
   - 实现串行 worker 主循环：启动探测 `probe_free_translator`（发 `tq_probe`；失败置 5 分钟冷却 `QUEUE_UNAVAILABLE_BACKOFF_SECS = 300`、发 `tq_backoff` warn 并保留队列）→ `next_unit`（`preempted_from` 发 `tq_preempt`，空队列 `end_run`、`Done`、发 `tq_completed`）→ 经 `spawn_blocking` 重读 `coord.db().get_feed_item(id)` → `ContentTranslator::free_only` 调用 `translate_queue_body` / `translate_queue_titles` → `finish_unit` + 会话 `failed_ids` + 发 `tq_item`/`tq_titles`/`tq_failed` + 节流发 `FeedTitlesTranslated`（每 5 条或 ≥3s，轮末必发）→ `Cancelled` 区分代数围栏退出与来源驱逐 `abort_unit` → 连续 3 单元失败（`QUEUE_CONSECUTIVE_FAILURE_LIMIT`）复探 `probe_free_translator`。
   - 按 §10 生成 `current_title`（单条为首条标题，多条为「《首条》等 N 条标题」）。
3. **生产者、驱逐、全量取消与宿主接线**（Spec §7、§8、`task_coordinator.rs`、`state.rs`、`lib.rs`、`commands.rs` Phase 1）：
   - `start_active_search_background`（`Some(Ok(stats))` 且 `!stats.active_search_all_skipped`）→ `Collected(ActiveSearch)`。
   - `start_rss_sync_background`（`Some(Ok(stats))`）→ `Collected(Rss)`。
   - `start_bookmark_sync_background`（`if has_synced { set_interest_inputs_dirty(true) }` 内、串行 `run_pending_wiki` 循环**之前**）→ `Collected(Bookmarks)`；`reset_existing == true` 时在 `clear_social_bookmarks()` 前调用 `evict_translation_source(Bookmarks)`（符合叶子锁序）。
   - `run_interest_generation_loop`（`bm_summary` 且 `synced_item_ids` 非空）→ `Collected(Bookmarks)`。
   - `restart_scheduler` 末尾 → `SchedulerTick`；`stop_scheduler` 与 `try_acquire_storage_migration` 成功获守卫后 → `cancel_translation_queue()`（发 `tq_cancelled`）。
   - `state.rs`：将 `trigger_rss_translation_backfill` / `cancel_rss_translation_backfill` 替换为 4 个 `TaskCoordinator` 方法的薄委托；删除 `reload_storage_paths` 末尾的 `"storage_reloaded"` 回填；删除构建 `ColdStartService` 处的 `.with_free_translator(...)`。
   - `lib.rs`：setup 中以 `tokio::spawn` 调 `submit_translation(Startup)` 替换原启动回填。
   - `commands.rs`（Phase 1 过渡接线，保编译）：`clear_rss_feed` 改调 `state.evict_translation_source(TranslationSource::Rss)`；`translate_feed_item` 删除末尾回填调用；`run_free_services_test` / `reset_free_service_cooldowns` / `apply_settings` 的原 `trigger_rss_translation_backfill` 替换为 `tokio::spawn` 提交 `FreeServiceRecovered`（`apply_settings` 的选择性条件、`clear_active_search_feed` 驱逐与 `apply_storage_directory_update` 在 `TQ-3` 完善）。

#### TDD Red → Green → Refactor Test Plan（`apps/desktop/src-tauri/tests/task_coordinator_tests.rs`）
1. **Red 阶段 — 扩展测试夹具 `setup_harness`**：
   - 支持注入基于桩 HTTP/传输的 `FreeTranslator`（支持 `tokio::sync::Notify` 阻塞闸门、按条目或全局失败开关、探测开关），并在本地 HTTP 桩 `StubServerState` 上增加主模型 LLM 请求计数器。
2. **Red 阶段 — 编写 10 项行为集成测试**（覆盖 Testing Decisions §3 除存储切换外的全部 10 项；断言 SQLite 终态与 `MemoryHostEventAdapter` 事件序列/快照，不断言内部字段）：
   - `translation_queue_preempts_rss_rest_with_active_search_between_units`（P3 正文在途 → `Collected(ActiveSearch)` → P3 完成后切至 P0 并发 `tq_preempt`）
   - `translation_queue_dedupes_grows_denominator_and_freezes_done_summary`（重复提交不变 `total`，新入队增大 `total`，排空冻结 `Done` 成功/失败数，新一轮从 `0/N` 开始）
   - `evict_translation_source_cancels_inflight_clears_rss_and_never_writes_deleted_rows`（P3 在途时 `evict_translation_source(Rss)` → 在途取消、RSS 排队清空、P0/P2 继续完成、被删行零写库）
   - `single_item_failure_skips_and_probe_failure_enters_5min_backoff`（单篇失败入跳过集不阻塞；探测失败进 `Backoff` 且 `backoff_until ≈ now+300s`；冷却中 `SchedulerTick` 不启动；`Manual` 清冷却/失败集重启）
   - `pause_translation_clears_queue_blocks_scheduler_and_generation_fence_isolates_old_worker`（中断置 `Paused`、`SchedulerTick` 不恢复、`Collected` 解除暂停；在途闸门未放行时 `pause` 后立即 `Manual` → 新 worker 跑完、旧 worker 放行后不改状态）
   - `scan_fence_discards_results_when_paused_mid_scan`（`SchedulerTick` 扫描期间 `pause_translation` → 扫描返回后不入队不启动，`phase` 保持 `Paused`）
   - `bookmark_reset_evicts_inflight_and_queued_bookmarks_synchronizing_totals`（P2 在途时 `start_bookmark_sync_background(reset_existing = true)` → 在途取消、P2 排队清空、`completed == total`）
   - `stop_scheduler_and_storage_migration_cancel_all_and_reject_submits`（`stop_scheduler` 清空置 `Idle` 发 `tq_cancelled`；持迁移守卫时 `submit_translation` 返回 `Err`）
   - `background_translation_makes_zero_primary_llm_requests`（整轮后台翻译后主模型本地 HTTP 桩请求数严格为 `0`）
   - `cold_start_bookmark_sync_skips_inline_translation_and_defers_to_queue`（`sync_bookmarks_for_interests_with_progress` 完成后行仍未译且无 `"正在翻译英文收藏"` 进度，随后 `Collected(Bookmarks)` 完成翻译）
3. **Green → Refactor**：实现 `host_event.rs`、`task_coordinator.rs`、`state.rs`、`lib.rs`、`commands.rs`（Phase 1），确认 10 项新测试与既有 `task_coordinator_tests`、`wiring_tests`（`bindings.ts` 未漂移）全绿，检查锁序与 Clippy 零警告。

#### Acceptance Criteria
- [ ] `TaskCoordinator` 具备独立第 5 轨（`translation` 叶子锁 + 单 worker），Spec §12 所列旧 RSS 回填符号全部清除。
- [ ] 全部 10 项 `task_coordinator_tests` 行为集成测试通过，主模型零请求，冷启动不再内联翻译。
- [ ] 现有 `wiring_tests::tauri_specta_exports_valid_typescript_and_matches_repo_bindings` 保持绿灯（无未同步的 bindings 漂移）。

#### Verification Commands（仅在 `mac-host` 经 `mac-host` MCP `Shell` 执行）
```bash
zsh -lic 'cd /Users/dfbb/Sites/apps/ideadig && cargo-reclaim . --all --yes \
  && cargo test -p ideadig-desktop --test task_coordinator_tests \
  && cargo test -p ideadig-desktop --test wiring_tests tauri_specta_exports_valid_typescript_and_matches_repo_bindings \
  && cargo clippy -p ideadig-core -p ideadig-desktop --all-targets -- -D warnings'
```

---

### TQ-3：Tauri IPC 命令、生命周期恢复钩子、`bindings.ts` 重生成与前端 IPC 契约

- **Status**: `ready-for-agent`
- **Wave**: Wave 3
- **Blocked by**: `TQ-2`
- **端到端交付行为（What to build）**：
  打通 Rust ↔ TypeScript 全栈 IPC 契约：在 `commands.rs` 暴露 `AppStatus.content_translation` 与 `trigger_content_translation` / `pause_content_translation` 两个命令，补齐存储切换后重扫、主动搜索非阻塞清除与免费翻译设置选择性恢复钩子，在 `mac-host` 自动重生成 `bindings.ts`，并同步更新前端 `types.ts`、`ipc.ts`、`previewAdapter.ts` 及双端契约测试，保持 Rust 与前端构建原子全绿。

#### File Ownership
- `apps/desktop/src-tauri/src/commands.rs` *(Phase 2 — 顺序继 `TQ-2` 之后)*
- `apps/desktop/src-tauri/tests/wiring_tests.rs`
- `apps/desktop/ui/src/lib/bindings.ts` *(自动重生成归属本工单，严禁手编)*
- `apps/desktop/ui/src/lib/types.ts` *(Phase 1 — 顺序先于 `TQ-4`：不修改 `SyncLogEntry["category"]`，避免 `CollectionScheduleSubview.tsx:1331` 在 `TQ-3` 阶段报 `TS2322`)*
- `apps/desktop/ui/src/lib/ipc.ts`
- `apps/desktop/ui/src/lib/previewAdapter.ts`
- `apps/desktop/ui/src/lib/__tests__/ipc-contract.test.mjs`

#### Scope & Deliverables（对照 Spec 章节）
1. **IPC 命令与 `AppStatus` 字段**（Spec §10，`commands.rs` Phase 2）：
   - `AppStatus` 新增 `#[serde(default)] pub content_translation: ContentTranslationStatus`，在 `build_app_status` 中读取 `state.translation_snapshot()`。
   - 新增 Tauri 命令并注册至 `build_specta_builder()` 的 `collect_commands!`（88 → 90）：
     - `trigger_content_translation()` → `submit_translation(Manual)`：`pending > 0` 返回 `{ accepted: true, pending, message: "已开始翻译 N 篇待译内容" }`；`pending == 0` 返回 `{ accepted: true, pending: 0, message: "已全部翻译" }`；存储迁移中返回 `Err`。
     - `pause_content_translation()` → `pause_translation()`：返回 `{ accepted: true, pending: 清空数, message: "已中断内容翻译" }`。
2. **命令级生命周期与恢复钩子**（Spec §7、§8、`commands.rs` Phase 2）：
   - `clear_active_search_feed`：在 DB 删除前调用 `state.evict_translation_source(TranslationSource::ActiveSearch)`；确认 `clear_rss_feed` 与 `clear_active_search_feed` 均不因**翻译队列**运行而拒绝（原有采集进行中与存储迁移拒绝检查保持）。
   - `apply_storage_directory_update`：成功路径（路径重映射与 `cleanup_sources` 之后、`build_app_status` 之前）显式 `drop(_migration_guard)`，再 `tokio::spawn` 调 `submit_translation(Startup)`；失败回滚路径不触发。
   - `apply_settings`：在与 `prev_deeplx_urls` 同处捕获 `prev_free_llm_fallback_enabled` 与 `prev_free_llm_auto_discover`；仅当 `deeplx_urls` 变化、提供了 `deeplx_token_input`，或 `free_llm_fallback_enabled` / `free_llm_auto_discover` 与保存前不同时触发 `FreeServiceRecovered`，修改其它无关设置时不触发。
   - 核实 `run_free_services_test`（仅 `translate_ok && !has_draft_override` 时 `FreeServiceRecovered`）、`reset_free_service_cooldowns`（`FreeServiceRecovered`）及 `translate_feed_item`（直连不变、不触发队列）。
3. **Specta `bindings.ts` 重生成**（Spec Testing Decisions §4、AC 11，`wiring_tests.rs` + `bindings.ts`）：
   - 在 `wiring_tests.rs::tauri_specta_exports_valid_typescript_and_matches_repo_bindings` 的 `expected_commands` 加入 `"trigger_content_translation"` 与 `"pause_content_translation"`。
   - **明确的重生成步骤**（在 `mac-host` 执行）：在测试中支持一次性 `UPDATE_BINDINGS=1` 写盘（或一次性调用 `export_typescript_bindings(&repo_bindings_path)`）生成 `apps/desktop/ui/src/lib/bindings.ts`，随后**不带任何环境变量**重跑 `wiring_tests`，断言 `bindings.ts` 与 `build_specta_builder()` 逐字节一致且无 `bigint`。
4. **前端 IPC 适配层与预览适配器**（Spec §11，`types.ts` Phase 1、`ipc.ts`、`previewAdapter.ts`）：
   - `lib/types.ts`（Phase 1）：从 `./bindings` 重导出 `ContentTranslationPhase`、`TranslationTierDto`、`TranslationTierCounts`、`ContentTranslationStatus`、`ContentTranslationActionResult`；新增 `ContentTranslationEvent` 接口（`stage: string`、`detail: string`、`level: "info" | "warn" | "error"`、`status: ContentTranslationStatus`，与 `SyncLogEntry["level"]` 严格对齐）。**暂不修改 `SyncLogEntry["category"]`**（留待 `TQ-4` 与 `CollectionScheduleSubview.tsx::resolveCategory` 同步更新，保证本波次 `tsc --noEmit` 零 `TS2322` 错误）。
   - `lib/ipc.ts`：新增 `onContentTranslationProgress`（订阅 `content_translation_progress`）、`triggerContentTranslation`、`pauseContentTranslation`（对齐 90 条 bindings 命令）。
   - `lib/previewAdapter.ts`：`PreviewEventMap` 新增 `content_translation_progress: ContentTranslationEvent`；为 `getAppStatus()` 与 `updateStorageDirectory()` 两处 mock `AppStatus` 补齐 `content_translation` 默认值；实现模拟版 `triggerContentTranslation` 与 `pauseContentTranslation` 并派发 `content_translation_progress` 事件。

#### TDD Red → Green → Refactor Test Plan
1. **Red 阶段 — Rust 接线与契约测试**（`apps/desktop/src-tauri/tests/wiring_tests.rs`）：
   - 更新 `expected_commands`（88 → 90）验证新命令与 `bindings.ts` 零漂移、零 `bigint`。
   - 新增 4 项命令级集成测试（覆盖 Testing Decisions §3 存储切换与 §7/§8/§10 钩子）：
     - `storage_directory_switch_enqueues_new_db_untranslated_items_after_guard_drop`（`apply_storage_directory_update` 成功后新库未译行被 `Startup` 入队，不报迁移中 `Err`）
     - `clear_rss_and_active_search_succeed_while_translation_running_and_evict_only_target_source`（翻译进行中可成功清除 RSS 或主动搜索，仅驱逐对应来源）
     - `apply_settings_triggers_free_service_recovery_only_on_free_translation_config_change`（保存无关配置不解除暂停/冷却；改动 `deeplx_urls`/`deeplx_token_input`/`free_llm_fallback_enabled`/`free_llm_auto_discover` 才触发 `FreeServiceRecovered`）
     - `trigger_and_pause_content_translation_and_app_status_snapshot`（`build_app_status` 携带 `content_translation`；空库触发返回 `"已全部翻译"` + `pending: 0`；中断返回 `accepted: true`）
2. **Red 阶段 — 前端 IPC 契约测试**（`apps/desktop/ui/src/lib/__tests__/ipc-contract.test.mjs`）：
   - 更新 Slice 4 命令数断言 `88 → 90`（自动覆盖 `ipc.triggerContentTranslation` / `ipc.pauseContentTranslation` 到 Rust 命令名的 1:1 映射）。
   - 新增 Slice 7 测试：验证 `onContentTranslationProgress` 订阅与取消订阅、`previewAdapter.getAppStatus().content_translation` 与 `updateStorageDirectory().app_status.content_translation` 默认结构，以及预览态调用 `triggerContentTranslation` / `pauseContentTranslation` 派发 `content_translation_progress` 事件。
3. **Green → Refactor**：完成 `commands.rs` Phase 2 → 在 `mac-host` 重生成 `bindings.ts` → 完成 `types.ts`、`ipc.ts`、`previewAdapter.ts` → 双端测试全绿后检查无多余转换代码。

#### Acceptance Criteria
- [ ] `AppStatus.content_translation` 与 `trigger_content_translation` / `pause_content_translation` 已注册并导出到 `bindings.ts`（90 条命令，零 `bigint`，零漂移）。
- [ ] 存储切换后新库自动 `Startup` 入队；翻译中可清除 RSS/主动搜索；`apply_settings` 仅在免费翻译配置变化时触发 `FreeServiceRecovered`。
- [ ] `wiring_tests`、`pnpm --dir apps/desktop/ui build`（`tsc --noEmit && vite build`）与 `ipc-contract.test.mjs`（90 命令）全部绿灯。

#### Verification Commands
1. **Rust 校验与 bindings 重生成验证**（仅在 `mac-host` 经 `mac-host` MCP `Shell` 执行）：
```bash
zsh -lic 'cd /Users/dfbb/Sites/apps/ideadig && cargo-reclaim . --all --yes \
  && cargo test -p ideadig-desktop --test wiring_tests \
  && cargo clippy -p ideadig-core -p ideadig-desktop --all-targets -- -D warnings'
```
2. **前端构建与 IPC 契约校验**：
```bash
pnpm --dir apps/desktop/ui build \
  && node --test apps/desktop/ui/src/lib/__tests__/ipc-contract.test.mjs
```

---

### TQ-4：设置页第 5 张进度卡片、第 6 个实时日志页签与全局事件接线

- **Status**: `ready-for-agent`
- **Wave**: Wave 4
- **Blocked by**: `TQ-3`
- **端到端交付行为（What to build）**：
  在桌面端设置页「采集进度」与「实时运行日志」向用户完整呈现独立后台**翻译队列**：用户可实时查看 **内容翻译进度（独立线程）** 卡片的状态徽标、动态分母进度条、当前档位与标题、四档剩余数与冷却恢复时间，点击 **立即翻译** / **中断** 控制队列，并在第 6 个日志页签 **内容翻译** 中筛选查看全部 12 类 `tq_*` 阶段日志。

#### File Ownership
- `apps/desktop/ui/src/lib/types.ts` *(Phase 2 — 顺序继 `TQ-3` 之后：仅扩展 `SyncLogEntry["category"]`)*
- `apps/desktop/ui/src/views/settings/settingsState.ts`
- `apps/desktop/ui/src/views/settings/__tests__/settings-state.test.mjs`
- `apps/desktop/ui/src/App.tsx`
- `apps/desktop/ui/src/views/SettingsView.tsx`
- `apps/desktop/ui/src/views/settings/CollectionScheduleSubview.tsx`

#### Scope & Deliverables（对照 Spec 章节）
1. **日志类型扩展、Stage 标签与纯展示辅助**（Spec §10、§11，`types.ts` Phase 2 + `settingsState.ts`）：
   - 在 `lib/types.ts`（Phase 2）将 `SyncLogEntry["category"]` 联合类型扩展 `"content_translation"`（与本工单中 `CollectionScheduleSubview.tsx::resolveCategory` 同步变更，保 `tsc --noEmit` 绿灯）。
   - 在 `LOG_STAGE_LABELS` 新增 §10 全部 12 个 stage：`tq_enqueue` 入队、`tq_probe` 连通性探测、`tq_item` 单篇完成、`tq_titles` 标题批完成、`tq_failed` 单篇失败、`tq_backoff` 冷却退避、`tq_preempt` 优先级切换、`tq_completed` 本轮完成、`tq_paused` 已中断、`tq_evicted` 来源清除、`tq_idle` 已全部翻译、`tq_cancelled` 已取消。
   - 在 `settingsState.ts` 补充精简纯函数（供组件与单测共用）：四档中文标签映射（`active_search` 主动搜索、`rss_pool` RSS 推荐、`bookmarks` 外部收藏、`rss_rest` RSS 其余）、`backoff_until` RFC3339 → 本地 `HH:MM` 格式化，以及支持 `"content_translation"`（含 `tq_*` 兜底）的日志分类解析函数。
2. **全局事件流与存储切换重置**（Spec §11，`App.tsx`）：
   - 新增 `liveTranslation: ContentTranslationStatus | null` 状态并订阅 `onContentTranslationProgress`：更新 `liveTranslation`，按每条事件向 `syncLogs` 追加 `SyncLogEntry { category: "content_translation", stage, detail, completed: status.completed, total: status.total, level }`（保持 `slice(-399)` 上限）。
   - 在 `handleStorageDirectorySwitched` 中与其它 `setLive*(null)` 一并调用 `setLiveTranslation(null)`。
   - 检查 `refreshStatus` 中的 `sameValue` 比较（避免因嵌套对象 `st.content_translation` 每次引用不同造成无意义重渲染）。
   - 将 `liveTranslation` 传入 `SettingsView`。
3. **命令触发与短暂空闲提示**（Spec §11，`SettingsView.tsx`）：
   - 计算 `translationStatus = liveTranslation ?? status?.content_translation ?? null`。
   - 实现 `translationActionPending`、`onTriggerTranslation`（调用 `triggerContentTranslation()` 并 `onNotify`；若返回 `pending === 0`，本地维持约 3s 的「已全部翻译」短暂提示态）与 `onPauseTranslation`（调用 `pauseContentTranslation()` 并 `onNotify`），将 4 个 props 透传至 `CollectionScheduleSubview`。
4. **第 5 张进度卡片与第 6 个日志页签**（Spec §11，`CollectionScheduleSubview.tsx`）：
   - 在「采集进度」页签、`4 平台外部收藏抓取进度（独立线程）` 卡片之后新增 **内容翻译进度（独立线程）** 卡片，复用既有轨道卡片结构/样式（圆点 + 阶段徽标 + `completed/total (pct%)` + `h-2` 进度条）：
     - 副标题：「仅使用免费翻译服务，按 主动搜索 > RSS 推荐 > 外部收藏 > RSS 其余 依次翻译标题与正文」
     - 状态徽标：`running` 翻译中（`--accent`）、`backoff` 冷却中 · `HH:MM` 恢复（`--warning`）、`paused` 已中断、`done` 已完成 · 成功 X / 失败 Y（`--success`）、`idle` 空闲；触发返回 `pending == 0` 时短暂（约 3s）显示「已全部翻译」。
     - 当前行（仅 `running` 时）：`[档位标签] current_title`。
     - 四档剩余：`主动搜索 n · RSS 推荐 n · 外部收藏 n · RSS 其余 n`。
     - 按钮：**立即翻译**（`Play`，`running` 或 `translationActionPending` 时禁用）；**中断**（`Square`，仅 `running`/`backoff` 或四档剩余总和 > 0 且非 pending 时可用）。
   - 实时日志区域：`logFilter` 联合类型与 `resolveCategory` 返回类型增加 `"content_translation"`；新增第 6 个页签 `内容翻译 (n)`；空态提示文案补充「内容翻译」。

#### TDD Red → Green → Refactor Test Plan（`apps/desktop/ui/src/views/settings/__tests__/settings-state.test.mjs`）
1. **Red 阶段**：
   - 新增 Slice 7 测试：
     - 断言 `LOG_STAGE_LABELS` 包含 §10 全部 12 个 `tq_*` 键且中文文案精确匹配；
     - 断言四档中文标签映射、RFC3339 冷却恢复时间 `HH:MM` 格式化（含 `null`/非法输入兜底）及 `content_translation` 日志分类解析（显式 `category` 与 `tq_*` 阶段回退）行为正确。
2. **Green → Refactor**：实现 `settingsState.ts`、`App.tsx`、`SettingsView.tsx`、`CollectionScheduleSubview.tsx`，通过 TypeScript 类型检查、Vite 打包及所有前端测试，随后在 `mac-host` 执行全仓终态验收回归。

#### Acceptance Criteria
- [ ] 设置页「采集进度」正确渲染第 5 张卡片 **内容翻译进度（独立线程）**（5 种状态徽标、动态分母进度条、当前档位+标题、四档剩余、**立即翻译**/**中断** 禁用态与 3s 「已全部翻译」提示）。
- [ ] 实时运行日志出现第 6 个页签 **内容翻译 (n)**，覆盖全部 12 个 `tq_*` stage 标签，空态文案同步更新。
- [ ] 全量终态回归命令在 `mac-host` 一次性全绿，且 8 个既有未提交文件与 `GLOSSARY.md` 保持原样未受污染。

#### Verification Commands
1. **本工单前端校验**：
```bash
pnpm --dir apps/desktop/ui build \
  && node --test apps/desktop/ui/src/views/settings/__tests__/settings-state.test.mjs \
  && node --test apps/desktop/ui/src/lib/__tests__/ipc-contract.test.mjs
```
2. **全量终态验收回归**（仅在 `mac-host` 经 `mac-host` MCP `Shell` 执行，覆盖 Spec Testing Decisions 全部门禁）：
```bash
zsh -lic 'cd /Users/dfbb/Sites/apps/ideadig && cargo-reclaim . --all --yes \
  && cargo test -p ideadig-core translation_queue \
  && cargo test -p ideadig-core --test translation_free_fidelity_tests \
  && cargo test -p ideadig-desktop --test task_coordinator_tests \
  && cargo test -p ideadig-desktop --test wiring_tests \
  && cargo clippy -p ideadig-core -p ideadig-desktop --all-targets -- -D warnings \
  && pnpm --dir apps/desktop/ui build \
  && node --test apps/desktop/ui/src/lib/__tests__/ipc-contract.test.mjs \
  && node --test apps/desktop/ui/src/views/settings/__tests__/settings-state.test.mjs'
```
