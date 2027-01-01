import type { StudioProject_Serialize } from "../bindings";
import type { PreviewStore, TransportAdapter } from "./store";

const DUPLICATE_PAIR = ["concepts/local-first-wiki", "concepts/local-first-knowledge-base"] as const;
const RELATED_HEADING_RE = /^###\s+关联页面(?:\s|$)/;

function hashPageContent(text: string): string {
  let h = 0x811c9dc5;
  for (let i = 0; i < text.length; i += 1) {
    h ^= text.charCodeAt(i);
    h = Math.imul(h, 0x01000193);
  }
  return (h >>> 0).toString(16).padStart(8, "0");
}

function escapeRegex(s: string): string {
  return s.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

function collapseRelatedBlocks(markdown: string): string {
  const lines = markdown.split("\n");
  const out: string[] = [];
  const collected: string[] = [];
  const seen = new Set<string>();
  let insertAt = -1;
  let i = 0;

  while (i < lines.length) {
    if (RELATED_HEADING_RE.test(lines[i])) {
      if (insertAt < 0) insertAt = out.length;
      i += 1;
      while (i < lines.length && !/^#{1,3}\s+/.test(lines[i])) {
        const trimmed = lines[i].trim();
        if (trimmed && !seen.has(trimmed)) {
          seen.add(trimmed);
          collected.push(lines[i]);
        }
        i += 1;
      }
      continue;
    }
    out.push(lines[i]);
    i += 1;
  }

  if (insertAt < 0) return markdown;
  const block = ["### 关联页面", ...collected];
  const before = out.slice(0, insertAt);
  while (before.length > 0 && before[before.length - 1].trim() === "") before.pop();
  const after = out.slice(insertAt);
  while (after.length > 0 && after[0].trim() === "") after.shift();
  const parts = [before.join("\n"), block.join("\n")];
  if (after.length > 0) parts.push(after.join("\n"));
  return parts.join("\n\n");
}

function rewriteWikiSlugInMarkdown(markdown: string, oldSlug: string, newSlug: string): string {
  const pat = `(?:pages/)?${escapeRegex(oldSlug)}(?:\\.md)?`;
  return markdown
    .replace(
      new RegExp(`\\[\\[${pat}(\\|[^\\]]*)?\\]\\]`, "g"),
      (_m, label = "") => `[[${newSlug}${label}]]`
    )
    .replace(new RegExp(`\\[W:${pat}\\]`, "g"), `[W:${newSlug}]`)
    .replace(new RegExp(`\\bW:${pat}(?![A-Za-z0-9_/-])`, "g"), `W:${newSlug}`)
    .replace(new RegExp(`\\]\\((?:\\.\\/)?${pat}\\)`, "g"), `](${newSlug}.md)`);
}

function normalizeLinkTarget(target: string): string {
  return target.replace(/^W:/, "").replace(/^pages\//, "").replace(/\.md$/, "");
}

type HandledCommands =
  | "wikiList"
  | "wikiRead"
  | "wikiSearch"
  | "wikiGraph"
  | "wikiHistory"
  | "corpusSearch"
  | "uploadPersonalDoc"
  | "wikiScanConsolidation"
  | "wikiApplyConsolidation"
  | "piSendMessage"
  | "piAbortSession"
  | "piListSkills"
  | "piListSessions"
  | "piConfirmEvolution"
  | "piRespondApproval"
  | "studioListProjects"
  | "studioCreateDocBlueprint"
  | "studioGenerateDocDraft"
  | "studioExportDoc"
  | "studioStartPptx";

export function createKnowledgeHandlers(store: PreviewStore): Pick<TransportAdapter, HandledCommands> {
  return {
    async wikiList(req) {
      return Object.values(store.previewWikiPages)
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
      return store.previewWikiPages[pageId] ?? Object.values(store.previewWikiPages)[0];
    },

    async wikiSearch(req) {
      const q = req.query.trim().toLowerCase();
      return Object.values(store.previewWikiPages)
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
      const nodes = Object.values(store.previewWikiPages).map((p) => ({
        id: p.id,
        title: p.title,
        page_type: p.page_type,
        confidence: p.confidence,
      }));
      const edges = Object.values(store.previewWikiPages).flatMap((p) =>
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
          timestamp: `${store.today}T07:15:00Z`,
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

    async wikiScanConsolidation() {
      const page_hashes: Record<string, string> = {};
      const structural_repairs: Array<{
        repair_id: string;
        kind: "related_block";
        slug: string;
        target_slug: null;
      }> = [];
      for (const page of Object.values(store.previewWikiPages)) {
        page_hashes[page.id] = hashPageContent(`${page.path}|${page.title}|${page.markdown}`);
        const count = page.markdown
          .split("\n")
          .filter((line) => RELATED_HEADING_RE.test(line)).length;
        if (count >= 2) {
          structural_repairs.push({
            repair_id: `repair-related-${page.id}`,
            kind: "related_block",
            slug: page.id,
            target_slug: null,
          });
        }
      }
      const [canonical, dup] = DUPLICATE_PAIR;
      const merge_groups =
        store.previewWikiPages[canonical] && store.previewWikiPages[dup]
          ? [
              {
                group_id: "merge-local-first-wiki",
                reason: "semantic" as const,
                canonical_slug: canonical,
                merge_slugs: [dup],
                rationale: "两页同属 concept，主题均围绕本地优先的嵌入式 Git 知识库。",
                preview_summary: "保留主词条并合并重复概念表述，改写全库相关引用。",
              },
            ]
          : [];
      return {
        page_hashes,
        structural_repairs,
        merge_groups,
        semantic_status: "complete",
      };
    },

    async wikiApplyConsolidation(plan) {
      const touched = new Set<string>();
      for (const repair of plan.structural_repairs) {
        if (repair.kind !== "related_block") continue;
        const page = store.previewWikiPages[repair.slug];
        if (!page) continue;
        const nextMd = collapseRelatedBlocks(page.markdown);
        if (nextMd !== page.markdown) {
          page.markdown = nextMd;
          page.updated_at = new Date().toISOString();
          touched.add(page.path);
        }
      }

      for (const group of plan.merge_groups) {
        if (!store.previewWikiPages[group.canonical_slug]) continue;
        for (const oldSlug of group.merge_slugs) {
          if (oldSlug === group.canonical_slug) continue;
          const removed = store.previewWikiPages[oldSlug];
          if (!removed) continue;
          delete store.previewWikiPages[oldSlug];
          touched.add(removed.path);
          touched.add(store.previewWikiPages[group.canonical_slug].path);

          for (const page of Object.values(store.previewWikiPages)) {
            const nextMd = rewriteWikiSlugInMarkdown(page.markdown, oldSlug, group.canonical_slug);
            let linksChanged = false;
            const seenLinks = new Set<string>();
            const nextLinks = [];
            for (const link of page.links) {
              const target =
                normalizeLinkTarget(link.target) === oldSlug
                  ? group.canonical_slug
                  : link.target;
              if (target !== link.target) linksChanged = true;
              if (target === page.id) continue;
              const key = `${target}|${link.relation}`;
              if (seenLinks.has(key)) continue;
              seenLinks.add(key);
              nextLinks.push({ ...link, target });
            }
            if (nextMd !== page.markdown || linksChanged) {
              page.markdown = nextMd;
              page.links = nextLinks;
              page.updated_at = new Date().toISOString();
              touched.add(page.path);
            }
          }
        }
      }

      if (touched.size > 0) {
        store.emitLocalEvent("wiki_evolved", {
          commit_oid: `cons${Date.now().toString(16)}`.slice(0, 12),
          touched_pages: [...touched],
          summary: `consolidate ${plan.structural_repairs.length} repairs, ${plan.merge_groups.length} merges`,
          trigger_kind: "consolidate",
        });
      }
      return null;
    },

    async piSendMessage(req) {
      const sessionId = req.session_id || `sess-${Date.now()}`;
      const turnId = `turn-${Date.now()}`;
      const feedRef = req.references?.find((r) => r.kind === "feed");
      const existing = store.previewSessions.find((s) => s.session_id === sessionId);
      if (!existing) {
        const title = feedRef
          ? `追问：${feedRef.title}`.slice(0, 36)
          : req.message.slice(0, 26);
        store.previewSessions.unshift({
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
        store.emitLocalEvent("pi_chat_event", {
          session_id: sessionId,
          turn_id: turnId,
          kind: "delta",
          text: feedRef
            ? `已结合文章《${feedRef.title}》与你的知识库 [W:claims/epistemic-separation]，围绕「${req.message}」的拆解已就绪。`
            : `结合你的知识库 [W:claims/epistemic-separation]，关于「${req.message}」的推演已就绪。`,
        });
        store.emitLocalEvent("pi_chat_event", { session_id: sessionId, turn_id: turnId, kind: "done" });
      }, 150);
      return { session_id: sessionId, turn_id: turnId };
    },

    async piAbortSession() {
      return null;
    },

    async piListSkills() {
      return store.previewSkills;
    },

    async piListSessions(_previewOnly, sessionId) {
      return store.previewSessions.filter((s) => !sessionId || s.session_id === sessionId);
    },

    async piConfirmEvolution() {
      return {
        commit_oid: "e8c92f1",
        touched_pages: ["claims/epistemic-separation.md"],
        skipped: false,
      };
    },

    async piRespondApproval() {
      return null;
    },

    async studioListProjects(detailIds) {
      const ids = detailIds ?? [];
      return store.previewProjects.map((p, i) =>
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
      store.previewProjects.unshift(project);
      return project;
    },

    async studioGenerateDocDraft(req) {
      const proj = store.previewProjects.find((p) => p.id === req.project_id);
      const full = `# ${proj?.topic ?? "未命名文稿"}\n\n> 核心论点：${req.blueprint.thesis}\n`;
      if (proj) {
        proj.blueprint = req.blueprint;
        proj.draft_md = full;
        proj.updated_at = new Date().toISOString();
      }
      setTimeout(() => {
        store.emitLocalEvent("studio_event", { project_id: req.project_id, kind: "doc_delta", text: full });
        store.emitLocalEvent("studio_event", { project_id: req.project_id, kind: "doc_done" });
      }, 150);
      return null;
    },

    async studioExportDoc(req) {
      const out = req.output_path || `<data_dir>/exports/${req.project_id}.${req.format}`;
      const proj = store.previewProjects.find((p) => p.id === req.project_id);
      if (proj) proj.last_export_path = out;
      return { project_id: req.project_id, format: req.format, output_path: out };
    },

    async studioStartPptx(req) {
      const projectId = req.project_id || `proj-ppt-${Date.now()}`;
      const sessionId = `sess-ppt-${Date.now()}`;
      return { project_id: projectId, session_id: sessionId, phase: req.phase };
    },

  };
}
