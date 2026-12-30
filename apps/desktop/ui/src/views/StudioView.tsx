import { useCallback, useDeferredValue, useEffect, useMemo, useRef, useState } from "react";
import {
  Download,
  FileText,
  Plus,
  Presentation,
  Save,
  Search,
} from "lucide-react";
import type { NotifyFn } from "../App";
import {
  onStudioEvent,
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
import { useI18n, type TranslationKey } from "../i18n";
import { StudioDocMode, type DraftViewMode } from "./studio/StudioDocMode";
import { StudioPptxMode } from "./studio/StudioPptxMode";

interface StudioViewProps {
  onDirtyChange: (dirty: boolean) => void;
  seedTopic?: string | null;
  seedWikiIds?: string[];
  newProjectSeq?: number;
  onConsumeSeed: () => void;
  onNotify: NotifyFn;
}

type StudioMode = "doc" | "ppt";

const OUTPUT_KIND_KEYS: Record<string, TranslationKey> = {
  article: "studio.kind.article",
  report: "studio.kind.report",
  speech: "studio.kind.speech",
  ppt: "studio.kind.ppt",
};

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
  newProjectSeq = 0,
  onConsumeSeed,
  onNotify,
}: StudioViewProps) {
  const { t } = useI18n();
  const tRef = useRef(t);
  tRef.current = t;
  const defaultAudience = t("studio.ppt.defaultAudience");
  const keyPointSeparator = t("studio.doc.keyPointSeparator");
  const [projects, setProjects] = useState<StudioProject[]>([]);
  const [projectFilter, setProjectFilter] = useState("");
  const [loadingProjects, setLoadingProjects] = useState(true);
  const [mode, setMode] = useState<StudioMode>("doc");
  const [docProjectId, setDocProjectId] = useState<string | null>(null);
  const [pptProjectId, setPptProjectId] = useState<string | null>(null);
  const activeProjectId = mode === "doc" ? docProjectId : pptProjectId;
  const [pendingAction, setPendingAction] = useState<{ message: string; run: () => void } | null>(null);
  const [blueprintCollapsed, setBlueprintCollapsed] = useState(false);
  const [draftViewMode, setDraftViewMode] = useState<DraftViewMode>("split");
  const lastNewProjectSeqRef = useRef(newProjectSeq);
  const lastPptRevisionRef = useRef<string | null>(null);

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
  const [pptAudience, setPptAudience] = useState<string | null>(null);
  const effectivePptAudience = pptAudience ?? defaultAudience;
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
    (!pptProject && ((pptAudience !== null && pptAudience !== defaultAudience) || pptSlidesCount !== 8));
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
      setPptAudience(null);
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
        if (!cancelled) onNotify(tRef.current("studio.error.loadProjects", { error: String(err) }));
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
    const incomingTopic = seedTopic;
    const incomingIds = seedWikiIds ?? [];
    const applySeed = () => {
      initializedRef.current = true;
      setMode("doc");
      setDocProjectId(null);
      setDraftSaved(null);
      activeProjectIdRef.current = null;
      setDocTopic(incomingTopic);
      setDocSourceIds(incomingIds);
      setBlueprint(null);
      setBlueprintCollapsed(false);
      setDraftMd("");
      setRestoredDraft(false);
      setExportPath(null);
    };
    onConsumeSeed();
    if (docDirty && !isBusyRef.current) {
      setPendingAction({
        message: tRef.current("studio.confirm.seedReplace", { topic: incomingTopic }),
        run: applySeed,
      });
    } else if (!isBusyRef.current) {
      applySeed();
    } else {
      onNotify(tRef.current("studio.error.busySwitchTopic"));
    }
  }, [seedTopic, seedWikiIds, docDirty, onConsumeSeed, onNotify]);

  useEffect(() => {
    if (newProjectSeq === lastNewProjectSeqRef.current) return;
    lastNewProjectSeqRef.current = newProjectSeq;
    if (!isBusyRef.current && !loadingProjects) {
      const startBlank = () => {
        if (mode === "doc") {
          setDocProjectId(null);
          setDocTopic("");
          setDocSourceIds([]);
          setBlueprint(null);
          setBlueprintCollapsed(false);
          setDraftMd("");
          setDraftSaved(null);
          setRestoredDraft(false);
          setExportPath(null);
        } else {
          setPptProjectId(null);
          setPptTopic("");
          setPptOutline([]);
          setPptLogs([]);
          setPptPath(null);
          setPptSummaries([]);
          setPptRevision("");
        }
      };
      if (dirty) {
        setPendingAction({ message: tRef.current("studio.confirm.newProjectDiscard"), run: startBlank });
      } else {
        startBlank();
      }
    }
  }, [newProjectSeq, loadingProjects, mode, dirty]);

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
        void refreshProjects(ev.project_id).catch(() => onNotify(tRef.current("studio.error.refreshProjects")));
        onNotify(tRef.current("studio.notice.docDone"));
      } else if (ev.kind === "pptx_log" && ev.text) {
        setPptLogs((prev) => [...prev, ev.text!]);
      } else if (ev.kind === "pptx_outline" && ev.outline) {
        streamingProjectIdRef.current = null;
        setPptOutline(ev.outline);
        setPptBusy(false);
        void refreshProjects(ev.project_id).catch(() => onNotify(tRef.current("studio.error.refreshProjects")));
        onNotify(tRef.current("studio.notice.outlineGenerated", { count: ev.outline.length }));
      } else if (ev.kind === "pptx_done") {
        streamingProjectIdRef.current = null;
        lastPptRevisionRef.current = null;
        setPptPath(ev.pptx_path ?? null);
        setPptSummaries(ev.slide_summaries ?? []);
        setPptBusy(false);
        void refreshProjects(ev.project_id).catch(() => onNotify(tRef.current("studio.error.refreshProjects")));
        onNotify(tRef.current("studio.notice.pptxDone"));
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
        if (lastPptRevisionRef.current) {
          const failedPrompt = lastPptRevisionRef.current;
          lastPptRevisionRef.current = null;
          setPptRevision((cur) => cur || failedPrompt);
        }
        streamingProjectIdRef.current = null;
        setDocStreaming(false);
        setPptBusy(false);
        onNotify(
          tRef.current("studio.error.runtime", { error: ev.error ?? tRef.current("studio.error.unknown") }),
          true
        );
      }
    });
    return () => {
      void subscription.then((stop) => stop());
    };
  }, [onNotify, refreshProjects]);

  const handleSwitchMode = (nextMode: StudioMode) => {
    if (nextMode === mode) return;
    if (isBusy) {
      onNotify(t("studio.error.busySwitchMode"));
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
            else onNotify(t("studio.error.projectMissing"));
          })
          .catch((err) => onNotify(t("studio.error.readProject", { error: String(err) })))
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
        setPptAudience(null);
        setPptSlidesCount(8);
        setPptOutline([]);
        setPptPath(null);
        setPptSummaries([]);
        setPptLogs([]);
        setPptRevision("");
      }
    };
    if (target === "doc" ? docDirty : pptDirty) {
      setPendingAction({
        message: t(target === "doc" ? "studio.confirm.switchProjectDoc" : "studio.confirm.switchProjectPpt"),
        run,
      });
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
      onNotify(t("studio.notice.blueprintCreated"));
    } catch (err) {
      onNotify(t("studio.error.createBlueprint", { error: String(err) }));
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
      onNotify(t("studio.error.generateDraft", { error: String(err) }));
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
      void refreshProjects(activeProjectId).catch(() => onNotify(t("studio.error.refreshProjects")));
      onNotify(t("studio.notice.exported", { format: format.toUpperCase(), path: res.output_path }));
    } catch (err) {
      onNotify(t("studio.error.exportFailed", { error: String(err) }));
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
    setPptLogs([t("studio.ppt.logStartOutline")]);
    try {
      const res = await studioStartPptx({
        project_id: targetProjectId,
        topic: pptTopic.trim(),
        audience: effectivePptAudience.trim(),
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
      onNotify(t("studio.error.startPptOutline", { error: String(err) }));
    }
  };

  const handlePptBuild = async () => {
    if (!activeProjectId || pptOutline.length === 0 || isBusy) return;
    streamingProjectIdRef.current = activeProjectId;
    setPptBusy(true);
    setPptLogs((prev) => [...prev, t("studio.ppt.logStartBuild")]);
    try {
      await studioStartPptx({
        project_id: activeProjectId,
        topic: pptTopic.trim(),
        audience: effectivePptAudience.trim(),
        target_slides: pptOutline.length,
        phase: "build",
        outline: pptOutline,
        skill_name: "pptx",
      });
    } catch (err) {
      streamingProjectIdRef.current = null;
      setPptBusy(false);
      onNotify(t("studio.error.buildPptx", { error: String(err) }));
    }
  };

  const handlePptRevise = async () => {
    if (!activeProjectId || !pptRevision.trim() || isBusy) return;
    const prompt = pptRevision.trim();
    lastPptRevisionRef.current = prompt;
    streamingProjectIdRef.current = activeProjectId;
    setPptBusy(true);
    setPptLogs((prev) => [...prev, t("studio.ppt.logStartRevise", { prompt })]);
    try {
      await studioStartPptx({
        project_id: activeProjectId,
        topic: pptTopic.trim(),
        audience: effectivePptAudience.trim(),
        target_slides: pptOutline.length,
        phase: "revise",
        outline: pptOutline,
        revision_prompt: prompt,
        skill_name: "pptx",
      });
      setPptRevision("");
    } catch (err) {
      streamingProjectIdRef.current = null;
      lastPptRevisionRef.current = null;
      setPptBusy(false);
      onNotify(t("studio.error.revisePptx", { error: String(err) }), true);
    }
  };

  const filteredProjects = useMemo(() => {
    const q = projectFilter.trim().toLowerCase();
    if (!q) return projects;
    return projects.filter((p) => p.topic.toLowerCase().includes(q));
  }, [projects, projectFilter]);

  const draftWordCount = useMemo(() => draftMd.replace(/\s+/g, "").length, [draftMd]);

  const handleSaveDraftNow = () => {
    if (!activeProjectId || !draftMd) return;
    const ok = writeSavedDraft(activeProjectId, draftMd);
    setDraftSaved(ok);
    if (ok) onNotify(t("studio.notice.draftSaved"));
    else onNotify(t("studio.error.storageFull"), true);
  };

  const moveBlueprintSection = (idx: number, delta: -1 | 1) => {
    if (!blueprint) return;
    const target = idx + delta;
    if (target < 0 || target >= blueprint.sections.length) return;
    const next = [...blueprint.sections];
    [next[idx], next[target]] = [next[target], next[idx]];
    setBlueprint({ ...blueprint, sections: next });
  };

  const movePptSlide = (idx: number, delta: -1 | 1) => {
    const target = idx + delta;
    if (target < 0 || target >= pptOutline.length) return;
    const next = [...pptOutline];
    [next[idx], next[target]] = [next[target], next[idx]];
    setPptOutline(next.map((s, i) => ({ ...s, index: i + 1 })));
  };

  return (
    <div className="flex h-full min-h-0 overflow-hidden">
      {/* Left project history (auto-hidden when 0 projects to avoid empty-rail clutter) */}
      {projects.length > 0 && (
      <div
        className="flex w-[clamp(184px,16vw,220px)] shrink-0 flex-col border-r"
        style={{
          borderColor: "var(--border)",
          backgroundColor: "var(--bg-canvas)",
        }}
      >
        <div className="space-y-2 border-b p-2.5" style={{ borderColor: "var(--border)" }}>
          <button
            type="button"
            disabled={isBusy || loadingProjects}
            onClick={() => changeProject(mode)}
            className="btn-base btn-secondary w-full justify-start"
            title={t("studio.sidebar.newTooltip")}
          >
            <Plus size={13} />
            <span>{t("studio.sidebar.newButton")}</span>
          </button>
          {projects.length > 3 && (
            <div className="search-field relative flex items-center">
              <Search
                size={12}
                className="pointer-events-none absolute left-2.5"
                style={{ color: "var(--ink-muted)" }}
              />
              <input
                type="text"
                value={projectFilter}
                onChange={(e) => setProjectFilter(e.target.value)}
                placeholder={t("studio.sidebar.filterPlaceholder")}
                aria-label={t("studio.sidebar.filterAria")}
                className="input-desktop w-full text-[12px]"
                style={{ height: "25px" }}
              />
            </div>
          )}
        </div>

        <div className="scroll-region flex-1 space-y-0.5 p-2">
          {loadingProjects && projects.length === 0 ? (
            <div className="px-2 py-3 text-[12px]" style={{ color: "var(--ink-muted)" }}>
              {t("studio.sidebar.loading")}
            </div>
          ) : (
            filteredProjects.length === 0 ? (
              <p className="px-2 py-3 text-[12px] leading-relaxed text-[var(--ink-muted)]">
                {projectFilter
                  ? t("studio.sidebar.emptyFiltered")
                  : t("studio.sidebar.empty")}
              </p>
            ) : filteredProjects.map((p) => (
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
                  <span>{OUTPUT_KIND_KEYS[p.output_kind] ? t(OUTPUT_KIND_KEYS[p.output_kind]) : p.output_kind}</span>
                  <span className="tabular-nums">{p.updated_at.slice(5, 10)}</span>
                </span>
              </button>
            ))
          )}
        </div>
      </div>
      )}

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
          <div className="segmented" role="tablist" aria-label={t("studio.mode.ariaLabel")}>
            <button
              type="button"
              role="tab"
              aria-selected={mode === "doc"}
              onClick={() => handleSwitchMode("doc")}
              className="segmented-item"
            >
              <FileText size={12} />
              <span>{t("studio.mode.doc")}</span>{docDirty && <span aria-label={t("studio.mode.docDirtyAria")} className="size-1.5 rounded-full bg-[var(--accent)]" />}
            </button>
            <button
              type="button"
              role="tab"
              aria-selected={mode === "ppt"}
              onClick={() => handleSwitchMode("ppt")}
              className="segmented-item"
            >
              <Presentation size={12} />
              <span>{t("studio.mode.ppt")}</span>{pptDirty && <span aria-label={t("studio.mode.pptDirtyAria")} className="size-1.5 rounded-full bg-[var(--accent)]" />}
            </button>
          </div>

          {mode === "doc" && draftMd && (
            <div className="flex items-center gap-1.5">
              <button
                type="button"
                data-save
                disabled={isBusy || !activeProjectId || !draftMd.trim()}
                onClick={handleSaveDraftNow}
                title={t("studio.toolbar.saveDraftTooltip")}
                className="btn-base btn-secondary btn-sm"
              >
                <Save size={12} />
                <span>{t("studio.toolbar.saveDraft")}</span>
              </button>
              <button
                type="button"
                disabled={isBusy || !draftMd.trim()}
                onClick={() => void handleExportDoc("md")}
                className="btn-base btn-secondary btn-sm"
              >
                <Download size={12} />
                <span>{t("studio.toolbar.exportMd")}</span>
              </button>
              <button
                type="button"
                disabled={isBusy || !draftMd.trim()}
                onClick={() => {
                  const currentTopic =
                    docTopic || projects.find((p) => p.id === activeProjectId)?.topic || t("studio.ppt.defaultTopic");
                  setPptTopic(currentTopic);
                  setMode("ppt");
                }}
                title={t("studio.toolbar.toPptTooltip")}
                className="btn-base btn-secondary btn-sm"
              >
                <Presentation size={12} />
                <span>{t("studio.toolbar.toPpt")}</span>
              </button>
              <button
                type="button"
                disabled={isBusy || !draftMd.trim()}
                onClick={() => void handleExportDoc("docx")}
                className="btn-base btn-primary btn-sm"
              >
                <Download size={12} />
                <span>{t("studio.toolbar.exportDocx")}</span>
              </button>
            </div>
          )}
        </div>

        {/* Mode 1: Document Mode */}
        {mode === "doc" && (
          <StudioDocMode
            docTopic={docTopic}
            docKind={docKind}
            docSourceIds={docSourceIds}
            blueprint={blueprint}
            blueprintCollapsed={blueprintCollapsed}
            blueprintChanged={blueprintChanged}
            draftMd={draftMd}
            draftPreview={draftPreview}
            draftSaved={draftSaved}
            restoredDraft={restoredDraft}
            draftWordCount={draftWordCount}
            draftViewMode={draftViewMode}
            hasDraft={hasDraft}
            exportPath={exportPath}
            isBusy={isBusy}
            loadingProjects={loadingProjects}
            creatingBlueprint={creatingBlueprint}
            docStreaming={docStreaming}
            keyPointSeparator={keyPointSeparator}
            onDocTopicChange={setDocTopic}
            onDocKindChange={setDocKind}
            onRemoveSourceId={(wid) => setDocSourceIds((prev) => prev.filter((id) => id !== wid))}
            onBlueprintChange={setBlueprint}
            onToggleBlueprintCollapsed={() => setBlueprintCollapsed((v) => !v)}
            onMoveBlueprintSection={moveBlueprintSection}
            onCreateBlueprint={() => void handleCreateBlueprint()}
            onGenerateDraft={() => void handleGenerateDraft()}
            onDraftChange={(val) => {
              setDraftMd(val);
              setRestoredDraft(false);
              if (activeProjectId) {
                setDraftSaved(writeSavedDraft(activeProjectId, val));
              }
            }}
            onDraftViewModeChange={setDraftViewMode}
            onConfirmAction={(message, run) => setPendingAction({ message, run })}
            t={t}
          />
        )}

        {/* Mode 2: PPTX Mode (Pi Agent StudioPptx + /skill:pptx) */}
        {mode === "ppt" && (
          <StudioPptxMode
            pptTopic={pptTopic}
            effectivePptAudience={effectivePptAudience}
            pptSlidesCount={pptSlidesCount}
            pptOutline={pptOutline}
            pptLogs={pptLogs}
            pptPath={pptPath}
            pptSummaries={pptSummaries}
            pptRevision={pptRevision}
            outlineChanged={outlineChanged}
            isBusy={isBusy}
            loadingProjects={loadingProjects}
            pptBusy={pptBusy}
            onPptTopicChange={setPptTopic}
            onPptAudienceChange={setPptAudience}
            onPptSlidesCountChange={setPptSlidesCount}
            onPptOutlineChange={setPptOutline}
            onMovePptSlide={movePptSlide}
            onPptRevisionChange={setPptRevision}
            onGenerateOutline={() => void handlePptOutline()}
            onBuildPptx={() => void handlePptBuild()}
            onRevisePptx={() => void handlePptRevise()}
            onConfirmAction={(message, run) => setPendingAction({ message, run })}
            t={t}
          />
        )}
      </div>
      {pendingAction && (
        <Modal labelledBy="studio-confirm-title" onDismiss={() => setPendingAction(null)} dismissOnBackdrop>
          <div className="w-full max-w-[380px] rounded-lg border border-[var(--border)] bg-[var(--bg-surface)] p-5 shadow-lg">
            <h2 id="studio-confirm-title" className="mb-2 text-[15px] font-semibold">{t("studio.confirm.title")}</h2>
            <p className="mb-5 text-[var(--ink-secondary)]">{pendingAction.message}</p>
            <div className="flex justify-end gap-2">
              <button type="button" className="btn-base btn-secondary" onClick={() => setPendingAction(null)}>
                {t("shell.exitConfirm.continueEditing")}
              </button>
              <button type="button" className="btn-base btn-secondary text-[var(--danger)]"
                onClick={() => { setPendingAction(null); pendingAction.run(); }}>
                {t("studio.confirm.replace")}
              </button>
            </div>
          </div>
        </Modal>
      )}
    </div>
  );
}
