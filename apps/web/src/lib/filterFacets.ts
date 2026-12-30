import { AGENT_STATES, PRIORITIES, STATUSES } from "@breadboard/api-client";
import { emptyFilters, statusName, store, type ExcludeFacet, type Filters } from "./store.svelte";

export type FacetKey =
  | "project" | "status" | "priority" | "pr" | "blocked" | "claimed" | "assignee"
  | "label" | "agent" | "state" | "cycle" | "epic" | "type";

export const TITLES: Record<FacetKey, string> = {
  project: "Project",
  status: "Status",
  priority: "Priority",
  pr: "Pull request",
  blocked: "Dependencies",
  claimed: "Claim",
  assignee: "Assignee",
  label: "Label",
  agent: "Agent",
  state: "Agent state",
  cycle: "Cycle",
  epic: "Epic",
  type: "Type",
};

export interface FacetOption {
  value: string | number;
  label: string;
  included: boolean;
  excluded: boolean;
  include: () => void;
  /** Absent where the board has no hide rule for this value. */
  exclude?: () => void;
}

type ListKey = "projects" | "cycles" | "epics" | "statuses" | "priorities" | "labels" | "assignees" | "agents" | "agentStates" | "types";

const cap = (s: string) => s.charAt(0).toUpperCase() + s.slice(1);

function listed(list: ListKey, facet: ExcludeFacet, value: string | number, label: string): FacetOption {
  const v = value as never;
  const included = store.isFiltered(list, v);
  const excluded = store.isExcluded(facet, value);
  return {
    value,
    label,
    included,
    excluded,
    include: () => {
      if (excluded) store.toggleExcluded(facet, value);
      store.toggleFilter(list, v);
    },
    exclude: () => {
      if (included) store.toggleFilter(list, v);
      store.toggleExcluded(facet, value);
    },
  };
}

function single(value: string, label: string, included: boolean, set: (on: boolean) => void): FacetOption {
  return { value, label, included, excluded: false, include: () => set(!included) };
}

export function facetOptions(key: FacetKey): FacetOption[] {
  const f = store.filters;
  const claims = store.agents.filter((a) => a.mode === "exclusive");
  const unique = (a: string[]) => [...new Set(a.filter(Boolean))].sort((x, y) => x.localeCompare(y));
  switch (key) {
    case "project":
      return store.projects.filter((p) => !p.archived).map((p) => listed("projects", "project", p.key, `${p.name} · ${p.key}`));
    case "status":
      return STATUSES.map((s) => listed("statuses", "status", s, statusName(s)));
    case "priority":
      return [...PRIORITIES].reverse().map((p) => listed("priorities", "priority", p, cap(p)));
    case "pr":
      return [single("yes", "Has PR", f.has_pr, (on) => (store.filters.has_pr = on))];
    case "blocked":
      return [single("yes", "Blocked", f.blocked, (on) => (store.filters.blocked = on))];
    case "claimed":
      return [
        single("claimed", "Claimed", f.claimed === "claimed", (on) => (store.filters.claimed = on ? "claimed" : "")),
        single("unclaimed", "Unclaimed", f.claimed === "unclaimed", (on) => (store.filters.claimed = on ? "unclaimed" : "")),
      ];
    case "assignee": {
      const ids = [...new Set(store.issues.map((i) => i.assignee_id).filter((v): v is number => v != null))];
      if (store.me && !ids.includes(store.me.id)) ids.push(store.me.id);
      return [
        ...ids.map((id) => listed("assignees", "assignee", id, id === store.me?.id ? "Assigned to me" : store.personName(id))),
        single("none", "Unassigned", f.unassigned, (on) => (store.filters.unassigned = on)),
      ];
    }
    case "label":
      return unique(store.issues.flatMap((i) => i.labels)).map((l) => listed("labels", "label", l, l));
    case "agent":
      return unique(claims.map((a) => a.agent_name)).map((a) => listed("agents", "agent", a, a));
    case "state":
      return AGENT_STATES.filter((s) => claims.some((a) => a.state === s)).map((s) => listed("agentStates", "agentState", s, s));
    case "cycle":
      return store.cycles.map((c) => listed("cycles", "cycle", c.id, c.name + (c.closed ? " · closed" : "")));
    case "epic":
      return store.epics.filter((e) => !e.archived).map((e) => listed("epics", "epic", e.id, `${e.key} · ${e.title}`));
    case "type":
      return [listed("types", "type", "issue", "Issues"), listed("types", "type", "pr", "Pull requests")];
  }
}

const RELAX: Record<FacetKey, [(keyof Filters)[], string?]> = {
  project: [["projects"], "project"],
  status: [["statuses"], "status"],
  priority: [["priorities"], "priority"],
  pr: [["has_pr"]],
  blocked: [["blocked"]],
  claimed: [["claimed"]],
  assignee: [["assignees", "unassigned"], "assignee"],
  label: [["labels"], "label"],
  agent: [["agents"], "agent"],
  state: [["agentStates"], "agentState"],
  cycle: [["cycles"], "cycle"],
  epic: [["epics"], "epic"],
  type: [["types"], "type"],
};

/** How many issues each value of a facet would show, ignoring that facet. */
export function facetCounts(key: FacetKey): Map<string | number, number> {
  const [fields, hidden] = RELAX[key];
  const blank = emptyFilters();
  const out = new Map<string | number, number>();
  for (const o of facetOptions(key)) {
    const pool = store.pool((f) => {
      for (const field of fields) (f as unknown as Record<string, unknown>)[field] = blank[field];
      if (hidden) f.excluded = f.excluded.filter((k) => !k.startsWith(`${hidden}:`));
      const list = (field: keyof Filters) => ((f as unknown as Record<string, unknown[]>)[field] = [o.value]);
      if (key === "pr") f.has_pr = true;
      else if (key === "blocked") f.blocked = true;
      else if (key === "claimed") f.claimed = o.value as Filters["claimed"];
      else if (key === "assignee" && o.value === "none") f.unassigned = true;
      else list(fields[0]);
    });
    out.set(o.value, pool.length);
  }
  return out;
}

export interface Chip {
  id: string;
  label: string;
  not: boolean;
  remove: () => void;
}

export function filterChips(): Chip[] {
  const out: Chip[] = [];
  for (const key of Object.keys(TITLES) as FacetKey[]) {
    for (const o of facetOptions(key)) {
      if (o.included) out.push({ id: `${key}:${o.value}`, label: o.label, not: false, remove: o.include });
      if (o.excluded) out.push({ id: `x:${key}:${o.value}`, label: `Not ${o.label}`, not: true, remove: o.exclude! });
    }
  }
  return out;
}
