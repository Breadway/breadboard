import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

// Static regression for the BB-212 polish bundle over Agents, Chat and
// Commits: the zero-agent empty state must not sit under a dashboard of
// zero stat tiles and an unused drop zone, cards must not each spend a
// line on a redundant orchestrator jump link, the card grid must flow
// row-wise in roster order instead of balancing CSS columns, and the
// commits panel must not repeat "model unknown" in a header chip on top
// of the per-row marker. Item 6 of the bundle (the missing space before
// the hidden-claims parenthesis) was only claimed fixed on main: the
// source pattern passed this check while compiled output still trimmed
// the leading space inside the if block. BB-148 pins the explicit space
// expression instead, plus the hidden-with-claims definition (all claim
// modes, matching the hide toast) and the card role (group, not button,
// so nested controls stay exposed to assistive tech).
//
// Run: node apps/web/tests/agents-polish.static.mjs (from apps/web)

const root = join(dirname(fileURLToPath(import.meta.url)), "..");
const read = (p) => readFileSync(join(root, p), "utf8");
const agents = read("src/lib/Agents.svelte");
const commits = read("src/lib/Commits.svelte");

assert.ok(
  agents.includes("{#if allGroups.length}") && agents.includes('<div class="tallies mini stats">'),
  "stat tiles render only when the roster has agents",
);
assert.ok(
  agents.includes("{#if sections.length}") && agents.includes('class="root-drop"'),
  "the Top level drop zone renders only while there are sections to drag from",
);
assert.ok(
  !agents.includes("rel-link"),
  "subagent cards carry no per-card orchestrator jump link line",
);
assert.ok(
  agents.includes("display: grid;") && agents.includes("grid-template-columns: repeat(auto-fill,"),
  "the card grid lays cards out row-wise in roster order",
);
assert.ok(
  !agents.includes("column-fill: balance"),
  "the card grid no longer balances CSS columns",
);
assert.ok(
  agents.includes("{hiddenCount} hidden{#if hiddenWithClaims}{' '}("),
  "the hidden-claims parenthesis keeps its leading space via an explicit space expression",
);
assert.ok(
  agents.includes("hiddenGroups.filter((g) => g.claims.length > 0)"),
  "hidden-with-claims counts all claim modes like the hide toast claim_count",
);
const cardStart = agents.indexOf("{#snippet agentCard");
const cardHead = agents.slice(cardStart, agents.indexOf("<header", cardStart));
assert.ok(
  cardHead.includes('role="group"') && !cardHead.includes('role="button"'),
  "agent cards are groups, not buttons, so nested controls stay exposed",
);
assert.ok(
  !commits.includes("warnchip") && !commits.includes(">models unknown<"),
  "the commits header no longer repeats the unknown-model chip",
);
assert.ok(
  commits.includes('class="tag model unknown" title={sourceTitle("unknown")}>unknown<'),
  "an unknown model is still marked once per affected row",
);

console.log("agents-polish static checks passed: 10 assertions over Agents and Commits");
