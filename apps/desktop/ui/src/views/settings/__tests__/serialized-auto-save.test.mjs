import assert from "node:assert/strict";
import { registerHooks } from "node:module";
import path from "node:path";
import { test } from "node:test";
import { fileURLToPath, pathToFileURL } from "node:url";
import * as tsJsonHook from "../../../lib/__tests__/ts-json-hook.mjs";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const settingsDir = path.resolve(__dirname, "..");

registerHooks(tsJsonHook);

const { createSerializedAutoSave } = await import(
  pathToFileURL(path.join(settingsDir, "serializedAutoSave.ts")).href
);

function createDeferred() {
  let resolve;
  let reject;
  const promise = new Promise((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

test("flush() awaits in-flight save promise even when no debounce timer is pending", async () => {
  const firstSave = createDeferred();
  const events = [];

  const queue = createSerializedAutoSave({
    debounceMs: 50,
    validate: () => true,
    persist: async (payload) => {
      events.push(`persist:${payload.value}`);
      return firstSave.promise;
    },
    onDraftChange: () => {},
    onSuccess: ({ saved, isLatest }) => {
      events.push(`success:${saved.value}:${isLatest}`);
    },
    onError: () => {
      events.push("error");
    },
  });

  const commitPromise = queue.commit({ value: 1 });
  let flushResolved = false;
  const flushPromise = queue.flush().then((ok) => {
    flushResolved = true;
    events.push(`flushed:${ok}`);
    return ok;
  });

  await Promise.resolve();
  assert.equal(flushResolved, false);
  assert.deepEqual(events, ["persist:1"]);

  firstSave.resolve({ value: 1 });
  assert.equal(await flushPromise, true);
  assert.equal(await commitPromise, true);
  assert.deepEqual(events, ["persist:1", "success:1:true", "flushed:true"]);
});

test("superseded save completion reports isLatest=false so caller can update baseline without clobbering newer draft", async () => {
  const first = createDeferred();
  const second = createDeferred();
  const calls = [];
  let draft = { value: "initial" };
  let baseline = { value: "initial" };
  const pendingStates = [];

  const queue = createSerializedAutoSave({
    debounceMs: 1000,
    validate: () => true,
    persist: async (payload) => {
      calls.push(payload.value);
      return calls.length === 1 ? first.promise : second.promise;
    },
    onDraftChange: (next) => {
      draft = next;
    },
    onPendingChange: (state) => {
      pendingStates.push({ ...state });
    },
    onSuccess: ({ saved, isLatest }) => {
      baseline = saved;
      if (isLatest) {
        draft = saved;
      }
    },
    onError: () => {},
  });

  const v0 = queue.getVersion();
  const p1 = queue.commit({ value: "first" });
  assert.ok(queue.getVersion() > v0);

  // User makes a newer edit while first save is still in flight
  queue.schedule({ value: "second" });
  first.resolve({ value: "first-saved" });
  assert.equal(await p1, true);

  assert.deepEqual(baseline, { value: "first-saved" });
  assert.deepEqual(draft, { value: "second" });

  const p2 = queue.flush();
  second.resolve({ value: "second-saved" });
  assert.equal(await p2, true);

  assert.deepEqual(baseline, { value: "second-saved" });
  assert.deepEqual(draft, { value: "second-saved" });
  assert.equal(pendingStates.at(-1)?.savingCount, 0);
  assert.equal(pendingStates.at(-1)?.debouncing, false);
});

test("normalize runs before persist and before onDisposeFlush; invalid drafts cancel debounce and reject commit", async () => {
  const persisted = [];
  const flushedOnDispose = [];
  const pendingStates = [];

  const queue = createSerializedAutoSave({
    debounceMs: 5000,
    validate: (v) => v.count >= 0,
    normalize: (v) => ({ ...v, count: Math.min(10, v.count) }),
    persist: async (payload) => {
      persisted.push(payload);
      return payload;
    },
    onDraftChange: () => {},
    onPendingChange: (s) => pendingStates.push({ ...s }),
    onSuccess: () => {},
    onError: () => {},
    onDisposeFlush: (payload) => {
      flushedOnDispose.push(payload);
    },
  });

  assert.equal(await queue.commit({ count: 99 }), true);
  assert.deepEqual(persisted, [{ count: 10 }]);

  // Scheduling a valid draft followed by an invalid draft clears debounce
  queue.schedule({ count: 4 });
  assert.equal(pendingStates.at(-1)?.debouncing, true);
  queue.schedule({ count: -1 });
  assert.equal(pendingStates.at(-1)?.debouncing, false);
  assert.equal(await queue.commit({ count: -2 }), false);
  assert.deepEqual(persisted, [{ count: 10 }]);

  // Valid pending draft is normalized and flushed synchronously on dispose
  queue.schedule({ count: 42 });
  queue.dispose();
  assert.deepEqual(flushedOnDispose, [{ count: 10 }]);
  assert.equal(await queue.flush(), true);
  assert.deepEqual(persisted, [{ count: 10 }]);
});

test("error callback receives isLatest and meta so caller can choose sync or async rollback", async () => {
  const first = createDeferred();
  const errors = [];
  let baseline = { label: "saved" };
  let draft = { label: "saved" };

  const queue = createSerializedAutoSave({
    debounceMs: 500,
    validate: () => true,
    persist: () => first.promise,
    onDraftChange: (next) => {
      draft = next;
    },
    onSuccess: ({ saved }) => {
      baseline = saved;
    },
    onError: ({ error, isLatest, meta }) => {
      errors.push({ message: String(error), isLatest, meta });
      if (isLatest) {
        draft = baseline;
      }
    },
  });

  const p1 = queue.commit({ label: "bad" }, { errorMessage: "save failed" });
  first.reject(new Error("boom"));
  assert.equal(await p1, false);

  assert.deepEqual(draft, { label: "saved" });
  assert.deepEqual(errors, [
    { message: "Error: boom", isLatest: true, meta: { errorMessage: "save failed" } },
  ]);

  // Superseded failure must report isLatest=false
  const second = createDeferred();
  const p2 = queue.commit({ label: "stale" });
  const queue2 = createSerializedAutoSave({
    debounceMs: 500,
    validate: () => true,
    persist: () => second.promise,
    onDraftChange: () => {},
    onSuccess: () => {},
    onError: ({ isLatest }) => errors.push({ isLatest }),
  });
  const p3 = queue2.commit({ label: "older" });
  queue2.schedule({ label: "newer" });
  second.reject(new Error("late boom"));
  first.resolve({ label: "unused" });
  await p2;
  assert.equal(await p3, false);
  assert.equal(errors.at(-1)?.isLatest, false);
});

test("getDraft supplies live state on timer fire, flush, and dispose; null skips saving", async () => {
  const persisted = [];
  const disposed = [];
  let live = { value: "initial", merged: false };

  const queue = createSerializedAutoSave({
    debounceMs: 25,
    getDraft: () => live,
    validate: () => true,
    persist: async (payload) => {
      persisted.push(payload);
      return payload;
    },
    onDraftChange: (next) => {
      live = next;
    },
    onSuccess: () => {},
    onError: () => {},
    onDisposeFlush: (payload) => {
      disposed.push(payload);
    },
  });

  // 1. Timer fire uses live merged draft
  queue.schedule({ value: "edit-1", merged: false });
  live = { value: "edit-1", merged: true };
  await new Promise((resolve) => setTimeout(resolve, 60));
  assert.deepEqual(persisted, [{ value: "edit-1", merged: true }]);

  // 2. flush() uses live merged draft
  queue.schedule({ value: "edit-2", merged: false });
  live = { value: "edit-2", merged: true };
  assert.equal(await queue.flush(), true);
  assert.deepEqual(persisted, [
    { value: "edit-1", merged: true },
    { value: "edit-2", merged: true },
  ]);

  // 3. dispose() uses live merged draft
  queue.schedule({ value: "edit-3", merged: false });
  live = { value: "edit-3", merged: true };
  queue.dispose();
  assert.deepEqual(disposed, [{ value: "edit-3", merged: true }]);

  // 4. getDraft() returning null skips timer fire, flush(), and dispose()
  queue.schedule({ value: "edit-4", merged: false });
  live = null;
  await new Promise((resolve) => setTimeout(resolve, 60));
  assert.equal(persisted.length, 2);

  queue.schedule({ value: "edit-5", merged: false });
  live = null;
  assert.equal(await queue.flush(), true);
  assert.equal(persisted.length, 2);

  queue.schedule({ value: "edit-6", merged: false });
  live = null;
  queue.dispose();
  assert.equal(disposed.length, 1);
});
