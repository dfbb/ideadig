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

const formatTestError = (error) => `Error: ${error}`;

function dispatchAll(state, actions) {
  return actions.reduce((cur, action) => chatState.reduceChatSession(cur, action), state);
}

test("send_preparing guards against double-send and send_failed restores draft", () => {
  const initial = dispatchAll(chatState.createInitialChatSessionState(false), [
    { type: "set_draft_input", input: "What are the blindspots?" },
    {
      type: "add_draft_reference",
      reference: { kind: "feed", id: "feed-1", title: "Article 1" },
    },
    { type: "send_preparing" },
  ]);

  assert.equal(initial.sending, true);
  assert.equal(initial.streamingSessionId, null);

  // Repeating send_preparing is a no-op while already sending.
  assert.equal(
    chatState.reduceChatSession(initial, { type: "send_preparing" }).sending,
    true
  );

  const failed = dispatchAll(initial, [
    { type: "set_draft_input", input: "" },
    {
      type: "send_failed",
      draftKey: "__new__",
      restoredText: "What are the blindspots?",
    },
  ]);

  assert.equal(failed.sending, false);
  assert.equal(failed.streamingSessionId, null);
  assert.equal(failed.draftsBySession.__new__.input, "What are the blindspots?");
  assert.deepEqual(failed.draftsBySession.__new__.references, [
    { kind: "feed", id: "feed-1", title: "Article 1" },
  ]);
});

test("out-of-order pi_event delta+done before send_started merges chunks without re-arming stream", () => {
  const state = dispatchAll(chatState.createInitialChatSessionState(false), [
    { type: "set_draft_input", input: "Explain X" },
    { type: "send_preparing" },
    {
      type: "pi_event",
      event: {
        session_id: "sess-1",
        turn_id: "turn-1",
        kind: "delta",
        text: "Hello ",
      },
      formatError: formatTestError,
    },
    {
      type: "pi_event",
      event: {
        session_id: "sess-1",
        turn_id: "turn-1",
        kind: "delta",
        text: "world!",
      },
      formatError: formatTestError,
    },
    {
      type: "pi_event",
      event: {
        session_id: "sess-1",
        turn_id: "turn-1",
        kind: "done",
        text: "Hello world!",
      },
      formatError: formatTestError,
    },
    {
      type: "send_started",
      sessionId: "sess-1",
      turnId: "turn-1",
      userText: "Explain X",
      references: [{ kind: "wiki", id: "claims/x", title: "Claim X" }],
    },
  ]);

  assert.equal(state.sending, false);
  assert.equal(state.streamingSessionId, null);
  assert.equal(state.activeSessionId, "sess-1");
  assert.equal(state.settledTurnIds["turn-1"], true);
  assert.deepEqual(state.draftsBySession.__new__, { input: "", references: [] });
  assert.deepEqual(state.sessionRefsBySession["sess-1"], [
    { kind: "wiki", id: "claims/x", title: "Claim X" },
  ]);
  assert.equal(state.messagesBySession["sess-1"].length, 2);
  assert.equal(state.messagesBySession["sess-1"][0].role, "user");
  assert.equal(state.messagesBySession["sess-1"][0].content, "Explain X");
  assert.equal(state.messagesBySession["sess-1"][1].id, "turn-1");
  assert.equal(state.messagesBySession["sess-1"][1].content, "Hello world!");
  assert.equal(state.messagesBySession["sess-1"][1].streamingText, undefined);
});

test("out-of-order pi_event delta+error before send_started preserves error and leaves stream idle", () => {
  const state = dispatchAll(chatState.createInitialChatSessionState(false), [
    { type: "send_preparing" },
    {
      type: "pi_event",
      event: {
        session_id: "sess-2",
        turn_id: "turn-2",
        kind: "delta",
        text: "Partial",
      },
      formatError: formatTestError,
    },
    {
      type: "pi_event",
      event: {
        session_id: "sess-2",
        turn_id: "turn-2",
        kind: "error",
        error: "model overloaded",
      },
      formatError: formatTestError,
    },
    {
      type: "send_started",
      sessionId: "sess-2",
      turnId: "turn-2",
      userText: "Retry",
      references: [],
    },
  ]);

  assert.equal(state.sending, false);
  assert.equal(state.streamingSessionId, null);
  assert.equal(state.settledTurnIds["turn-2"], true);
  const assistant = state.messagesBySession["sess-2"][1];
  assert.equal(assistant.id, "turn-2");
  assert.equal(assistant.isError, true);
  assert.equal(assistant.content, "Partial\n\n> Error: model overloaded");
  assert.equal(assistant.streamingText, undefined);
});

