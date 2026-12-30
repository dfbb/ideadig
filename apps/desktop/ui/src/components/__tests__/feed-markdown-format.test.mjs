import assert from "node:assert/strict";
import { registerHooks } from "node:module";
import path from "node:path";
import { test } from "node:test";
import { fileURLToPath, pathToFileURL } from "node:url";
import * as tsJsonHook from "../../lib/__tests__/ts-json-hook.mjs";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const componentsDir = path.resolve(__dirname, "..");

registerHooks(tsJsonHook);

const fmt = await import(pathToFileURL(path.join(componentsDir, "feedMarkdownFormat.ts")).href);

test("deriveConciseHeadline preserves short single-line titles and condenses long multi-line markdown", () => {
  assert.equal(fmt.deriveConciseHeadline("  "), "");
  assert.equal(fmt.deriveConciseHeadline("Short article title"), "Short article title");

  const multiLine = "---\n# **Bold** [linked title](https://example.com) with ![](img.png)\nsecond line";
  assert.equal(fmt.deriveConciseHeadline(multiLine), "Bold linked title with");

  const veryLong = "A".repeat(130);
  const condensed = fmt.deriveConciseHeadline(veryLong);
  assert.equal(condensed.length, 89);
  assert.ok(condensed.endsWith("…"));
});

test("parseMethodologyInsight splits epistemic tags and retains untagged leading text", () => {
  assert.deepEqual(fmt.parseMethodologyInsight("   "), []);
  assert.deepEqual(
    fmt.parseMethodologyInsight(
      "Intro context [FACT] Verified metric [AI_INFERENCE] Likely trend [MY_STANCE] Keep local-first"
    ),
    [
      { tag: undefined, text: "Intro context" },
      { tag: "FACT", text: "Verified metric" },
      { tag: "AI_INFERENCE", text: "Likely trend" },
      { tag: "MY_STANCE", text: "Keep local-first" },
    ]
  );
  assert.deepEqual(
    fmt.parseMethodologyInsight("[EXT_VIEW] External viewpoint only"),
    [{ tag: "EXT_VIEW", text: "External viewpoint only" }]
  );
});

test("formatEnrichmentMarkdown splits dense circled-number sequences into bullet lines", () => {
  const plain = "Only one item ① stays inline.";
  assert.equal(fmt.formatEnrichmentMarkdown(plain), plain);

  const alreadyBulleted = "① first\n- ② second";
  assert.equal(fmt.formatEnrichmentMarkdown(alreadyBulleted), alreadyBulleted);

  assert.equal(
    fmt.formatEnrichmentMarkdown("Summary ① Point A ② Point B ③ Point C"),
    "Summary\n- **①** Point A\n- **②** Point B\n- **③** Point C"
  );
});

test("splitLongSingleLineProse breaks dense prose while leaving markdown structures untouched", () => {
  const heading = `# ${"Heading ".repeat(60)}`;
  assert.equal(fmt.splitLongSingleLineProse(heading), heading);

  const listLine = `- ${"bullet ".repeat(60)}`;
  assert.equal(fmt.splitLongSingleLineProse(listLine), listLine);

  const denseLatin = [
    "Sentence one carries plenty of technical detail about local-first software architecture and offline storage.",
    "Sentence two expands on synchronization invariants, deterministic conflict resolution, and fast local indexing.",
    "Sentence three explains how background jobs coordinate indexing without stalling the interactive reader pane.",
    "Sentence four concludes with clear verification strategies across unit, contract, and end-to-end integration tests.",
  ].join(" ");
  const split = fmt.splitLongSingleLineProse(denseLatin);
  assert.ok(split.includes("\n\n"), "Expected dense single-line prose to be split into paragraphs");
});

test("preserveSocialHardBreaks adds trailing double spaces outside fences, headings, tables, and lists", () => {
  const post = [
    "Line one",
    "Line two",
    "```ts",
    "const a = 1;",
    "const b = 2;",
    "```",
    "# Heading",
    "After heading",
    "- List item",
  ].join("\n");

  assert.equal(
    fmt.preserveSocialHardBreaks(post),
    [
      "Line one  ",
      "Line two",
      "```ts",
      "const a = 1;",
      "const b = 2;",
      "```",
      "# Heading",
      "After heading",
      "- List item",
    ].join("\n")
  );
});

test("formatRawArticleMarkdown normalizes img tags, keeps code fences intact, and applies social breaks", () => {
  const raw = 'Intro<img alt="x" src="https://example.com/a.png">Next\r\n\r\n```js\nconst x = 1;\nconst y = 2;\n```';
  assert.equal(
    fmt.formatRawArticleMarkdown(raw, "rss"),
    "Intro\n\n![](https://example.com/a.png)\n\nNext\n\n```js\nconst x = 1;\nconst y = 2;\n```"
  );

  const tweet = "First line\nSecond line";
  assert.equal(fmt.formatRawArticleMarkdown(tweet, "twitter"), "First line  \nSecond line");
  assert.equal(fmt.formatRawArticleMarkdown(tweet, "x"), "First line  \nSecond line");
  assert.equal(fmt.formatRawArticleMarkdown(tweet, "weibo"), "First line  \nSecond line");
  assert.equal(fmt.formatRawArticleMarkdown(tweet, "rss"), "First line\nSecond line");
  assert.equal(fmt.formatRawArticleMarkdown("   ", "rss"), "");
});

test("isYoutubeItem matches platform and youtube hosts only", () => {
  assert.equal(fmt.isYoutubeItem({ platform: "YouTube", canonical_url: "https://example.com/v" }), true);
  assert.equal(fmt.isYoutubeItem({ platform: "rss", canonical_url: "https://youtu.be/abc123" }), true);
  assert.equal(fmt.isYoutubeItem({ platform: "rss", canonical_url: "https://www.youtube.com/watch?v=1" }), true);
  assert.equal(fmt.isYoutubeItem({ platform: "rss", canonical_url: "https://m.youtube.com/watch?v=1" }), true);
  assert.equal(fmt.isYoutubeItem({ platform: "rss", canonical_url: "https://notyoutube.com/watch?v=1" }), false);
  assert.equal(fmt.isYoutubeItem({ platform: "rss", canonical_url: "not-a-url" }), false);
});

test("formatAge formats null, epoch seconds/millis, ISO strings, and honors injected translator", () => {
  const dict = {
    "reader.age.recent": "recent",
    "reader.age.justNow": "just now",
    "reader.age.hoursAgo": "{count}h ago",
    "reader.age.daysAgo": "{count}d ago",
  };
  const mockT = (key, params) => {
    const tpl = dict[key] ?? key;
    return params ? tpl.replace("{count}", String(params.count)) : tpl;
  };

  assert.equal(fmt.formatAge(null, mockT), "recent");
  assert.equal(fmt.formatAge("not-a-date", mockT), "not-a-date");

  const nowMs = Date.now();
  assert.equal(fmt.formatAge(String(Math.floor(nowMs / 1000)), mockT), "just now");
  assert.equal(fmt.formatAge(String(nowMs - 3 * 3600_000), mockT), "3h ago");
  assert.equal(fmt.formatAge(new Date(nowMs - 48 * 3600_000).toISOString(), mockT), "2d ago");
});
