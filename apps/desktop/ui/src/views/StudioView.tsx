import { useCallback, useDeferredValue, useEffect, useMemo, useRef, useState } from "react";
import {
  Download,
  ExternalLink,
  FileText,
  FolderOpen,
  Play,
  Plus,
  Presentation,
  RefreshCw,
  Trash2,
} from "lucide-react";
import {
  onStudioEvent,
  openExternalPath,
  studioCreateDocBlueprint,
  studioExportDoc,
  studioGenerateDocDraft,
  studioListProjects,
  studioStartPptx,
} from "../lib/ipc";
import type {
  DocumentBlueprint,
  SlideOutlineItem,
  StudioEvent,
  StudioProject,
} from "../lib/types";
import { Modal } from "../components/Modal";
import { MarkdownView } from "../components/MarkdownView";

interface StudioViewProps {
  onDirtyChange: (dirty: boolean) => void;
  seedTopic?: string | null;
  seedWikiIds?: string[];
  onConsumeSeed: () => void;
  onNotify: (msg: string) => void;
}

type StudioMode = "doc" | "ppt";

const draftStorageKey = (projectId: string) => `ideadig-studio-draft:${projectId}`;

function readSavedDraft(projectId: string): string | null {
  try {
    return localStorage.getItem(draftStorageKey(projectId));
  } catch {
    return null;
  }
}

function writeSavedDraft(projectId: string, content: string): boolean {
  try {
    localStorage.setItem(draftStorageKey(projectId), content);
    return true;
  } catch {
    return false;
  }
}

function clearSavedDraft(projectId: string): void {
  try {
    localStorage.removeItem(draftStorageKey(projectId));
  } catch {
    // ignore storage errors
  }
}

