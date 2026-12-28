import assert from "node:assert/strict";
import fs from "node:fs";
import { registerHooks } from "node:module";
import path from "node:path";
import { test } from "node:test";
import { fileURLToPath, pathToFileURL } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const viewsDir = path.resolve(__dirname, "..");

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (
      (specifier.startsWith("./") || specifier.startsWith("../")) &&
      context.parentURL?.startsWith("file://")
    ) {
      const parentDir = path.dirname(fileURLToPath(context.parentURL));
      const candidate = path.resolve(parentDir, specifier);
      if (!path.extname(candidate) && fs.existsSync(`${candidate}.ts`)) {
        return { url: pathToFileURL(`${candidate}.ts`).href, shortCircuit: true };
      }
    }
    return nextResolve(specifier, context);
  },
});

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
