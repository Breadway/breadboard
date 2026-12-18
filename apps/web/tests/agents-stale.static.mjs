import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

// Static companion to agents-stale-filter.browser.mjs for BB-230: the Agents
// page hides stale cards by default, exposes a counted "Show stale" toggle,
// keeps live cards visible and first, and reports live/stale/abandoned/hidden
// in the header. The browser test proves the Stale claims segment still shows
// a stale claim; this asserts the wiring that makes that true.
//
// Run: node apps/web/tests/agents-stale.static.mjs (from apps/web)

const root = join(dirname(fileURLToPath(import.meta.url)), "..");
const agents = readFileSync(join(root, "src", "lib", "Agents.svelte"), "utf8");

assert.match(
  agents,
  /let showStale = \$state\(false\);/,
  "stale cards are hidden by default",
);
assert.ok(
  agents.includes("const staleVisible = $derived(showStale || staleOnly);"),
  "the Stale claims segment implies Show stale instead of fighting the default",
);
assert.ok(
  agents.includes('if (g.abandoned && !showAbandoned && !staleVisible && !g.pinned && !g.launchError && g.dispatches.length === 0 && g.name !== focus) continue;'),
  "the abandoned toggle stays independent, Show stale can reveal abandoned too, and a card with dispatched work queued (BB-155) or a failed launch (BB-156) always stays visible",
);
assert.ok(
  agents.includes('if (g.presence === "stale" && !g.abandoned && !staleVisible && !g.pinned && !g.launchError && g.dispatches.length === 0 && g.name !== focus) continue;'),
  "the default view filters non-abandoned stale roster presence unless stale is visible",
);
assert.ok(
  agents.includes('if (g.presence === "stale" && !g.abandoned && !staleVisible && !g.pinned && !g.launchError && g.dispatches.length === 0 && g.name !== focus) return false;'),
  "stale cards cannot render while hidden by default",
);
assert.ok(
  agents.includes('const staleGroups = $derived(allGroups.filter((g) => g.presence === "stale"));'),
  "the toggle count derives from roster presence and excludes always-visible pinned cards",
);
assert.ok(
  agents.includes('{showStale ? "Showing stale" : "Show stale"} <span>{staleToggleCount}</span>'),
  "the toggle is labelled Show stale with its count",
);
assert.ok(
  agents.includes("aria-pressed={showStale}"),
  "the stale toggle exposes its pressed state",
);
assert.ok(
  agents.includes("Stale claims <span"),
  "the segment is labelled Stale claims to distinguish it from Show stale",
);
assert.ok(
  agents.includes('<span>stale</span>') && agents.includes("<b>{staleAgentCount}</b>"),
  "the header reports a stale count",
);
assert.ok(
  agents.includes('<span>live</span>') &&
    agents.includes('<span>abandoned</span>') &&
    agents.includes('<span>hidden</span>'),
  "the header reports live, abandoned and hidden beside stale",
);
assert.ok(
  agents.includes('(g.pinned ? 0 : 3) + (g.paused ? 2 : g.presence === "live" ? 0 : 1)'),
  "live cards sort before stale cards, with paused last",
);
assert.ok(
  agents.includes("No stale claims: every claim has a heartbeat inside the last 5 minutes."),
  "the stale empty state talks about claim heartbeats, not agent freshness",
);
assert.ok(
  agents.includes("stale and hidden from the default view"),
  "the default empty state explains that stale cards are hidden by default",
);

console.log("agents-stale static checks passed: 16 assertions over Agents.svelte");
