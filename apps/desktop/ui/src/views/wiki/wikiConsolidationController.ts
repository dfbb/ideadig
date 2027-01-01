import type { WikiConsolidationPlan } from "../../lib/types";

export type ConsolidationPhase = "idle" | "scanning" | "ready" | "applying";

export interface ConsolidationSnapshot {
  phase: ConsolidationPhase;
  plan: WikiConsolidationPlan | null;
  selectedRepairIds: ReadonlySet<string>;
  selectedGroupIds: ReadonlySet<string>;
  error: string | null;
}

export interface ConsolidationPorts {
  scan(): Promise<WikiConsolidationPlan>;
  apply(plan: WikiConsolidationPlan): Promise<void>;
}

export interface WikiConsolidationController {
  subscribe(listener: () => void): () => void;
  getSnapshot(): ConsolidationSnapshot;
  scan(): Promise<void>;
  toggleRepair(repairId: string): void;
  toggleGroup(groupId: string): void;
  apply(): Promise<boolean>;
  reset(): void;
}

export function selectedPlan(snapshot: ConsolidationSnapshot): WikiConsolidationPlan | null {
  if (!snapshot.plan) return null;
  return {
    page_hashes: snapshot.plan.page_hashes,
    structural_repairs: snapshot.plan.structural_repairs.filter((r) =>
      snapshot.selectedRepairIds.has(r.repair_id)
    ),
    merge_groups: snapshot.plan.merge_groups.filter((g) =>
      snapshot.selectedGroupIds.has(g.group_id)
    ),
    semantic_status: snapshot.plan.semantic_status,
  };
}

export function slugRewrites(plan: WikiConsolidationPlan): Map<string, string> {
  const step = new Map<string, string>();
  for (const repair of plan.structural_repairs) {
    if (repair.kind === "move_slug" && repair.target_slug && repair.target_slug !== repair.slug) {
      step.set(repair.slug, repair.target_slug);
    }
  }
  for (const group of plan.merge_groups) {
    for (const slug of group.merge_slugs) {
      if (slug !== group.canonical_slug) {
        step.set(slug, group.canonical_slug);
      }
    }
  }

  const resolved = new Map<string, string>();
  for (const source of step.keys()) {
    const visited = new Set<string>([source]);
    let current = step.get(source)!;
    while (step.has(current) && !visited.has(current)) {
      visited.add(current);
      current = step.get(current)!;
    }
    if (current !== source) {
      resolved.set(source, current);
    }
  }
  return resolved;
}

function emptySnapshot(): ConsolidationSnapshot {
  return {
    phase: "idle",
    plan: null,
    selectedRepairIds: new Set(),
    selectedGroupIds: new Set(),
    error: null,
  };
}

export function createWikiConsolidationController(
  ports: ConsolidationPorts
): WikiConsolidationController {
  const listeners = new Set<() => void>();
  let snapshot: ConsolidationSnapshot = emptySnapshot();
  let scanSeq = 0;

  function update(next: ConsolidationSnapshot): void {
    snapshot = next;
    for (const listener of [...listeners]) {
      listener();
    }
  }

  return {
    subscribe(listener) {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },

    getSnapshot() {
      return snapshot;
    },

    async scan() {
      if (snapshot.phase === "scanning" || snapshot.phase === "applying") return;
      const seq = ++scanSeq;
      update({
        phase: "scanning",
        plan: null,
        selectedRepairIds: new Set(),
        selectedGroupIds: new Set(),
        error: null,
      });
      try {
        const plan = await ports.scan();
        if (seq !== scanSeq) return;
        update({
          phase: "ready",
          plan,
          selectedRepairIds: new Set(plan.structural_repairs.map((r) => r.repair_id)),
          selectedGroupIds: new Set(),
          error: null,
        });
      } catch (err) {
        if (seq !== scanSeq) return;
        update({
          phase: "ready",
          plan: null,
          selectedRepairIds: new Set(),
          selectedGroupIds: new Set(),
          error: String(err),
        });
      }
    },

    toggleRepair(repairId) {
      if (snapshot.phase !== "ready") return;
      const next = new Set(snapshot.selectedRepairIds);
      if (next.has(repairId)) next.delete(repairId);
      else next.add(repairId);
      update({ ...snapshot, selectedRepairIds: next });
    },

    toggleGroup(groupId) {
      if (snapshot.phase !== "ready") return;
      const next = new Set(snapshot.selectedGroupIds);
      if (next.has(groupId)) next.delete(groupId);
      else next.add(groupId);
      update({ ...snapshot, selectedGroupIds: next });
    },

    async apply() {
      if (snapshot.phase !== "ready") return false;
      const plan = selectedPlan(snapshot);
      if (
        !plan ||
        (plan.structural_repairs.length === 0 && plan.merge_groups.length === 0)
      ) {
        return false;
      }
      const prev = snapshot;
      update({ ...prev, phase: "applying", error: null });
      try {
        await ports.apply(plan);
        update(emptySnapshot());
        return true;
      } catch (err) {
        update({ ...prev, phase: "ready", error: String(err) });
        return false;
      }
    },

    reset() {
      if (snapshot.phase === "applying") return;
      scanSeq += 1;
      update(emptySnapshot());
    },
  };
}