test("send_started arms streamingSessionId when turn is not yet settled", () => {
  const state = dispatchAll(chatState.createInitialChatSessionState(false), [
    { type: "send_preparing" },
    {
      type: "pi_event",
      event: {
        session_id: "sess-3",
        turn_id: "turn-3",
        kind: "delta",
        text: "First chunk",
      },
      formatError: formatTestError,
    },
    {
      type: "send_started",
      sessionId: "sess-3",
      turnId: "turn-3",
      userText: "Go",
      references: [],
    },
  ]);

  assert.equal(state.sending, false);
  assert.equal(state.streamingSessionId, "sess-3");
  assert.equal(state.messagesBySession["sess-3"][1].content, "First chunk");
  assert.equal(state.messagesBySession["sess-3"][1].streamingText, "First chunk");
});

test("pi_event streams split think tags, orphan closing tag, unclosed think, and ignores thinking event", () => {
  const streamed = dispatchAll(chatState.createInitialChatSessionState(false), [
    {
      type: "send_started",
      sessionId: "sess-think",
      turnId: "turn-think",
      userText: "Think aloud",
      references: [],
    },
    {
      type: "pi_event",
      event: { session_id: "sess-think", turn_id: "turn-think", kind: "thinking", text: "ignored duplicate" },
      formatError: formatTestError,
    },
    {
      type: "pi_event",
      event: { session_id: "sess-think", turn_id: "turn-think", kind: "delta", text: "<thi" },
      formatError: formatTestError,
    },
    {
      type: "pi_event",
      event: { session_id: "sess-think", turn_id: "turn-think", kind: "delta", text: "nk>step 1</thi" },
      formatError: formatTestError,
    },
    {
      type: "pi_event",
      event: { session_id: "sess-think", turn_id: "turn-think", kind: "delta", text: "nk>\n\nVisible" },
      formatError: formatTestError,
    },
  ]);

  const msg = streamed.messagesBySession["sess-think"][1];
  assert.equal(msg.thinking, "step 1");
  assert.equal(msg.content, "Visible");

  const unclosed = dispatchAll(chatState.createInitialChatSessionState(false), [
    {
      type: "pi_event",
      event: { session_id: "sess-u", turn_id: "turn-u", kind: "delta", text: "pre<think>open" },
      formatError: formatTestError,
    },
  ]);
  assert.equal(unclosed.messagesBySession["sess-u"][0].thinking, "open");
  assert.equal(unclosed.messagesBySession["sess-u"][0].content, "pre");

  const orphan = dispatchAll(chatState.createInitialChatSessionState(false), [
    {
      type: "pi_event",
      event: { session_id: "sess-o", turn_id: "turn-o", kind: "delta", text: "prompt thought</think>\nReply" },
      formatError: formatTestError,
    },
  ]);
  assert.equal(orphan.messagesBySession["sess-o"][0].thinking, "prompt thought");
  assert.equal(orphan.messagesBySession["sess-o"][0].content, "Reply");
});

