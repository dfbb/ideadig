# P04: `jev_relevance_decision` — JEV 单次多问相关性与信息增量判定

- **模块**：每日筛选与排序（Stage 1 初筛）
- **目标引擎**：JEV / Decisions 非生成决策模型（默认 OpenRouter `cloudflare/clef-flash`）
- **协议**：HTTP `POST` JSON（非 Chat Completions）

---

## Endpoint & Routing Contract

| 模式 | 端点 URL | 认证 Header | Model 字段 |
| --- | --- | --- | --- |
| **OpenRouter（默认/测试）** | `POST {{openrouter_base_url}}/decisions`（默认 `https://openrouter.ai/api/v1/decisions`） | `Authorization: Bearer {{openrouter_token}}` | `"cloudflare/clef-flash"` |
| **TypeSafe 直连** | `POST https://api.typesafe.ai/v1/systemone` | `Authorization: Bearer {{typesafe_api_key}}` | 按 TypeSafe 端点要求省略或透传 |

**硬红线**：
1. **严禁**向 `/chat/completions` 发送 `cloudflare/clef-flash`。
2. `state` 必须为 JSON Object；`questions` 必须为 JSON Object（Record），**严禁为数组**；每个问题使用 **`instructions`** 字段（严禁 `prompt`）。
3. `matched_node.criteria` 为 `Record<string, string>`，总键数严格 **`<= 255`**（最多 254 个活跃兴趣节点 + 固定 `"none"` 兜底键）。
4. **不可信数据边界**：`article.title`、`article.author`、`article.content` 经标准 JSON 转义后仅置于 `state.article` 中，绝不拼入 `questions.*.instructions` 或 `criteria`。
5. **四层认知边界**：JEV 仅产出筛选与主题路由信号，绝不据此生成或修改 `[MY_STANCE]`。

---

## HTTP POST Request JSON Template

> 调用方使用 `serde_json` 序列化构造以下结构（以下 `{{...}}` 表示运行时注入的值）：

```json
{
  "model": "cloudflare/clef-flash",
  "state": {
    "user_criteria": {{user_criteria_json}},
    "user_interests": {{user_interests_json}},
    "article": {
      "platform": "{{platform}}",
      "author": "{{author}}",
      "title": "{{title}}",
      "content": "{{content_truncated_1500}}"
    }
  },
  "questions": {
    "is_relevant": {
      "type": "noul",
      "instructions": "Is this candidate item substantially relevant to the user's interests or evaluation criteria?"
    },
    "matched_node": {
      "type": "choice",
      "instructions": "Which user interest node best matches this item? Choose 'none' if none fit well.",
      "criteria": {
        "{{node_id_1}}": "{{node_description_1}}",
        "{{node_id_n}}": "{{node_description_n}}",
        "none": "Does not substantially match any listed interest node"
      }
    },
    "info_gain": {
      "type": "score",
      "instructions": "How much new, concrete, high-signal information gain does this item provide?",
      "criteria": [
        "Noise, clickbait, promotional fluff, or purely repetitive",
        "Minor incremental news with little new evidence",
        "Useful factual update or solid technical/domain commentary",
        "High-signal primary data, deep technical breakdown, or structural shift",
        "Breakthrough evidence or rare synthesis that meaningfully updates prior beliefs"
      ]
    },
    "novel_topic_signal": {
      "type": "noul",
      "instructions": "Does this item reveal a valuable emerging subtopic adjacent to—but not yet covered by—the user's existing interest nodes?"
    }
  }
}
```

**模板变量说明**：
- `{{user_criteria_json}}`：来自 `profile.yaml` 的判断标准字符串数组
- `{{user_interests_json}}`：紧凑兴趣列表，每项 `"<node_id>: <节点名称与核心语义>"`
- `{{platform}}`、`{{author}}`、`{{title}}`、`{{content_truncated_1500}}`：候选条目的平台、作者、标题与截断至前 1,500 字的正文
- `{{node_id_k}}` / `{{node_description_k}}`：最多 254 个兴趣节点的 ID 与精准英文/中英判定描述（与固定键 `"none"` 合计 `<= 255`）

---

## Normalization, Threshold & Fallback Rules

1. **分值量纲归一化（强制）**：
   - `info_gain`（5 级 `score`）：`/decisions` 返回零基加权分 `raw_score ∈ [0.0, 4.0]`，客户端**必须**执行 `(raw_score / 4.0).clamp(0.0, 1.0)` 归一化后再落库 `jev_info_gain` 与参与排序。
   - `is_relevant`、`novel_topic_signal`（`noul`）：直接返回 `[0.0, 1.0]`，执行 `.clamp(0.0, 1.0)`。
   - `matched_node`（`choice`）：校验返回值精确存在于 `questions.matched_node.criteria` 键集合中，否则回退为 `"none"`。
2. **放行阈值与外部收藏豁免**：
   - **普通条目（`is_bookmark == false`）**：满足 `is_relevant >= 0.45` **或**（`novel_topic_signal >= 0.75 && info_gain >= 0.60`）放行进入 Stage 2 正文补全与 `P06` 总结。
   - **新增外部收藏（`is_bookmark == true`）**：**严禁按 `is_relevant` 淘汰**，无条件放行，仅使用 `matched_node` 与归一化后的 `info_gain`。
3. **自动降级熔断**：
   - 未配置 JEV 或接口返回 HTTP `403` / `429` / `5xx` / 超时熔断时，自动无缝切换至 **`P05`（`jev_llm_fallback_batch`）**，并将 `degraded` 置为 `true`（落库 `jev_degraded = true`）。

---

## Output Schema (`JevEvaluation`)

```json
{
  "is_relevant": 0.82,
  "matched_node": "node_agent_runtime",
  "info_gain": 0.78,
  "novel_topic_signal": 0.31,
  "degraded": false
}
```
