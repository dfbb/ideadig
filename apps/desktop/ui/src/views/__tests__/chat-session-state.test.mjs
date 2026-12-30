import assert from "node:assert/strict";
import { registerHooks } from "node:module";
import path from "node:path";
import { test } from "node:test";
import { fileURLToPath, pathToFileURL } from "node:url";
import * as tsJsonHook from "../../lib/__tests__/ts-json-hook.mjs";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const viewsDir = path.resolve(__dirname, "..");

registerHooks(tsJsonHook);

const chatState = await import(pathToFileURL(path.join(viewsDir, "chatSessionState.ts")).href);

test("resolveInitialActiveSessionId keeps explicit new session when session list resolves later", () => {
  const history = [{ session_id: "sess-old-1" }, { session_id: "sess-old-2" }];

  // Arrived from Reading View "AI 追问": must stay on new session (null), never jump to sess-old-1
  assert.equal(chatState.resolveInitialActiveSessionId(null, history, true), null);

  // Normal initial visit to ChatView without explicit new session: selects latest historical session
  assert.equal(chatState.resolveInitialActiveSessionId(null, history, false), "sess-old-1");

  // Already selected a session: preserves it
  assert.equal(chatState.resolveInitialActiveSessionId("sess-old-2", history, true), "sess-old-2");

  // Empty history: stays null
  assert.equal(chatState.resolveInitialActiveSessionId(null, [], false), null);
});

test("applyCrossViewSeedDraft starts a clean new-session draft without leaking prior article refs", () => {
  const prev = {
    "sess-existing": {
      input: "keep existing session draft",
      references: [{ kind: "wiki", id: "claims/a", title: "Wiki A" }],
    },
    __new__: {
      input: "stale question about article A",
      references: [{ kind: "feed", id: "feed-a", title: "Article A" }],
    },
  };

  const next = chatState.applyCrossViewSeedDraft(
    prev,
    "__new__",
    { kind: "feed", id: "feed-b", title: "Article B" },
    ""
  );

  assert.deepEqual(next.__new__, {
    input: "",
    references: [{ kind: "feed", id: "feed-b", title: "Article B" }],
  });
  assert.deepEqual(next["sess-existing"], prev["sess-existing"]);
});

test("buildArticleStarterPrompts anchors prompts to current reading article title", () => {
  const starters = chatState.buildArticleStarterPrompts("本地优先 AI 架构");
  assert.equal(starters.length, 4);
  for (const item of starters) {
    assert.ok(item.title.length > 0);
    assert.ok(item.prompt.includes("《本地优先 AI 架构》"));
  }
});

test("buildConfirmEvolutionPayload preserves full follow-up reply and includes attached feed ref", () => {
  const longReply = "A".repeat(600);
  const payload = chatState.buildConfirmEvolutionPayload(
    {
      content: longReply,
      citations: [{ target_id: "claims/verification-engineering" }],
    },
    { kind: "feed", id: "item_abc", title: "Addy Osmani" }
  );
  assert.equal(payload.summary_note.length, 600);
  assert.deepEqual(payload.source_refs, ["item_abc", "claims/verification-engineering"]);
});

test("withEvolutionTimeout rejects hung promise so button never stays stuck in 沉淀中", async () => {
  const never = new Promise(() => {});
  await assert.rejects(
    () => chatState.withEvolutionTimeout(never, 40),
    /沉淀到知识库超时/
  );
  const fast = await chatState.withEvolutionTimeout(Promise.resolve("ok-commit"), 500);
  assert.equal(fast, "ok-commit");
});

