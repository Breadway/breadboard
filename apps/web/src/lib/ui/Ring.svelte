<script lang="ts">
  let { done, total, size = 16, color = "var(--done)" }: { done: number; total: number; size?: number; color?: string } = $props();
</script>

<svg width={size} height={size} viewBox="0 0 36 36" role="img" aria-label="{done} of {total} done">
  <circle cx="18" cy="18" r="15" fill="none" stroke="#ffffff14" stroke-width="4" />
  {#if total && done}
    <circle cx="18" cy="18" r="15" fill="none" stroke={color} stroke-width="4" stroke-linecap="round" stroke-dasharray="{(done / total) * 94.2} 94.2" transform="rotate(-90 18 18)" />
  {/if}
</svg>
