<script lang="ts">
  import { store } from "../store.svelte";
  import { agentColor } from "./colors";

  // People on shared projects are known by login; anyone else is drawn as a
  // numbered disc with a tooltip.
  let { userId = null, name = "", size }: { userId?: number | null; name?: string; size?: number } = $props();
  const isMe = $derived(userId != null && userId === store.me?.id);
  const who = $derived(name || (isMe ? (store.me?.login ?? "") : userId != null ? (store.people[userId] ?? `#${userId}`) : ""));
  const color = $derived(isMe || (name && name === store.me?.login) ? "var(--accent)" : agentColor(who));
  const box = $derived(size ? `width:${size}px;height:${size}px;font-size:${Math.round(size * 0.43)}px;` : "");
</script>

{#if who}
  <span class="av" style="{box}--c:{color}" title={isMe ? "Assigned to you" : name || `Assigned to ${who}`}>{who.slice(0, 2).toUpperCase()}</span>
{:else}
  <span class="av none" style={box} title="Unassigned"></span>
{/if}