test("pi_event reverse-pairs nested tool calls, dedupes citations, and isolates multi-session proposals and stream termination", () => {
  const state = dispatchAll(chatState.createInitialChatSessionState(false), [
    {
      type: "send_started",
      sessionId: "sess-A",
      turnId: "turn-A",
      userText: "Audit",
      references: [],
    },
    {
      type: "pi_event",
      event: { session_id: "sess-A", turn_id: "turn-A", kind: "tool_start", tool_name: "wiki_search", tool_args: "{\"q\":\"outer\"}" },
      formatError: formatTestError,
    },
    {
      type: "pi_event",
      event: { session_id: "sess-A", turn_id: "turn-A", kind: "tool_start", tool_name: "wiki_search", tool_args: "{\"q\":\"inner\"}" },
      formatError: formatTestError,
    },
    {
      type: "pi_event",
      event: { session_id: "sess-A", turn_id: "turn-A", kind: "tool_end", tool_name: "wiki_search", tool_output: "inner-res" },
      formatError: formatTestError,
    },
    {
      type: "pi_event",
      event: { session_id: "sess-A", turn_id: "turn-A", kind: "tool_end", tool_name: "wiki_search", tool_output: "outer-res" },
      formatError: formatTestError,
    },
    {
      type: "pi_event",
      event: {
        session_id: "sess-A",
        turn_id: "turn-A",
        kind: "citation",
        citation: { code: "W:claims/a", title: "Claim A", target_id: "claims/a", kind: "wiki" },
      },
      formatError: formatTestError,
    },
    {
      type: "pi_event",
      event: {
        session_id: "sess-A",
        turn_id: "turn-A",
        kind: "citation",
        citation: { code: "W:claims/a", title: "Duplicate A", target_id: "claims/a", kind: "wiki" },
      },
      formatError: formatTestError,
    },
    {
      type: "pi_event",
      event: {
        session_id: "sess-B",
        turn_id: "turn-B",
        kind: "evolution_proposal",
        proposal_summary: "Proposal for B",
      },
      formatError: formatTestError,
    },
    {
      type: "pi_event",
      event: {
        session_id: "sess-A",
        turn_id: "turn-A",
        kind: "evolution_proposal",
        proposal_summary: "Proposal for A",
      },
      formatError: formatTestError,
    },
    // Session B terminating must NOT clear streamingSessionId for session A
    {
      type: "pi_event",
      event: {
        session_id: "sess-B",
        turn_id: "turn-B",
        kind: "error",
        error: "b failed",
      },
      formatError: formatTestError,
    },
  ]);

  const msgA = state.messagesBySession["sess-A"][1];
  const msgB = state.messagesBySession["sess-B"][0];
  assert.deepEqual(msgA.tools, [
    { name: "wiki_search", args: "{\"q\":\"outer\"}", output: "outer-res", done: true },
    { name: "wiki_search", args: "{\"q\":\"inner\"}", output: "inner-res", done: true },
  ]);
  assert.deepEqual(msgA.citations, [
    { code: "W:claims/a", title: "Claim A", target_id: "claims/a", kind: "wiki" },
  ]);
  assert.equal(msgA.proposalSummary, "Proposal for A");
  assert.equal(msgB.proposalSummary, "Proposal for B");
  assert.equal(msgB.isError, true);
  assert.equal(state.streamingSessionId, "sess-A");
  assert.equal(state.settledTurnIds["turn-B"], true);
  assert.equal(state.settledTurnIds["turn-A"], undefined);

  const doneA = chatState.reduceChatSession(state, {
    type: "pi_event",
    event: { session_id: "sess-A", turn_id: "turn-A", kind: "done", text: "<think>final</think>\nDone A" },
    formatError: formatTestError,
  });
  assert.equal(doneA.streamingSessionId, null);
  assert.equal(doneA.settledTurnIds["turn-A"], true);
  assert.equal(doneA.messagesBySession["sess-A"][1].thinking, "final");
  assert.equal(doneA.messagesBySession["sess-A"][1].content, "Done A");
});

test("abort_succeeded clears matching stream and marks empty trailing assistant message aborted", () => {
  const started = dispatchAll(chatState.createInitialChatSessionState(false), [
    { type: "send_preparing" },
    {
      type: "send_started",
      sessionId: "sess-abort",
      turnId: "turn-abort",
      userText: "Stop me",
      references: [],
    },
  ]);

  const aborted = chatState.reduceChatSession(started, {
    type: "abort_succeeded",
    sessionId: "sess-abort",
  });
  assert.equal(aborted.sending, false);
  assert.equal(aborted.streamingSessionId, null);
  assert.equal(aborted.messagesBySession["sess-abort"][1].aborted, true);
});

test("cross-view AI 追问 seed and start_new_session isolate __new__ draft and block delayed sessions_loaded hijack", () => {
  const withDrafts = dispatchAll(chatState.createInitialChatSessionState(false), [
    {
      type: "sessions_loaded",
      sessions: [{ session_id: "sess-old-1" }, { session_id: "sess-old-2" }],
    },
    { type: "set_draft_input", input: "Keep sess-old-1 draft" },
    {
      type: "add_draft_reference",
      reference: { kind: "wiki", id: "claims/a", title: "Wiki A" },
    },
    { type: "start_new_session" },
    { type: "set_draft_input", input: "stale article A question" },
    {
      type: "add_draft_reference",
      reference: { kind: "feed", id: "feed-a", title: "Article A" },
    },
    {
      type: "apply_cross_view_seed",
      reference: { kind: "feed", id: "feed-b", title: "Article B" },
      prompt: "",
    },
    {
      type: "sessions_loaded",
      sessions: [{ session_id: "sess-old-1" }, { session_id: "sess-old-2" }],
    },
  ]);

  assert.equal(withDrafts.loadingSessions, false);
  assert.equal(withDrafts.explicitNewSession, true);
  assert.equal(withDrafts.activeSessionId, null);
  assert.deepEqual(withDrafts.draftsBySession["sess-old-1"], {
    input: "Keep sess-old-1 draft",
    references: [{ kind: "wiki", id: "claims/a", title: "Wiki A" }],
  });
  assert.deepEqual(withDrafts.draftsBySession.__new__, {
    input: "",
    references: [{ kind: "feed", id: "feed-b", title: "Article B" }],
  });

  // Initial mount with seed also refuses delayed sessions_loaded hijack.
  const coldSeed = chatState.reduceChatSession(chatState.createInitialChatSessionState(true), {
    type: "sessions_loaded",
    sessions: [{ session_id: "sess-old-1" }],
  });
  assert.equal(coldSeed.activeSessionId, null);
  assert.equal(coldSeed.loadingSessions, false);

  // Removing a reference only removes the matching (kind, id) in the active draft slot.
  const removed = dispatchAll(withDrafts, [
    { type: "select_session", sessionId: "sess-old-1" },
    { type: "remove_draft_reference", kind: "wiki", id: "claims/a" },
  ]);
  assert.equal(removed.activeSessionId, "sess-old-1");
  assert.equal(removed.explicitNewSession, false);
  assert.deepEqual(removed.draftsBySession["sess-old-1"].references, []);
  assert.deepEqual(removed.draftsBySession.__new__.references, [
    { kind: "feed", id: "feed-b", title: "Article B" },
  ]);
});

