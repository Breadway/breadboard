<script lang="ts">
  const PATHS = {
    upload: "M8 10.5v-8M4.8 5.5 8 2.3l3.2 3.2M2.5 10.5v2a1 1 0 0 0 1 1h9a1 1 0 0 0 1-1v-2",
    search: "M7 12a5 5 0 1 0 0-10 5 5 0 0 0 0 10Zm3.6-1.4L14 14",
    filter: "M2 4h12M4.5 8h7M7 12h2",
    plus: "M8 3v10M3 8h10",
    x: "M4 4l8 8M12 4l-8 8",
    more: "M3.5 8h.01M8 8h.01M12.5 8h.01",
    menu: "M2.5 4.5h11M2.5 8h11M2.5 11.5h11",
    block: "M8 14A6 6 0 1 0 8 2a6 6 0 0 0 0 12ZM3.8 3.8l8.4 8.4",
    clock: "M8 14A6 6 0 1 0 8 2a6 6 0 0 0 0 12ZM8 5v3.2l2.2 1.3",
    pr: "M4 5.5v5M4 5.5a1.7 1.7 0 1 0 0-3.4 1.7 1.7 0 0 0 0 3.4Zm0 8.4a1.7 1.7 0 1 0 0-3.4 1.7 1.7 0 0 0 0 3.4Zm8 0a1.7 1.7 0 1 0 0-3.4 1.7 1.7 0 0 0 0 3.4Zm0-3.4V7a2 2 0 0 0-2-2H8",
    sync: "M13 7a5 5 0 0 0-9-2L3 6.5M3 3v3.5h3.5M3 9a5 5 0 0 0 9 2l1-1.5M13 13V9.5H9.5",
    note: "M3.5 4h9M3.5 8h9M3.5 12h5",
    queue: "M8 14A6 6 0 1 0 8 2a6 6 0 0 0 0 12ZM8 5.5V8h2",
  };

  let { name, size = 14 }: { name: keyof typeof PATHS; size?: number } = $props();
</script>

<svg width={size} height={size} viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d={PATHS[name]} /></svg>
