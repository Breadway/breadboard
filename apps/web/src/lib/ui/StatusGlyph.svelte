<script lang="ts">
  import type { Status } from "@breadboard/api-client";

  let { status, size = 14 }: { status: Status; size?: number } = $props();
  const c = $derived(`var(--${status})`);
</script>

<svg width={size} height={size} viewBox="0 0 16 16" role="img" aria-label={status}>
  <circle cx="8" cy="8" r="6" fill="none" stroke={c} stroke-width="1.7" stroke-dasharray={status === "backlog" ? "2.2 2.3" : undefined} />
  {#if status === "doing"}
    <path d="M8 4.6a3.4 3.4 0 0 1 0 6.8Z" fill={c} />
  {:else if status === "review"}
    <path d="M8 4.6a3.4 3.4 0 1 1-3.4 3.4H8Z" fill={c} />
  {:else if status === "done"}
    <circle cx="8" cy="8" r="6.8" fill={c} />
    <path d="m5 8.2 2 2 4-4.2" fill="none" stroke="#14110e" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" />
  {/if}
</svg>
