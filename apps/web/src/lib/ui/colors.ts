// Stable colours for things that have no colour of their own.

const hash = (s: string) => [...s].reduce((a, c) => a + c.charCodeAt(0), 0);
const hue = (s: string) => `hsl(${(hash(s) * 47) % 360} 65% 70%)`;

const PROJECTS: Record<string, string> = { BB: "#e2934a", BOS: "#b495e4", BAK: "#6cc08a", BRD: "#74a3e6" };

export function projectColor(key: string): string {
  return PROJECTS[key] ?? hue(key);
}

export function labelColor(label: string): string {
  return hue(label);
}

export function agentColor(name: string): string {
  return hue(name);
}