test("chatSessionState helpers honor injected non-zh translator", async () => {
  const dict = {
    "chat.evolution.timeout": "Evolution timed out after {seconds}s. Please retry.",
    "chat.article.currentLabel": "current article",
    "chat.articleStarter.methodology.title": "Methodology breakdown",
    "chat.articleStarter.methodology.summary": "Deconstruct the core claims with your framework.",
    "chat.articleStarter.methodology.prompt": "Break down \"{title}\" with my framework.",
    "chat.articleStarter.arguments.title": "Arguments & fragile premises",
    "chat.articleStarter.arguments.summary": "Extract key evidence and hidden assumptions.",
    "chat.articleStarter.arguments.prompt": "Extract core arguments of \"{title}\".",
    "chat.articleStarter.wikiCompare.title": "Compare with my wiki",
    "chat.articleStarter.wikiCompare.summary": "Find net information gain against prior notes.",
    "chat.articleStarter.wikiCompare.prompt": "Compare \"{title}\" with my personal wiki.",
    "chat.articleStarter.counterview.title": "Counterarguments & falsification",
    "chat.articleStarter.counterview.summary": "Challenge the thesis with falsifiable checks.",
    "chat.articleStarter.counterview.prompt": "Challenge \"{title}\" from the opposite angle.",
  };
  const mockT = (key, params) => {
    const template = dict[key] ?? key;
    if (!params) return template;
    return template.replace(/\{([a-zA-Z0-9_]+)\}/g, (_, k) =>
      Object.prototype.hasOwnProperty.call(params, k) ? String(params[k]) : `{${k}}`
    );
  };

  const starters = chatState.buildArticleStarterPrompts("   ", mockT);
  assert.equal(starters.length, 4);
  assert.equal(starters[0].title, "Methodology breakdown");
  assert.equal(starters[0].summary, "Deconstruct the core claims with your framework.");
  assert.equal(starters[0].prompt, "Break down \"current article\" with my framework.");
  assert.equal(starters[3].prompt, "Challenge \"current article\" from the opposite angle.");

  const never = new Promise(() => {});
  await assert.rejects(
    () => chatState.withEvolutionTimeout(never, 2000 - 1960, mockT),
    /Evolution timed out after 0s\. Please retry\./
  );
});

test("splitThinkContent strips matched, unclosed, and orphan think blocks while preserving visible text", () => {
  assert.deepEqual(chatState.splitThinkContent("Plain answer"), {
    thinking: "",
    content: "Plain answer",
  });

  assert.deepEqual(
    chatState.splitThinkContent("<think>step 1</think>\n\nFinal answer"),
    {
      thinking: "step 1",
      content: "Final answer",
    }
  );

  assert.deepEqual(
    chatState.splitThinkContent("<think>first</think>mid<think>second</think>  body"),
    {
      thinking: "first\nsecond",
      content: "mid  body",
    }
  );

  assert.deepEqual(
    chatState.splitThinkContent("prefix<think>still streaming"),
    {
      thinking: "still streaming",
      content: "prefix",
    }
  );

  assert.deepEqual(
    chatState.splitThinkContent("prompt thought</think>\nVisible reply"),
    {
      thinking: "prompt thought",
      content: "Visible reply",
    }
  );

  assert.deepEqual(
    chatState.splitThinkContent("<think>a</think>b</think>c"),
    {
      thinking: "a\nb",
      content: "c",
    }
  );
});

test("getSkillDisplay and getSkillTitle map known skills via translator and fall back to slash name", () => {
  const dict = {
    "chat.skill.contradiction-audit.title": "Contradiction Audit",
    "chat.skill.contradiction-audit.summary": "Find conflicts across notes.",
  };
  const mockT = (key) => dict[key] ?? key;

  assert.deepEqual(
    chatState.getSkillDisplay(
      { name: "contradiction-audit", description: "ignored desc" },
      mockT
    ),
    {
      title: "Contradiction Audit",
      summary: "Find conflicts across notes.",
    }
  );
  assert.equal(chatState.getSkillTitle("contradiction-audit", mockT), "Contradiction Audit");

  assert.deepEqual(
    chatState.getSkillDisplay(
      { name: "custom-skill", description: "Custom summary" },
      mockT
    ),
    {
      title: "/custom-skill",
      summary: "Custom summary",
    }
  );
  assert.equal(chatState.getSkillTitle("custom-skill", mockT), "/custom-skill");
});
