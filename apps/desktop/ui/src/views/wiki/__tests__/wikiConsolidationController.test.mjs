import assert from "node:assert/strict";
import { registerHooks } from "node:module";
import path from "node:path";
import { test } from "node:test";
import { fileURLToPath, pathToFileURL } from "node:url";
import * as tsJsonHook from "../../../lib/__tests__/ts-json-hook.mjs";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const wikiDir = path.resolve(__dirname, "..");

registerHooks(tsJsonHook);

const {
  createWikiConsolidationController,
  selectedPlan,
  slugRewrites,
} = await import(pathToFileURL(path.join(wikiDir, "wikiConsolidationController.ts")).href);

function createDeferred() {
  let resolve;
  let reject;
  const promise = new Promise((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

function makePlan(overrides = {}) {
  return {
    page_hashes: {
      "concepts/a": "hash-a",
      "concepts/b": "hash-b",
      "opportunities/c": "hash-c",
    },
    structural_repairs: [
      {
        repair_id: "r-1",
        kind: "related_block",
        slug: "opportunities/c",
        target_slug: null,
      },
      {
        repair_id: "r-2",
        kind: "move_slug",
        slug: "concepts/a",
        target_slug: "claims/a",
      },
    ],
    merge_groups: [
      {
        group_id: "g-1",
        reason: "semantic",
        canonical_slug: "concepts/a",
        merge_slugs: ["concepts/b"],
        rationale: "Same concept",
        preview_summary: "Merge b into a",
      },
    ],
    semantic_status: "complete",
    ...overrides,
  };
}

test("scan transitions idle -> scanning -> ready, selects all repairs, leaves merge groups unselected", async () => {
  const deferred = createDeferred();
  const ctrl = createWikiConsolidationController({
    scan: () => deferred.promise,
    apply: async () => {},
  });

  const seenPhases = [];
  ctrl.subscribe(() => seenPhases.push(ctrl.getSnapshot().phase));
  assert.equal(ctrl.getSnapshot().phase, "idle");

  const scanPromise = ctrl.scan();
  assert.equal(ctrl.getSnapshot().phase, "scanning");

  deferred.resolve(makePlan());
  await scanPromise;

  const snap = ctrl.getSnapshot();
  assert.equal(snap.phase, "ready");
  assert.equal(snap.error, null);
  assert.deepEqual([...snap.selectedRepairIds].sort(), ["r-1", "r-2"]);
  assert.deepEqual([...snap.selectedGroupIds], []);
  assert.deepEqual(seenPhases, ["scanning", "ready"]);
});

test("scan failure enters ready with null plan and captures error", async () => {
  const ctrl = createWikiConsolidationController({
    scan: async () => {
      throw new Error("boom");
    },
    apply: async () => {},
  });

  await ctrl.scan();
  const snap = ctrl.getSnapshot();
  assert.equal(snap.phase, "ready");
  assert.equal(snap.plan, null);
  assert.equal(snap.selectedRepairIds.size, 0);
  assert.equal(snap.selectedGroupIds.size, 0);
  assert.match(snap.error ?? "", /boom/);
});

test("toggleRepair, toggleGroup, and selectedPlan preserve page_hashes verbatim and filter only items", async () => {
  const plan = makePlan();
  const ctrl = createWikiConsolidationController({
    scan: async () => plan,
    apply: async () => {},
  });

  await ctrl.scan();
  ctrl.toggleRepair("r-2");
  ctrl.toggleGroup("g-1");

  const filtered = selectedPlan(ctrl.getSnapshot());
  assert.deepEqual(filtered?.page_hashes, plan.page_hashes);
  assert.deepEqual(
    filtered?.structural_repairs.map((r) => r.repair_id),
    ["r-1"]
  );
  assert.deepEqual(
    filtered?.merge_groups.map((g) => g.group_id),
    ["g-1"]
  );
});

test("apply with zero selected items does not enter applying and returns false", async () => {
  let applyCalls = 0;
  const ctrl = createWikiConsolidationController({
    scan: async () => makePlan(),
    apply: async () => {
      applyCalls += 1;
    },
  });

  await ctrl.scan();
  ctrl.toggleRepair("r-1");
  ctrl.toggleRepair("r-2");

  const ok = await ctrl.apply();
  assert.equal(ok, false);
  assert.equal(applyCalls, 0);
  assert.equal(ctrl.getSnapshot().phase, "ready");
});

test("apply success transitions to idle and returns true; sends only selected subset", async () => {
  const applied = [];
  const deferred = createDeferred();
  const ctrl = createWikiConsolidationController({
    scan: async () => makePlan(),
    apply: (p) => {
      applied.push(p);
      return deferred.promise;
    },
  });

  await ctrl.scan();
  ctrl.toggleRepair("r-2");
  ctrl.toggleGroup("g-1");

  const applyPromise = ctrl.apply();
  assert.equal(ctrl.getSnapshot().phase, "applying");

  deferred.resolve();
  const ok = await applyPromise;
  assert.equal(ok, true);
  assert.equal(ctrl.getSnapshot().phase, "idle");
  assert.equal(applied.length, 1);
  assert.deepEqual(
    applied[0].structural_repairs.map((r) => r.repair_id),
    ["r-1"]
  );
  assert.deepEqual(
    applied[0].merge_groups.map((g) => g.group_id),
    ["g-1"]
  );
});

test("apply failure returns to ready, preserves plan, selections, and error, and returns false", async () => {
  const plan = makePlan();
  const ctrl = createWikiConsolidationController({
    scan: async () => plan,
    apply: async () => {
      throw new Error("hash mismatch");
    },
  });

  await ctrl.scan();
  ctrl.toggleGroup("g-1");
  ctrl.toggleRepair("r-2");

  const ok = await ctrl.apply();
  const snap = ctrl.getSnapshot();
  assert.equal(ok, false);
  assert.equal(snap.phase, "ready");
  assert.deepEqual(snap.plan, plan);
  assert.deepEqual([...snap.selectedRepairIds], ["r-1"]);
  assert.deepEqual([...snap.selectedGroupIds], ["g-1"]);
  assert.match(snap.error ?? "", /hash mismatch/);
});

test("re-entrant scan and apply calls during scanning or applying are no-ops", async () => {
  let scanCalls = 0;
  let applyCalls = 0;
  const scanDeferred = createDeferred();
  const applyDeferred = createDeferred();

  const ctrl = createWikiConsolidationController({
    scan: () => {
      scanCalls += 1;
      return scanDeferred.promise;
    },
    apply: () => {
      applyCalls += 1;
      return applyDeferred.promise;
    },
  });

  const p1 = ctrl.scan();
  await ctrl.scan();
  await ctrl.apply();
  assert.equal(scanCalls, 1);
  assert.equal(applyCalls, 0);

  scanDeferred.resolve(makePlan());
  await p1;

  const a1 = ctrl.apply();
  await ctrl.apply();
  await ctrl.scan();
  assert.equal(scanCalls, 1);
  assert.equal(applyCalls, 1);

  applyDeferred.resolve();
  await a1;
});

test("reset returns to idle and discards late scan resolution and rejection", async () => {
  const firstScan = createDeferred();
  const secondScan = createDeferred();
  let calls = 0;
  const ctrl = createWikiConsolidationController({
    scan: () => {
      calls += 1;
      return calls === 1 ? firstScan.promise : secondScan.promise;
    },
    apply: async () => {},
  });

  const p1 = ctrl.scan();
  ctrl.reset();
  assert.equal(ctrl.getSnapshot().phase, "idle");

  firstScan.resolve(makePlan());
  await p1;
  assert.equal(ctrl.getSnapshot().phase, "idle");
  assert.equal(ctrl.getSnapshot().plan, null);

  const p2 = ctrl.scan();
  ctrl.reset();
  secondScan.reject(new Error("late failure"));
  await p2;
  assert.equal(ctrl.getSnapshot().phase, "idle");
  assert.equal(ctrl.getSnapshot().error, null);
});

test("slugRewrites handles merge-only, move-only, and chained merge-then-move renames", () => {
  const mergeOnly = slugRewrites(
    makePlan({
      structural_repairs: [],
      merge_groups: [
        {
          group_id: "g-1",
          reason: "semantic",
          canonical_slug: "concepts/main",
          merge_slugs: ["concepts/dup-1", "concepts/dup-2"],
          rationale: "",
          preview_summary: "",
        },
      ],
    })
  );
  assert.deepEqual([...mergeOnly.entries()], [
    ["concepts/dup-1", "concepts/main"],
    ["concepts/dup-2", "concepts/main"],
  ]);

  const moveOnly = slugRewrites(
    makePlan({
      structural_repairs: [
        {
          repair_id: "r-move",
          kind: "move_slug",
          slug: "concepts/misplaced",
          target_slug: "claims/misplaced",
        },
        {
          repair_id: "r-related",
          kind: "related_block",
          slug: "opportunities/c",
          target_slug: null,
        },
      ],
      merge_groups: [],
    })
  );
  assert.deepEqual([...moveOnly.entries()], [["concepts/misplaced", "claims/misplaced"]]);

  const chained = slugRewrites(
    makePlan({
      structural_repairs: [
        {
          repair_id: "r-move",
          kind: "move_slug",
          slug: "concepts/a",
          target_slug: "claims/a",
        },
      ],
      merge_groups: [
        {
          group_id: "g-1",
          reason: "semantic",
          canonical_slug: "concepts/a",
          merge_slugs: ["concepts/b"],
          rationale: "",
          preview_summary: "",
        },
      ],
    })
  );
  assert.equal(chained.get("concepts/a"), "claims/a");
  assert.equal(chained.get("concepts/b"), "claims/a");
});