export function StudioView({
  onDirtyChange,
  seedTopic,
  seedWikiIds,
  onConsumeSeed,
  onNotify,
}: StudioViewProps) {
  const [projects, setProjects] = useState<StudioProject[]>([]);
  const [loadingProjects, setLoadingProjects] = useState(true);
  const [mode, setMode] = useState<StudioMode>("doc");
  const [docProjectId, setDocProjectId] = useState<string | null>(null);
  const [pptProjectId, setPptProjectId] = useState<string | null>(null);
  const activeProjectId = mode === "doc" ? docProjectId : pptProjectId;
  const [pendingAction, setPendingAction] = useState<{ message: string; run: () => void } | null>(null);

  // Document mode state
  const [docTopic, setDocTopic] = useState("");
  const [docKind, setDocKind] = useState<"article" | "report" | "speech">("article");
  const [docSourceIds, setDocSourceIds] = useState<string[]>([]);
  const [blueprint, setBlueprint] = useState<DocumentBlueprint | null>(null);
  const [draftMd, setDraftMd] = useState("");
  const draftPreview = useDeferredValue(draftMd);
  const [draftSaved, setDraftSaved] = useState<boolean | null>(null);
  const [creatingBlueprint, setCreatingBlueprint] = useState(false);
  const [exporting, setExporting] = useState(false);
  const [restoredDraft, setRestoredDraft] = useState(false);
  const [docStreaming, setDocStreaming] = useState(false);
  const [exportPath, setExportPath] = useState<string | null>(null);

  // PPT mode state
  const [pptTopic, setPptTopic] = useState("");
  const [pptAudience, setPptAudience] = useState("管理与技术决策者");
  const [pptSlidesCount, setPptSlidesCount] = useState(8);
  const [pptOutline, setPptOutline] = useState<SlideOutlineItem[]>([]);
  const [pptLogs, setPptLogs] = useState<string[]>([]);
  const [pptPath, setPptPath] = useState<string | null>(null);
  const [pptSummaries, setPptSummaries] = useState<string[]>([]);
  const [pptRevision, setPptRevision] = useState("");
  const [pptBusy, setPptBusy] = useState(false);

  const isBusy = creatingBlueprint || docStreaming || pptBusy || exporting;
  const docProject = projects.find((p) => p.id === docProjectId);
  const pptProject = projects.find((p) => p.id === pptProjectId);
  const blueprintChanged = useMemo(() =>
    JSON.stringify(blueprint) !== JSON.stringify(docProject?.blueprint ?? null), [blueprint, docProject]);
  const outlineChanged = useMemo(() =>
    JSON.stringify(pptOutline) !== JSON.stringify(pptProject?.pptx_outline ?? []), [pptOutline, pptProject]);
  const docDirty = draftSaved === false || blueprintChanged || docTopic !== (docProject?.topic ?? "") ||
    docKind !== (docProject?.output_kind ?? "article");
  const pptDirty = !!pptRevision || outlineChanged || pptTopic !== (pptProject?.topic ?? "") ||
    (!pptProject && (pptAudience !== "管理与技术决策者" || pptSlidesCount !== 8));
  const dirty = isBusy || docDirty || pptDirty;
  const hasDraft = !!draftMd || restoredDraft || draftSaved !== null;
  useEffect(() => { onDirtyChange(dirty); }, [dirty, onDirtyChange]);
  const isBusyRef = useRef(isBusy);
  isBusyRef.current = isBusy;
  const initializedRef = useRef(false);
  const seedTopicRef = useRef(seedTopic);
  seedTopicRef.current = seedTopic;
  const activeProjectIdRef = useRef<string | null>(activeProjectId);
  activeProjectIdRef.current = activeProjectId;
  const streamingProjectIdRef = useRef<string | null>(null);
  const previousDraftRef = useRef<{ projectId: string; draft: string; restored: boolean } | null>(
    null,
  );
  const draftStartedRef = useRef(false);
  const activeIds = useRef<string[]>([]);
  activeIds.current = [docProjectId, pptProjectId].filter((id): id is string => !!id);
  const requestId = useRef(0);
  const refreshProjects = useCallback(async (extraId: string) => {
    const request = ++requestId.current;
    const list = await studioListProjects([...activeIds.current, extraId]);
    if (request !== requestId.current) return;
    setProjects(list);
    return list.find((p) => p.id === extraId);
  }, []);

  const selectProject = useCallback((p: StudioProject) => {
    if (isBusyRef.current) return;
    activeProjectIdRef.current = p.id;
    if (p.output_kind === "ppt") {
      setPptProjectId(p.id);
      setPptLogs([]);
      setPptRevision("");
      setPptAudience("管理与技术决策者");
      setPptSlidesCount(p.pptx_outline.length || 8);
      setMode("ppt");
      setPptTopic(p.topic);
      setPptOutline(p.pptx_outline);
      setPptPath(p.pptx_path);
      setPptSummaries(p.pptx_slide_summaries);
    } else {
      setDocProjectId(p.id);
      setDocSourceIds([]);
      setDraftSaved(null);
      setMode("doc");
      setDocTopic(p.topic);
      setDocKind(p.output_kind);
      setBlueprint(p.blueprint);
      const saved = readSavedDraft(p.id);
      if (saved !== null && saved !== p.draft_md) {
        setDraftMd(saved);
        setRestoredDraft(true);
      } else {
        setDraftMd(p.draft_md);
        setRestoredDraft(false);
      }
      setExportPath(p.last_export_path);
    }
  }, []);

  useEffect(() => {
    let cancelled = false;
    setLoadingProjects(true);
    studioListProjects()
      .then((list) => {
        if (cancelled) return;
        setProjects(list);
        if (!initializedRef.current) {
          initializedRef.current = true;
          if (list[0] && !seedTopicRef.current && !activeProjectIdRef.current) {
            selectProject(list[0]);
          }
        }
      })
      .catch((err) => {
        if (!cancelled) onNotify(`加载创作项目失败：${String(err)}`);
      })
      .finally(() => {
        if (!cancelled) setLoadingProjects(false);
      });
    return () => {
      cancelled = true;
    };
  }, [onNotify, selectProject]);

  useEffect(() => {
    if (!seedTopic) return;
    initializedRef.current = true;
    setMode("doc");
    setDocProjectId(null);
    setDraftSaved(null);
    activeProjectIdRef.current = null;
    setDocTopic(seedTopic);
    setDocSourceIds(seedWikiIds ?? []);
    setBlueprint(null);
    setDraftMd("");
    setRestoredDraft(false);
    setExportPath(null);
    onConsumeSeed();
  }, [seedTopic, seedWikiIds, onConsumeSeed]);

  useEffect(() => {
    const subscription = onStudioEvent((ev: StudioEvent) => {
      const targetId = streamingProjectIdRef.current ?? activeProjectIdRef.current;
      if (targetId === null || ev.project_id !== targetId) {
        return;
      }

      if (ev.kind === "doc_delta" && ev.text) {
        if (!draftStartedRef.current) {
          draftStartedRef.current = true;
          setDraftMd(ev.text);
        } else {
          setDraftMd((prev) => prev + ev.text);
        }
      } else if (ev.kind === "doc_done") {
        clearSavedDraft(ev.project_id);
        setDraftSaved(null);
        setRestoredDraft(false);
        previousDraftRef.current = null;
        draftStartedRef.current = false;
        streamingProjectIdRef.current = null;
        setDocStreaming(false);
        void refreshProjects(ev.project_id).catch(() => onNotify("刷新项目列表失败"));
        onNotify("文稿已流式生成完成");
      } else if (ev.kind === "pptx_log" && ev.text) {
        setPptLogs((prev) => [...prev, ev.text!]);
      } else if (ev.kind === "pptx_outline" && ev.outline) {
        streamingProjectIdRef.current = null;
        setPptOutline(ev.outline);
        setPptBusy(false);
        void refreshProjects(ev.project_id).catch(() => onNotify("刷新项目列表失败"));
        onNotify(`已生成 ${ev.outline.length} 页演示大纲，请核对后触发沙盒构建`);
      } else if (ev.kind === "pptx_done") {
        streamingProjectIdRef.current = null;
        setPptPath(ev.pptx_path ?? null);
        setPptSummaries(ev.slide_summaries ?? []);
        setPptBusy(false);
        void refreshProjects(ev.project_id).catch(() => onNotify("刷新项目列表失败"));
        onNotify("PPTX 已在隔离沙盒中生成完成");
      } else if (ev.kind === "error") {
        const prior = previousDraftRef.current;
        const hadStarted = draftStartedRef.current;
        previousDraftRef.current = null;
        draftStartedRef.current = false;
        if (prior && prior.projectId === ev.project_id) {
          if (prior.draft || !hadStarted) {
            setDraftMd(prior.draft);
            setRestoredDraft(prior.restored);
          } else {
            setDraftSaved(false);
          }
        }
        streamingProjectIdRef.current = null;
        setDocStreaming(false);
        setPptBusy(false);
        onNotify(`创作台错误：${ev.error ?? "未知错误"}`);
      }
    });
    return () => {
      void subscription.then((stop) => stop());
    };
  }, [onNotify, refreshProjects]);

  const handleSwitchMode = (nextMode: StudioMode) => {
    if (nextMode === mode) return;
    if (isBusy) {
      onNotify("当前正在生成内容，请等待完成后再切换模式");
      return;
    }
    setMode(nextMode);
  };

  const changeProject = (target: StudioMode, project?: StudioProject) => {
    if (isBusy) return;
    if (project && project.id === (target === "doc" ? docProjectId : pptProjectId)) {
      setMode(target);
      return;
    }
    const run = () => {
      if (project) {
        setLoadingProjects(true);
        void refreshProjects(project.id)
          .then((updated) => {
            if (updated) selectProject(updated);
            else onNotify("项目已移除，请选择其他项目");
          })
          .catch((err) => onNotify(`读取项目失败：${String(err)}`))
          .finally(() => setLoadingProjects(false));
        return;
      }
      if (target === "doc") {
        setDocProjectId(null);
        setDocTopic("");
        setDocKind("article");
        setDocSourceIds([]);
        setBlueprint(null);
        setDraftMd("");
        setRestoredDraft(false);
        setDraftSaved(null);
        setExportPath(null);
      } else {
        setPptProjectId(null);
        setPptTopic("");
        setPptAudience("管理与技术决策者");
        setPptSlidesCount(8);
        setPptOutline([]);
        setPptPath(null);
        setPptSummaries([]);
        setPptLogs([]);
        setPptRevision("");
      }
    };
    if (target === "doc" ? docDirty : pptDirty) {
      setPendingAction({ message: `切换项目会放弃当前${target === "doc" ? "文档" : "演示"}未保存的更改。`, run });
    } else run();
  };

  // Document workflow handlers
  const handleCreateBlueprint = async () => {
    if (!docTopic.trim() || isBusy) return;
    setCreatingBlueprint(true);
    try {
      const proj = await studioCreateDocBlueprint({
        topic: docTopic.trim(),
        output_kind: docKind,
        source_wiki_ids: docSourceIds,
      });
      setProjects((prev) => [proj, ...prev.filter((p) => p.id !== proj.id)]);
      setDocProjectId(proj.id);
      setDocTopic(proj.topic);
      setDraftSaved(null);
      activeProjectIdRef.current = proj.id;
      setBlueprint(proj.blueprint);
      setDraftMd("");
      setRestoredDraft(false);
      setExportPath(null);
      onNotify("已生成可编辑蓝图与证据汇编");
    } catch (err) {
      onNotify(`生成蓝图失败：${String(err)}`);
    } finally {
      setCreatingBlueprint(false);
    }
  };

  const handleGenerateDraft = async () => {
    if (!activeProjectId || !blueprint || isBusy) return;
    previousDraftRef.current = {
      projectId: activeProjectId,
      draft: draftMd,
      restored: restoredDraft,
    };
    draftStartedRef.current = false;
    streamingProjectIdRef.current = activeProjectId;
    setDocStreaming(true);
    try {
      const clean = {
        ...blueprint,
        sections: blueprint.sections.map((section) => ({
          ...section, key_points: section.key_points.map((p) => p.trim()).filter(Boolean),
        })),
      };
      await studioGenerateDocDraft({ project_id: activeProjectId, blueprint: clean });
      setBlueprint(clean);
    } catch (err) {
      const prior = previousDraftRef.current;
      const hadStarted = draftStartedRef.current;
      previousDraftRef.current = null;
      draftStartedRef.current = false;
      if (prior && !hadStarted) {
        setDraftMd(prior.draft);
        setRestoredDraft(prior.restored);
      }
      streamingProjectIdRef.current = null;
      setDocStreaming(false);
      onNotify(`生成文稿失败：${String(err)}`);
    }
  };

  const handleExportDoc = async (format: "md" | "docx") => {
    if (!activeProjectId || !draftMd.trim() || isBusy) return;
    setExporting(true);
    try {
      const res = await studioExportDoc({
        project_id: activeProjectId,
        format,
        draft_md: draftMd,
      });
      clearSavedDraft(activeProjectId);
      setDraftSaved(null);
      setRestoredDraft(false);
      setExportPath(res.output_path);
      void refreshProjects(activeProjectId).catch(() => onNotify("刷新项目列表失败"));
      onNotify(`已导出 ${format.toUpperCase()} 至 ${res.output_path}`);
    } catch (err) {
      onNotify(`导出失败：${String(err)}`);
    } finally {
      setExporting(false);
    }
  };

  // PPTX workflow handlers (Step 1 Outline -> Step 2 Build -> Step 3 Revise)
  const handlePptOutline = async () => {
    if (!pptTopic.trim() || isBusy) return;
    const targetProjectId =
      pptProjectId ??
      `ppt_${
        typeof crypto !== "undefined" && typeof crypto.randomUUID === "function"
          ? crypto.randomUUID().replace(/-/g, "")
          : `${Date.now().toString(36)}${Math.random().toString(36).slice(2, 10)}`
      }`;
    streamingProjectIdRef.current = targetProjectId;
    setPptBusy(true);
    setPptLogs(["启动 StudioPptx（Outline 只读阶段），加载 /skill:pptx 与个人 PPT 规范…"]);
    try {
      const res = await studioStartPptx({
        project_id: targetProjectId,
        topic: pptTopic.trim(),
        audience: pptAudience.trim(),
        target_slides: pptSlidesCount,
        phase: "outline",
        skill_name: "pptx",
      });
      streamingProjectIdRef.current = res.project_id;
      setPptProjectId(res.project_id);
      activeProjectIdRef.current = res.project_id;
      await refreshProjects(res.project_id);
    } catch (err) {
      streamingProjectIdRef.current = null;
      setPptBusy(false);
      onNotify(`启动 PPT 大纲失败：${String(err)}`);
    }
  };

  const handlePptBuild = async () => {
    if (!activeProjectId || pptOutline.length === 0 || isBusy) return;
    streamingProjectIdRef.current = activeProjectId;
    setPptBusy(true);
    setPptLogs((prev) => [...prev, "用户已确认大纲，进入 Build 隔离沙盒阶段…"]);
    try {
      await studioStartPptx({
        project_id: activeProjectId,
        topic: pptTopic.trim(),
        audience: pptAudience.trim(),
        target_slides: pptOutline.length,
        phase: "build",
        outline: pptOutline,
        skill_name: "pptx",
      });
    } catch (err) {
      streamingProjectIdRef.current = null;
      setPptBusy(false);
      onNotify(`构建 PPTX 失败：${String(err)}`);
    }
  };

  const handlePptRevise = async () => {
    if (!activeProjectId || !pptRevision.trim() || isBusy) return;
    streamingProjectIdRef.current = activeProjectId;
    setPptBusy(true);
    setPptLogs((prev) => [...prev, `执行局部修改指令：${pptRevision.trim()}`]);
    try {
      await studioStartPptx({
        project_id: activeProjectId,
        topic: pptTopic.trim(),
        audience: pptAudience.trim(),
        target_slides: pptOutline.length,
        phase: "revise",
        outline: pptOutline,
        revision_prompt: pptRevision.trim(),
        skill_name: "pptx",
      });
      setPptRevision("");
    } catch (err) {
      streamingProjectIdRef.current = null;
      setPptBusy(false);
      onNotify(`局部微调失败：${String(err)}`);
    }
  };

  return (
    <div className="flex h-full min-h-0 overflow-hidden">
      {/* Left project history */}
      <div
        className="flex w-[clamp(184px,16vw,220px)] shrink-0 flex-col border-r"
        style={{
          borderColor: "var(--border)",
          backgroundColor: "var(--bg-canvas)",
        }}
      >
        <div className="border-b p-2.5" style={{ borderColor: "var(--border)" }}>
          <button
            type="button"
            disabled={isBusy || loadingProjects}
            onClick={() => changeProject(mode)}
            className="btn-base btn-secondary w-full justify-start"
          >
            <Plus size={13} />
            <span>新建创作选题</span>
          </button>
        </div>

        <div className="scroll-region flex-1 space-y-0.5 p-2">
          {loadingProjects && projects.length === 0 ? (
            <div className="px-2 py-3 text-[12px]" style={{ color: "var(--ink-muted)" }}>
              正在加载创作项目…
            </div>
          ) : (
            projects.length === 0 ? (
              <p className="px-2 py-3 text-[12px] leading-relaxed text-[var(--ink-muted)]">
                生成蓝图或演示大纲后，项目会保存在这里。
              </p>
            ) : projects.map((p) => (
              <button
                key={p.id}
                type="button"
                disabled={isBusy || loadingProjects}
                aria-selected={p.id === activeProjectId}
                onClick={() => changeProject(p.output_kind === "ppt" ? "ppt" : "doc", p)}
                className="list-row flex w-full flex-col rounded-[5px] px-2.5 py-2 text-left"
              >
                <span className="truncate text-[12.5px] font-medium" style={{ color: "var(--ink)" }}>
                  {p.topic}
                </span>
                <span className="mt-0.5 flex items-center justify-between text-[11px]" style={{ color: "var(--ink-muted)" }}>
                  <span className="uppercase">{p.output_kind}</span>
                  <span className="tabular-nums">{p.updated_at.slice(5, 10)}</span>
                </span>
              </button>
            ))
          )}
        </div>
      </div>

      {/* Main workspace */}
      <div
        className="flex min-w-0 flex-1 flex-col overflow-hidden"
        inert={loadingProjects}
        aria-busy={loadingProjects}
        style={{ backgroundColor: "var(--bg-surface)" }}
      >
        {/* Top segmented mode switcher */}
        <div
          className="chrome flex shrink-0 items-center justify-between border-b px-5 py-2"
          style={{ borderColor: "var(--border)" }}
        >
          <div className="segmented" role="tablist" aria-label="创作模式">
            <button
              type="button"
              role="tab"
              aria-selected={mode === "doc"}
              onClick={() => handleSwitchMode("doc")}
              className="segmented-item"
            >
              <FileText size={12} />
              <span>文档模式</span>{docDirty && <span aria-label="有未保存的文档" className="size-1.5 rounded-full bg-[var(--accent)]" />}
            </button>
            <button
              type="button"
              role="tab"
              aria-selected={mode === "ppt"}
              onClick={() => handleSwitchMode("ppt")}
              className="segmented-item"
            >
              <Presentation size={12} />
              <span>PPT 模式</span>{pptDirty && <span aria-label="有未保存的演示" className="size-1.5 rounded-full bg-[var(--accent)]" />}
            </button>
          </div>

          {mode === "doc" && draftMd && (
            <div className="flex items-center gap-1.5">
              <button
                type="button"
                disabled={isBusy || !draftMd.trim()}
                onClick={() => void handleExportDoc("md")}
                className="btn-base btn-secondary btn-sm"
              >
                <Download size={12} />
                <span>导出 .md</span>
              </button>
              <button
                type="button"
                disabled={isBusy || !draftMd.trim()}
                onClick={() => void handleExportDoc("docx")}
                className="btn-base btn-primary btn-sm"
              >
                <Download size={12} />
                <span>导出 .docx</span>
              </button>
            </div>
          )}
        </div>

        {/* Mode 1: Document Mode */}
        {mode === "doc" && (
          <div className="scroll-region flex-1 px-6 py-5">
            <div className="mx-auto max-w-[880px] space-y-5">
              {!blueprint && !hasDraft && (
                <div className="pt-[12vh] text-center">
                  <FileText size={26} className="mx-auto mb-4 text-[var(--accent)]" />
                  <h2 className="mb-2 text-[19px] font-semibold">从一个选题开始写作</h2>
                  <p className="text-[13px] text-[var(--ink-secondary)]">
                    先整理观点和证据，确认蓝图后生成文稿。支持导出 Markdown 和 Word。
                  </p>
                </div>
              )}
              <div className="flex flex-wrap items-center gap-2">
                <input
                  type="text"
                  aria-label="写作选题"
                  disabled={isBusy || loadingProjects}
                  value={docTopic}
                  onChange={(e) => setDocTopic(e.target.value)}
                  placeholder="输入文章、分析报告或演讲稿选题…"
                  className="input-desktop min-w-[260px] flex-1"
                />
                <select
                  disabled={isBusy || loadingProjects}
                  value={docKind}
                  onChange={(e) => setDocKind(e.target.value as "article" | "report" | "speech")}
                  className="input-desktop"
                  aria-label="文档类型"
                >
                  <option value="article">深度文章</option>
                  <option value="report">分析报告</option>
                  <option value="speech">演讲稿</option>
                </select>
                <button
                  type="button"
                  disabled={loadingProjects || isBusy || !docTopic.trim()}
                  onClick={() => {
                    if (blueprintChanged || draftSaved === false) {
                      setPendingAction({ message: "生成新蓝图会替换当前未保存的内容。", run: handleCreateBlueprint });
                    } else void handleCreateBlueprint();
                  }}
                  className="btn-base btn-primary"
                >
                  {creatingBlueprint ? "正在生成蓝图…" : "生成蓝图与证据"}
                </button>
              </div>

              {blueprint && (
                <section
                  className="rounded-[6px] border p-4"
                  style={{
                    borderColor: "var(--border)",
                    backgroundColor: "var(--bg-canvas)",
                  }}
                >
                  <div className="mb-3 flex items-center justify-between">
                    <h3 className="text-[13px] font-semibold">写作蓝图</h3>
                    <button
                      type="button"
                      disabled={isBusy}
                      onClick={() => {
                        if (hasDraft) setPendingAction({ message: "重新生成会替换当前文稿，包括本地编辑。", run: handleGenerateDraft });
                        else void handleGenerateDraft();
                      }}
                      className="btn-base btn-primary btn-sm"
                    >
                      <Play size={12} />
                      <span>{docStreaming ? "正在生成文稿…" : "确认蓝图并生成文稿"}</span>
                    </button>
                  </div>

                  <label className="mb-2 block text-[12px]" style={{ color: "var(--ink-secondary)" }}>
                    核心论点
                    <input
                      type="text"
                      readOnly={isBusy}
                      value={blueprint.thesis}
                      onChange={(e) => setBlueprint({ ...blueprint, thesis: e.target.value })}
                      className="input-desktop mt-1 w-full"
                    />
                  </label>

                  <div inert={isBusy} className="mt-3 space-y-2.5">
                    {blueprint.sections.map((sec, idx) => (
                      <div
                        key={sec.id}
                        className="rounded-[5px] border p-2.5"
                        style={{
                          borderColor: "var(--border)",
                          backgroundColor: "var(--bg-surface)",
                        }}
                      >
                        <div className="mb-1.5 flex items-center gap-2">
                          <input
                            type="text"
                            aria-label={`第 ${idx + 1} 节标题`}
                            value={sec.heading}
                            onChange={(e) => {
                              const next = [...blueprint.sections];
                              next[idx] = { ...sec, heading: e.target.value };
                              setBlueprint({ ...blueprint, sections: next });
                            }}
                            className="input-desktop flex-1 font-medium"
                          />
                          <button
                            type="button"
                            onClick={() =>
                              setBlueprint({
                                ...blueprint,
                                sections: blueprint.sections.filter((_, i) => i !== idx),
                              })
                            }
                            className="btn-base btn-ghost btn-sm px-1.5"
                            aria-label="删除小节"
                          >
                            <Trash2 size={12} />
                          </button>
                        </div>
                        <input
                          type="text"
                          aria-label={`第 ${idx + 1} 节要点`}
                          value={sec.key_points.join("；")}
                          onChange={(e) => {
                            const next = [...blueprint.sections];
                            next[idx] = {
                              ...sec,
                              key_points: e.target.value.split("；"),
                            };
                            setBlueprint({ ...blueprint, sections: next });
                          }}
                          className="input-desktop w-full text-[12px]"
                          placeholder="分节要点（以中文分号分隔）"
                        />
                      </div>
                    ))}
                  </div>
                </section>
              )}

              {hasDraft && (
                <section className="space-y-2">
                  <div className="flex items-center justify-between">
                    <div className="flex items-center gap-2">
                      <h3 className="text-[13px] font-semibold">成稿编辑与实时预览</h3>
                      {draftSaved === false && <span role="alert" className="text-[var(--danger)]">草稿尚未保存，请及时导出</span>}
                      {draftSaved && <span className="text-[11px] text-[var(--ink-muted)]">草稿已保存到本机</span>}
                      {restoredDraft && (
                        <span className="text-[11px]" style={{ color: "var(--accent)" }}>
                          已从本地草稿恢复
                        </span>
                      )}
                    </div>
                    {exportPath && (
                      <button
                        type="button"
                        onClick={() => void openExternalPath({ target: exportPath, reveal_in_folder: true })}
                        className="btn-base btn-ghost btn-sm font-mono text-[11.5px]"
                      >
                        <FolderOpen size={12} />
                        <span>{exportPath}</span>
                      </button>
                    )}
                  </div>
                  <div className="grid grid-cols-1 gap-4 lg:grid-cols-2">
                    <textarea
                      aria-label="文稿 Markdown 编辑区"
                      readOnly={isBusy}
                      value={draftMd}
                      onChange={(e) => {
                        const val = e.target.value;
                        setDraftMd(val);
                        setRestoredDraft(false);
                        if (activeProjectId) {
                          setDraftSaved(writeSavedDraft(activeProjectId, val));
                        }
                      }}
                      rows={18}
                      className="textarea-desktop font-mono text-[12px]"
                    />
                    <div
                      className="scroll-region max-h-[460px] rounded-[6px] border p-4"
                      style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
                    >
                      <MarkdownView markdown={draftPreview} />
                    </div>
                  </div>
                </section>
              )}
            </div>
          </div>
        )}

        {/* Mode 2: PPTX Mode (Pi Agent StudioPptx + /skill:pptx) */}
        {mode === "ppt" && (
          <div className="scroll-region flex-1 px-6 py-5">
            <div className="mx-auto max-w-[880px] space-y-5">
              {!pptOutline.length && !pptLogs.length && !pptPath && (
                <div className="pt-[12vh] text-center">
                  <Presentation size={26} className="mx-auto mb-4 text-[var(--accent)]" />
                  <h2 className="mb-2 text-[19px] font-semibold">准备一场演示</h2>
                  <p className="text-[13px] text-[var(--ink-secondary)]">
                    确定主题、听众和页数。先审阅逐页大纲，再生成可编辑的 PowerPoint 文件。
                  </p>
                </div>
              )}
              <div
                className="rounded-[6px] border p-4"
                style={{
                  borderColor: "var(--border)",
                  backgroundColor: "var(--bg-canvas)",
                }}
              >
                <div className="mb-3 flex items-center justify-between">
                  <h3 className="text-[13px] font-semibold">
                    演示主题、听众与页数
                  </h3>
                </div>
                <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-4">
                  <input
                    type="text"
                    aria-label="演示主题"
                    disabled={isBusy || loadingProjects}
                    value={pptTopic}
                    onChange={(e) => setPptTopic(e.target.value)}
                    placeholder="演示主题…"
                    className="input-desktop sm:col-span-2"
                  />
                  <input
                    type="text"
                    aria-label="目标听众"
                    disabled={isBusy || loadingProjects}
                    value={pptAudience}
                    onChange={(e) => setPptAudience(e.target.value)}
                    placeholder="目标受众"
                    className="input-desktop"
                  />
                  <div className="flex items-center gap-2">
                    <input
                      type="number"
                      min={3}
                      max={30}
                      disabled={isBusy || loadingProjects}
                      value={pptSlidesCount}
                      onChange={(e) => setPptSlidesCount(Number(e.target.value) || 8)}
                      className="input-desktop w-[70px] tabular-nums"
                      aria-label="页数"
                    />
                    <button
                      type="button"
                      disabled={loadingProjects || isBusy || !pptTopic.trim() || !Number.isInteger(pptSlidesCount) || pptSlidesCount < 3 || pptSlidesCount > 30}
                      onClick={() => {
                        if (outlineChanged) setPendingAction({ message: "重新生成大纲会替换已编辑的页面。", run: handlePptOutline });
                        else void handlePptOutline();
                      }}
                      className="btn-base btn-primary flex-1"
                    >
                      生成大纲
                    </button>
                  </div>
                </div>
              </div>

              {/* Editable Slide Outline */}
              {pptOutline.length > 0 && (
                <section className="space-y-2.5">
                  <div className="flex items-center justify-between">
                    <h3 className="text-[13px] font-semibold">
                      逐页大纲（{pptOutline.length} 页 · 可直接修改主张与图表建议）
                    </h3>
                    <div className="flex items-center gap-2">
                      <button
                        type="button"
                        onClick={() =>
                          setPptOutline((prev) => [
                            ...prev,
                            {
                              index: prev.length + 1,
                              title: "新增页面标题",
                              core_claim: "",
                              visual_suggestion: "",
                              citations: [],
                              speaker_notes: "",
                            },
                          ])
                        }
                        className="btn-base btn-secondary btn-sm"
                      >
                        <Plus size={12} />
                        <span>加一页</span>
                      </button>
                      <button
                        type="button"
                        disabled={pptBusy}
                        onClick={() => void handlePptBuild()}
                        className="btn-base btn-primary btn-sm"
                      >
                        <Play size={12} />
                        <span>{pptBusy ? "沙盒构建中…" : "确认大纲并生成 .pptx"}</span>
                      </button>
                    </div>
                  </div>

                  <div inert={pptBusy} className="space-y-2">
                    {pptOutline.map((slide, idx) => (
                      <div
                        key={idx}
                        className="rounded-[5px] border p-3"
                        style={{
                          borderColor: "var(--border)",
                          backgroundColor: "var(--bg-canvas)",
                        }}
                      >
                        <div className="mb-2 flex items-center gap-2">
                          <span className="font-mono text-[12px] font-semibold tabular-nums" style={{ color: "var(--accent)" }}>
                            P{slide.index}
                          </span>
                          <input
                            type="text"
                            aria-label={`第 ${slide.index} 页标题`}
                            value={slide.title}
                            onChange={(e) => {
                              const next = [...pptOutline];
                              next[idx] = { ...slide, title: e.target.value };
                              setPptOutline(next);
                            }}
                            className="input-desktop flex-1 font-medium"
                          />
                          <button
                            type="button"
                            onClick={() =>
                              setPptOutline(
                                pptOutline
                                  .filter((_, i) => i !== idx)
                                  .map((s, i) => ({ ...s, index: i + 1 }))
                              )
                            }
                            className="btn-base btn-ghost btn-sm px-1.5"
                            aria-label="删除本页"
                          >
                            <Trash2 size={12} />
                          </button>
                        </div>
                        <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
                          <input
                            type="text"
                            value={slide.core_claim}
                            onChange={(e) => {
                              const next = [...pptOutline];
                              next[idx] = { ...slide, core_claim: e.target.value };
                              setPptOutline(next);
                            }}
                            placeholder="本页核心论点"
                            className="input-desktop text-[12px]"
                          />
                          <input
                            type="text"
                            value={slide.visual_suggestion}
                            onChange={(e) => {
                              const next = [...pptOutline];
                              next[idx] = { ...slide, visual_suggestion: e.target.value };
                              setPptOutline(next);
                            }}
                            placeholder="图表 / 版式建议"
                            className="input-desktop text-[12px]"
                          />
                        </div>
                      </div>
                    ))}
                  </div>
                </section>
              )}

              {/* Live sandbox build log */}
              {pptLogs.length > 0 && (
                <section>
                  <h4 className="mb-1.5 text-[12px] font-semibold" style={{ color: "var(--ink-secondary)" }}>
                    Pi Agent & 沙盒执行日志
                  </h4>
                  <pre
                    className="selectable max-h-[150px] overflow-auto rounded-[5px] border p-2.5 text-[11.5px]"
                    style={{
                      borderColor: "var(--border)",
                      backgroundColor: "var(--bg-canvas)",
                      fontFamily: "var(--font-mono)",
                    }}
                  >
                    {pptLogs.join("\n")}
                  </pre>
                </section>
              )}

              {/* Generated .pptx artifact + multi-turn Revise */}
              {pptPath && (
                <section
                  className="rounded-[6px] border p-4"
                  style={{
                    borderColor: "var(--layer-stance)",
                    backgroundColor: "var(--layer-stance-bg)",
                  }}
                >
                  <div className="mb-2 flex flex-wrap items-center justify-between gap-2">
                    <div>
                      <div className="text-[13px] font-semibold" style={{ color: "var(--layer-stance)" }}>
                        演示文稿已生成
                      </div>
                      <div className="selectable font-mono text-[12px]" style={{ color: "var(--ink)" }}>
                        {pptPath}
                      </div>
                    </div>
                    <div className="flex items-center gap-1.5">
                      <button
                        type="button"
                        onClick={() => void openExternalPath({ target: pptPath, reveal_in_folder: false })}
                        className="btn-base btn-primary btn-sm"
                      >
                        <ExternalLink size={12} />
                        <span>系统应用打开</span>
                      </button>
                      <button
                        type="button"
                        onClick={() => void openExternalPath({ target: pptPath, reveal_in_folder: true })}
                        className="btn-base btn-secondary btn-sm"
                      >
                        <FolderOpen size={12} />
                        <span>定位文件</span>
                      </button>
                    </div>
                  </div>

                  {pptSummaries.length > 0 && (
                    <ul className="selectable mb-3 list-disc space-y-1 pl-5 text-[12.5px]">
                      {pptSummaries.map((line, i) => (
                        <li key={i}>{line}</li>
                      ))}
                    </ul>
                  )}

                  {/* Multi-turn Revise prompt */}
                  <div className="flex items-center gap-2 pt-2 border-t" style={{ borderColor: "var(--border)" }}>
                    <input
                      type="text"
                      aria-label="演示修改指令"
                      readOnly={pptBusy}
                      value={pptRevision}
                      onChange={(e) => setPptRevision(e.target.value)}
                      onKeyDown={(e) => {
                        if (e.nativeEvent.isComposing || e.nativeEvent.keyCode === 229) return;
                        if (e.key === "Enter") {
                          e.preventDefault();
                          void handlePptRevise();
                        }
                      }}
                      placeholder="多轮局部修改指令，例如：把第 2 页改成左右双栏对比并强化数字字号…"
                      className="input-desktop flex-1"
                    />
                    <button
                      type="button"
                      disabled={pptBusy || !pptRevision.trim()}
                      onClick={() => void handlePptRevise()}
                      className="btn-base btn-secondary"
                    >
                      <RefreshCw size={12} />
                      <span>微调并重新生成</span>
                    </button>
                  </div>
                </section>
              )}
            </div>
          </div>
        )}
      </div>
      {pendingAction && (
        <Modal labelledBy="studio-confirm-title" onDismiss={() => setPendingAction(null)}>
          <div className="w-full max-w-[380px] rounded-lg border border-[var(--border)] bg-[var(--bg-surface)] p-5 shadow-lg">
            <h2 id="studio-confirm-title" className="mb-2 text-[15px] font-semibold">要替换当前内容吗？</h2>
            <p className="mb-5 text-[var(--ink-secondary)]">{pendingAction.message}</p>
            <div className="flex justify-end gap-2">
              <button type="button" className="btn-base btn-secondary" onClick={() => setPendingAction(null)}>
                继续编辑
              </button>
              <button type="button" className="btn-base btn-secondary text-[var(--danger)]"
                onClick={() => { setPendingAction(null); pendingAction.run(); }}>
                确认替换
              </button>
            </div>
          </div>
        </Modal>
      )}
    </div>
  );
}
