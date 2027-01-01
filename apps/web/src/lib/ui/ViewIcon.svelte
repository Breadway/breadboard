<script lang="ts">
  import type { View } from "../store.svelte";

  let { v, size = 16 }: { v: View; size?: number } = $props();
</script>

<svg width={size} height={size} viewBox="0 0 16 16" aria-hidden="true">
  {#if v === "board"}
    <rect x="1.5" y="2" width="3.6" height="12" rx="1" fill="currentColor" />
    <rect x="6.2" y="2" width="3.6" height="8" rx="1" fill="currentColor" opacity=".7" />
    <rect x="10.9" y="2" width="3.6" height="10" rx="1" fill="currentColor" opacity=".45" />
  {:else if v === "reviews"}
    <path d="M1.5 8S4 3.5 8 3.5 14.5 8 14.5 8 12 12.5 8 12.5 1.5 8 1.5 8Z" fill="none" stroke="currentColor" stroke-width="1.4"/><circle cx="8" cy="8" r="2" fill="currentColor"/>{:else if v === "approvals"}
    <path d="M2 8.6 6 12.5 14 3.5" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" />
  {:else if v === "inbox"}
    <path d="M2 9.5 3.8 3h8.4L14 9.5V13H2zM2 9.5h3.5l1 1.7h3l1-1.7H14" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linejoin="round" />
  {:else if v === "chat"}
    <path d="M2.2 3.4h11.6a1 1 0 0 1 1 1v6.2a1 1 0 0 1-1 1H7l-3.4 2.6v-2.6H2.2a1 1 0 0 1-1-1V4.4a1 1 0 0 1 1-1z" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linejoin="round" />
  {:else if v === "agents"}
    <circle cx="5.5" cy="5" r="2.3" fill="none" stroke="currentColor" stroke-width="1.4" /><circle cx="11" cy="6" r="1.8" fill="none" stroke="currentColor" stroke-width="1.3" opacity=".65" /><path d="M1.5 13.5c0-2.2 1.8-3.5 4-3.5s4 1.3 4 3.5M10 13.5c.2-1.8 1.5-2.8 3-2.8 1 0 1.9.4 2.4 1.2" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" />
  {:else if v === "settings"}
    <g transform="scale(0.6667)">
      <path fill="currentColor" d="M19.14 12.94c.04-.3.06-.61.06-.94 0-.32-.02-.64-.07-.94l2.03-1.58a.49.49 0 0 0 .12-.61l-1.92-3.32a.49.49 0 0 0-.59-.22l-2.39.96c-.5-.38-1.03-.7-1.62-.94l-.36-2.54a.48.48 0 0 0-.48-.41h-3.84a.48.48 0 0 0-.48.41l-.36 2.54c-.59.24-1.13.57-1.62.94l-2.39-.96a.49.49 0 0 0-.59.22L2.74 8.87c-.12.21-.08.47.12.61l2.03 1.58c-.05.3-.09.63-.09.94s.02.64.07.94l-2.03 1.58a.49.49 0 0 0-.12.61l1.92 3.32c.12.22.37.29.59.22l2.39-.96c.5.38 1.03.7 1.62.94l.36 2.54c.05.24.24.41.48.41h3.84c.24 0 .44-.17.48-.41l.36-2.54c.59-.24 1.13-.57 1.62-.94l2.39.96c.22.08.47 0 .59-.22l1.92-3.32a.49.49 0 0 0-.12-.61l-2.01-1.58zM12 15.6c-1.98 0-3.6-1.62-3.6-3.6s1.62-3.6 3.6-3.6 3.6 1.62 3.6 3.6-1.62 3.6-3.6 3.6z" />
    </g>
  {/if}
</svg>
