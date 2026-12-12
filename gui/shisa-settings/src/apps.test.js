import test from "node:test";
import assert from "node:assert/strict";
import { applyProtection, readApps } from "./apps.js";

test("the full list retains protected apps without a desktop entry", async () => {
  const replies = {
    list_installed: [["chat", "Chat", "chat-icon"], ["other", "", ""]],
    list_apps: [["mail", true, ["/mail"], []], ["chat", false, ["/chat"], ["/chat"]]],
  };
  const rows = await readApps(async (name) => replies[name]);
  assert.deepEqual(rows, [
    { id: "chat", name: "Chat", icon: "chat-icon", protected: true, unlocked: false, paths: ["/chat"], effective: ["/chat"] },
    { id: "other", name: "other", icon: "", protected: false, unlocked: false, paths: [], effective: [] },
    { id: "mail", name: "mail", icon: "", protected: true, unlocked: true, paths: ["/mail"], effective: [] },
  ]);
});

test("a poll clears removed protection and reports new rows for a full refresh", () => {
  const row = { id: "old", name: "Old", protected: true, unlocked: true, paths: ["/old"], effective: ["/old"] };
  const missing = applyProtection([row], [["new", false, ["/new"], []]]);
  assert.deepEqual([...missing.keys()], ["new"]);
  assert.deepEqual(row, { id: "old", name: "Old", protected: false, unlocked: false, paths: [], effective: [] });
});
