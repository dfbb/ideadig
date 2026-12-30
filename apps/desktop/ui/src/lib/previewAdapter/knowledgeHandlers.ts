import type { StudioProject_Serialize } from "../bindings";
import type { PreviewStore, TransportAdapter } from "./store";

type HandledCommands =
  | "wikiList"
  | "wikiRead"
  | "wikiSearch"
  | "wikiGraph"
  | "wikiHistory"
  | "corpusSearch"
  | "uploadPersonalDoc"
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
