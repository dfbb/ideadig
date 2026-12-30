export interface PackedSlot {
  index: number;
  lineClamp: 1 | 2;
}

export function toSortTimestampMs(
  fetchedAt: string | null | undefined,
  publishedAt: string | null | undefined
): number {
  for (const raw of [fetchedAt, publishedAt]) {
    const trimmed = raw?.trim();
    if (!trimmed) continue;
    const normalized = trimmed
      .replace(/^(\d{4}-\d{2}-\d{2})\s+(\d{2}:\d{2})/, "$1T$2")
      .replace(/(\.\d{3})\d+/, "$1");
    const ms = Date.parse(normalized);
    if (Number.isFinite(ms)) return ms;
  }
  return 0;
}

export function buildFallbackPages(itemCount: number, itemsPerPage: number): PackedSlot[][] {
  if (itemCount <= 0) return [];
  const step = Math.max(1, itemsPerPage);
  const out: PackedSlot[][] = [];
  for (let i = 0; i < itemCount; i += step) {
    const slice: PackedSlot[] = [];
    for (let j = i; j < Math.min(itemCount, i + step); j++) {
      slice.push({ index: j, lineClamp: 2 });
    }
    out.push(slice);
  }
  return out;
}

export function packMeasuredWidgetRows(
  heights: ArrayLike<number>,
  usableHeight: number,
  oneLineH: number
): PackedSlot[][] {
  if (heights.length === 0) return [];
  const budget = Math.max(oneLineH, usableHeight + 0.5);
  const nextPages: PackedSlot[][] = [];
  let idx = 0;
  while (idx < heights.length) {
    const page: PackedSlot[] = [];
    let used = 0;
    while (idx < heights.length) {
      const divider = page.length > 0 ? 1 : 0;
      const fullH = heights[idx] || oneLineH;
      if (page.length === 0) {
        const lineClamp: 1 | 2 = fullH <= budget ? 2 : 1;
        page.push({ index: idx, lineClamp });
        used = lineClamp === 2 ? fullH : Math.min(fullH, oneLineH);
        idx += 1;
      } else if (used + divider + fullH <= budget) {
        page.push({ index: idx, lineClamp: 2 });
        used += divider + fullH;
        idx += 1;
      } else if (used + divider + oneLineH <= budget) {
        page.push({ index: idx, lineClamp: 1 });
        used += divider + oneLineH;
        idx += 1;
        break;
      } else {
        break;
      }
    }
    nextPages.push(page);
  }
  return nextPages;
}

export function dedupeAndSortWidgetRows<T extends { id: string }>(
  candidates: ReadonlyArray<{ entry: T; url: string; sortMs: number }>
): T[] {
  const combined: Array<{ entry: T; sortMs: number }> = [];
  const seenIds = new Set<string>();
  const seenUrls = new Set<string>();
  const normalizeUrlKey = (rawUrl: string) => rawUrl.trim().replace(/\/+$/, "");

  for (const cand of candidates) {
    const urlKey = normalizeUrlKey(cand.url);
    if (seenIds.has(cand.entry.id) || (urlKey && seenUrls.has(urlKey))) continue;
    seenIds.add(cand.entry.id);
    if (urlKey) seenUrls.add(urlKey);
    combined.push({ entry: cand.entry, sortMs: cand.sortMs });
  }

  combined.sort((a, b) => b.sortMs - a.sortMs);
  return combined.map((c) => c.entry);
}
