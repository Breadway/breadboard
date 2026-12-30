import type { Issue, IssueLink, Project } from "@breadboard/api-client";

export type PullLink = { url: string; label: string; repo: string; number: number | null };

export function providerUrl(provider: string, repo: string, number: number, kind: "pr" | "issue" = "pr") {
  const path = provider === "github" ? (kind === "pr" ? "pull" : "issues") : (kind === "pr" ? "pulls" : "issues");
  return `${provider === "github" ? "https://github.com" : "https://git.breadway.dev"}/${repo}/${path}/${number}`;
}

function refUrl(issue: Issue, num: number | null | undefined): string | null {
  if (!num) return null;
  if (issue.forgejo_ref) return providerUrl(issue.forgejo_ref.provider, issue.forgejo_ref.repo, num);
  const p = (issue as Issue & { project_key?: string }).project_key;
  return p ? providerUrl(issue.provider, p, num) : null;
}

/** Pull requests linked to an issue: closing PRs, PR cards, claims and review requests. */
export function linkedPrs(issue: Issue, extra: { url?: string | null; number?: number | null; provider?: string; repo?: string | null }[] = [], find?: (id: number) => Issue | undefined): PullLink[] {
  const found = new Map<string, PullLink>();
  const add = (url: string | null | undefined, label: string, repo = "", number: number | null = null) => {
    if (!url || !/^https?:\/\//i.test(url) || found.has(url)) return;
    found.set(url, { url, label, repo, number });
  };
  for (const raw of extra) {
    const url = raw.url && /^https?:\/\//i.test(raw.url) ? raw.url : raw.number && raw.repo ? providerUrl(raw.provider ?? "forgejo", raw.repo, raw.number) : null;
    if (url) {
      const m = url.match(/\/(?:pull|pulls|merge_requests)\/(\d+)/);
      add(url, `PR${m ? " #" + m[1] : ""}`, raw.repo ?? "", m ? Number(m[1]) : raw.number ?? null);
    }
  }
  for (const l of issue.links as IssueLink[]) {
    if (l.kind !== "closed-by" && l.kind !== "relates-to" && l.kind !== "blocks" && l.kind !== "blocked-by") continue;
    const target = find?.(l.target_id);
    if (!target || target.type !== "pr") continue;
    const ref = target.forgejo_ref;
    const url = ref ? providerUrl(ref.provider, ref.repo, ref.number) : target.secondary_ref ? providerUrl(target.secondary_ref.provider, target.secondary_ref.repo, target.secondary_ref.number) : null;
    if (url && l.kind === "closed-by") add(url, `PR #${ref?.number ?? target.id}`, ref?.repo ?? "", ref?.number ?? null);
    else if (url) add(url, `PR #${ref?.number ?? target.id}`, ref?.repo ?? "", ref?.number ?? null);
  }
  return [...found.values()];
}

export function prHrefForNumber(issue: Issue, num: string, project?: Project | null): string | null {
  const n = Number(num.replace(/^#/, ""));
  if (Number.isFinite(n) && issue.forgejo_ref) return providerUrl(issue.forgejo_ref.provider, issue.forgejo_ref.repo, n);
  if (Number.isFinite(n) && project?.forgejo_repo) return providerUrl(project.provider, project.forgejo_repo, n);
  return null;
}
