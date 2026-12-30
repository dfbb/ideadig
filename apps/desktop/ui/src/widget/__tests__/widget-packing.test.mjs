import assert from "node:assert/strict";
import { registerHooks } from "node:module";
import path from "node:path";
import { test } from "node:test";
import { fileURLToPath, pathToFileURL } from "node:url";
import * as tsJsonHook from "../../lib/__tests__/ts-json-hook.mjs";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const widgetDir = path.resolve(__dirname, "..");

registerHooks(tsJsonHook);

const packing = await import(pathToFileURL(path.join(widgetDir, "widgetPacking.ts")).href);

test("toSortTimestampMs prefers fetchedAt, normalizes SQL timestamps and sub-ms precision", () => {
  assert.equal(
    packing.toSortTimestampMs("2026-12-30 08:15:00.123456Z", "2026-12-29T00:00:00Z"),
    Date.parse("2026-12-30T08:15:00.123Z")
  );
  assert.equal(
    packing.toSortTimestampMs("  ", "2026-12-29T10:30:00Z"),
    Date.parse("2026-12-29T10:30:00Z")
  );
  assert.equal(packing.toSortTimestampMs("invalid", null), 0);
  assert.equal(packing.toSortTimestampMs(undefined, undefined), 0);
});

test("buildFallbackPages chunks item indices with 2-line clamp and floors step at 1", () => {
  assert.deepEqual(packing.buildFallbackPages(0, 4), []);
  assert.deepEqual(packing.buildFallbackPages(5, 2), [
    [
      { index: 0, lineClamp: 2 },
      { index: 1, lineClamp: 2 },
    ],
    [
      { index: 2, lineClamp: 2 },
      { index: 3, lineClamp: 2 },
    ],
    [{ index: 4, lineClamp: 2 }],
  ]);
  assert.deepEqual(packing.buildFallbackPages(2, 0), [
    [{ index: 0, lineClamp: 2 }],
    [{ index: 1, lineClamp: 2 }],
  ]);
});

test("packMeasuredWidgetRows greedily packs 2-line rows, falls back to 1-line clamp to avoid dead space", () => {
  assert.deepEqual(packing.packMeasuredWidgetRows([], 100, 30), []);

  // Budget = 100.5, oneLineH = 30, divider = 1.
  // Page 1: row 0 (50 -> used 50), row 1 (48 -> used 50+1+48=99 <= 100.5)
  // Page 2: row 2 (60 -> used 60), row 3 (60 fails full 60+1+60=121, fits 1-line 60+1+30=91 <= 100.5 -> breaks)
  // Page 3: row 4 (120 > budget on empty page -> clamped to 1)
  assert.deepEqual(packing.packMeasuredWidgetRows([50, 48, 60, 60, 120], 100, 30), [
    [
      { index: 0, lineClamp: 2 },
      { index: 1, lineClamp: 2 },
    ],
    [
      { index: 2, lineClamp: 2 },
      { index: 3, lineClamp: 1 },
    ],
    [{ index: 4, lineClamp: 1 }],
  ]);

  // Zero/falsy measured row height falls back to oneLineH
  assert.deepEqual(packing.packMeasuredWidgetRows([0, 0], 61, 30), [
    [
      { index: 0, lineClamp: 2 },
      { index: 1, lineClamp: 2 },
    ],
  ]);
});

test("dedupeAndSortWidgetRows deduplicates by id and trailing-slash-normalized url, sorting newest first", () => {
  const result = packing.dedupeAndSortWidgetRows([
    { entry: { id: "a", label: "first" }, url: "https://example.com/p1/", sortMs: 100 },
    { entry: { id: "a", label: "dup-id" }, url: "https://example.com/other", sortMs: 999 },
    { entry: { id: "b", label: "dup-url" }, url: " https://example.com/p1 ", sortMs: 500 },
    { entry: { id: "c", label: "newest" }, url: "https://example.com/p2", sortMs: 300 },
    { entry: { id: "d", label: "empty-url-1" }, url: "", sortMs: 200 },
    { entry: { id: "e", label: "empty-url-2" }, url: "   ", sortMs: 250 },
  ]);

  assert.deepEqual(result, [
    { id: "c", label: "newest" },
    { id: "e", label: "empty-url-2" },
    { id: "d", label: "empty-url-1" },
    { id: "a", label: "first" },
  ]);
});
