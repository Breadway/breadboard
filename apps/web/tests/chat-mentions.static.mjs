import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

// Static companion to chat-mentions.browser.mjs for BB-207: the mention
// picker must not go back to a full-width panel, a blind alphabetical
// prefix slice, or silence about matches past the cap. The browser test
// proves the ranking on a live roster; this asserts the wiring in CI.
//
// Run: node apps/web/tests/chat-mentions.static.mjs (from apps/web)

const root = join(dirname(fileURLToPath(import.meta.url)), "..");
const chat = readFileSync(join(root, "src", "lib", "Chat.svelte"), "utf8");

assert.ok(
  chat.includes("width: min(360px, 100%);"),
  "the mentions panel is fitted to a capped width instead of spanning the composer",
);
assert.ok(
  !chat.includes("justify-content: space-between;"),
  "mention rows keep the kind label beside the slug instead of pushing it to a far edge",
);
assert.ok(
  chat.includes("function mentionMatchTier"),
  "mention matching classifies prefix, segment and substring matches",
);
assert.ok(
  chat.includes('slug.split("-").some((segment) => segment.startsWith(query))'),
  "a hyphen segment query matches, so a later word of the name is reachable",
);
assert.ok(
  chat.includes("latestAuthorAt") && chat.includes("latestMentionAt"),
  "ranking uses recent authorship and mentions from this room's history",
);
assert.ok(
  chat.includes("orchestrators.has(item.slug)"),
  "ranking boosts agents that act as an orchestrator",
);
assert.ok(
  chat.includes("const mentionItems = $derived(mentionMatches.slice(0, 10));"),
  "the visible list is still capped, over the ranked matches",
);
assert.ok(
  chat.includes("{mentionTotal} matches: showing {mentionItems.length}, keep typing to narrow"),
  "a truncated list reports the full count and how to narrow it",
);
assert.ok(
  chat.includes(".atts {") && chat.includes("align-items: flex-start;"),
  "attachment rows size to content instead of stretching to the tallest tile (BB-212)",
);

console.log("chat-mentions static checks passed: 9 assertions over Chat.svelte");
