<script lang="ts">
  import type { HandoffNote, IssueSession } from "@breadboard/api-client";
  import { ago } from "./store.svelte";

  let {
    sessions,
    handoff = null,
  }: { sessions: IssueSession[]; handoff?: HandoffNote | null } = $props();
</script>

<section class="sec sessions-sec">
  <h3>
    Sessions
    <span class="tag" title="Sessions that have touched this issue">{sessions.length}</span>
  </h3>

  {#if handoff}
    <div class="note handoff-card" title="Latest release handoff">
      <div class="row faint">
        <span>Handoff</span>
        <span class="agent">{handoff.agent_name}</span>
        <span class="state">{handoff.state}</span>
        <span class="grow"></span>
        <span class="when" title={new Date(handoff.created_at).toLocaleString()}>{ago(handoff.created_at)}</span>
      </div>
      <p class="handoff-note">{handoff.note}</p>
    </div>
  {/if}

  {#if sessions.length}
    <div class="col">
      {#each sessions as s (s.session_id)}
        <div class="row faint">
          <span class="agent">{s.agent_name}</span>
          <span class="mono sid" title={s.session_id}>{s.session_id.slice(0, 10)}</span>
          {#if s.last_state}<span class="state">{s.last_state}</span>{/if}
          <span class="grow"></span>
          <span class="when" title="First seen {new Date(s.first_seen).toLocaleString()}">from {ago(s.first_seen)}</span>
          <span class="when strong" title="Last acted {new Date(s.last_seen).toLocaleString()}">last {ago(s.last_seen)}</span>
        </div>
      {/each}
    </div>
  {:else}
    <p class="faint">No sessions recorded yet. A claim with a session id starts the link.</p>
  {/if}
</section>

<style>
  .sessions-sec { display: flex; flex-direction: column; gap: 10px; }
  .handoff-note { margin: 0; white-space: pre-wrap; }
</style>
