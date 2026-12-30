<script lang="ts">
  import type { Priority } from "@breadboard/api-client";

  let { priority, size = 14 }: { priority: Priority; size?: number } = $props();
  const level = $derived(({ low: 1, medium: 2, high: 3 } as Record<string, number>)[priority] ?? 0);
</script>

<svg width={size} height={size} viewBox="0 0 16 16" role="img" aria-label="{priority} priority">
  {#if priority === "urgent"}
    <rect x="1.5" y="1.5" width="13" height="13" rx="3.5" fill="var(--danger)" />
    <path d="M8 4.5v4.2M8 11.3v.2" stroke="#1c0b08" stroke-width="2" stroke-linecap="round" />
  {:else}
    {#each [0, 1, 2] as i (i)}
      <rect x={2 + i * 4.5} y={10 - i * 3.5} width="3" height={4 + i * 3.5} rx="1" fill={i < level ? (priority === "high" ? "var(--accent)" : "var(--dim)") : "#ffffff1f"} />
    {/each}
  {/if}
</svg>