test("history_loaded parses assistant think blocks and does not overwrite live session messages", () => {
  const loaded = dispatchAll(chatState.createInitialChatSessionState(false), [
    {
      type: "history_loaded",
      sessionId: "sess-h",
      messages: [
        { id: "m1", role: "user", content: "Hi", created_at: "2026-01-01T00:00:00Z" },
        {
          id: "m2",
          role: "assistant",
          content: "<think>reasoned</think>\nAnswer",
          created_at: "2026-01-01T00:00:01Z",
        },
      ],
    },
  ]);
  assert.equal(loaded.messagesBySession["sess-h"][0].content, "Hi");
  assert.equal(loaded.messagesBySession["sess-h"][1].thinking, "reasoned");
  assert.equal(loaded.messagesBySession["sess-h"][1].content, "Answer");

  const kept = chatState.reduceChatSession(loaded, {
    type: "history_loaded",
    sessionId: "sess-h",
    messages: [{ id: "m-stale", role: "user", content: "Stale", created_at: "2026-01-01T00:00:00Z" }],
  });
  assert.equal(kept.messagesBySession["sess-h"].length, 2);
  assert.equal(kept.messagesBySession["sess-h"][0].id, "m1");
});

test("evolution lifecycle tracks active turns and evolution_timeout_tick unlocks retry at 105s", () => {
  const t0 = 1_000_000;
  const started = dispatchAll(chatState.createInitialChatSessionState(false), [
    {
      type: "send_started",
      sessionId: "sess-evo",
      turnId: "turn-evo",
      userText: "Save insight",
      references: [],
    },
    {
      type: "evolution_started",
      sessionId: "sess-evo",
      turnId: "turn-evo",
      startedAtMs: t0,
    },
  ]);
  assert.deepEqual(started.evolvingByTurnId["turn-evo"], {
    sessionId: "sess-evo",
    startedAtMs: t0,
  });

  // Still locked just before 105s.
  const beforeTimeout = chatState.reduceChatSession(started, {
    type: "evolution_timeout_tick",
    nowMs: t0 + chatState.PI_CONFIRM_EVOLUTION_TIMEOUT_MS - 1,
  });
  assert.equal(beforeTimeout, started);

  // Unlocks at exactly 105s so user can retry.
  const timedOut = chatState.reduceChatSession(started, {
    type: "evolution_timeout_tick",
    nowMs: t0 + chatState.PI_CONFIRM_EVOLUTION_TIMEOUT_MS,
  });
  assert.equal(timedOut.evolvingByTurnId["turn-evo"], undefined);

  // Failed attempt also clears lock; retry + success records commitOid on the target turn.
  const failed = dispatchAll(timedOut, [
    { type: "evolution_started", sessionId: "sess-evo", turnId: "turn-evo", startedAtMs: t0 + 110_000 },
    { type: "evolution_failed", turnId: "turn-evo" },
  ]);
  assert.equal(failed.evolvingByTurnId["turn-evo"], undefined);

  const succeeded = dispatchAll(failed, [
    { type: "evolution_started", sessionId: "sess-evo", turnId: "turn-evo", startedAtMs: t0 + 120_000 },
    { type: "evolution_succeeded", sessionId: "sess-evo", turnId: "turn-evo", commitOid: "abc1234deadbeef" },
  ]);
  assert.equal(succeeded.evolvingByTurnId["turn-evo"], undefined);
  assert.equal(succeeded.messagesBySession["sess-evo"][1].evolvedCommit, "abc1234deadbeef");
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
