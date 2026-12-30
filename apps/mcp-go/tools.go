package main

// The tool set: names, descriptions and argument schemas, in the order they
// are registered.

var (
	statuses       = []string{"backlog", "todo", "doing", "review", "done"}
	priorities     = []string{"none", "low", "medium", "high", "urgent"}
	artifactKinds  = []string{"bench", "screenshot", "ci-log", "diff", "trace", "other"}
	linkKinds      = []string{"blocks", "blocked-by", "relates-to"}
	approvalKinds  = []string{"approval", "info", "maintenance"}
	urgencies      = []string{"low", "normal", "high"}
	approvalStates = []string{"pending", "approved", "declined", "changes", "answered", "withdrawn", "expired"}
	windowStates   = []string{"proposed", "approved", "in_progress", "completed", "cancelled"}
	agentStates    = []string{
		"planned", "implementing", "awaiting-review", "reworking", "awaiting-ci",
		"awaiting-merge", "verifying", "blocked", "needs-user", "done",
	}
)

func toolDefs() []toolDef {
	strList := arrayOf(str())
	links := arrayOf(object(req("kind", oneOf(linkKinds...)), req("target", str().d("target issue key or id"))))
	attachment := object(
		opt("artifact_id", integer().d("existing screenshot artifact on the ask's issue")),
		opt("caption", str().d("caption under the image")),
		opt("filename", str().d("display filename for a base64 upload")),
		opt("mime", str().d("e.g. image/png; screenshots must be png, jpeg, gif or webp")),
		opt("data_base64", str().d("base64 image data (raw or a data: URL)")),
	)
	window := object(
		opt("project", str().d("project key, defaults to the ask's project")),
		opt("title", str().d("window title, defaults to the ask title")),
		req("starts_at", str().d("RFC3339 start instant, e.g. 2026-11-29T02:00:00Z")),
		req("ends_at", str().d("RFC3339 end instant; at least 15 minutes and at most 24 hours later")),
		opt("timezone", str().d("IANA timezone for display, e.g. Australia/Perth")),
		opt("services", strList.d("services affected")),
		opt("reason", str()),
		opt("risks", str()),
		opt("rollback", str()),
		opt("runbook_md", str().d("markdown runbook; numbered headings become steps")),
	)
	issueKey := req("key", str().d("issue key, e.g. BREAD-42"))
	agentName := opt("agent_name", str())

	return []toolDef{
		{name: "whoami", description: "The signed-in user and the server URL.", handle: whoami},
		{name: "list_issues", description: "List issues, optionally filtered.", handle: listIssues, params: []field{
			opt("project", str().d("project key, e.g. BREAD")),
			opt("status", oneOf(statuses...)),
			opt("cycle", str().d("cycle name or id")),
			opt("epic", str().d("epic key or id")),
			opt("assignee_id", num().d("filter by an arbitrary assignee's user id")),
			opt("mine", boolean().d("only issues assigned to me")),
			opt("limit", integer().moreThan(0).atMost(2000).d("page size when you only want one page")),
			opt("offset", integer().atLeast(0).d("rows to skip, with limit")),
		}},
		{name: "get_issue", description: "One issue with its comments.", handle: getIssue, params: []field{issueKey}},
		{name: "board", description: "The board grouped by status (counts + titles).", handle: board, params: []field{
			opt("project", str()),
			opt("cycle", str()),
			opt("epic", str().d("epic key or id")),
			opt("assignee_id", num().d("filter by an arbitrary assignee's user id")),
		}},
		{name: "create_issue", description: "Create an issue. Title is required, and so is the right project once there is more than one. " +
			"ROUTING RULES (important): file the issue where the work actually lives. " +
			"(1) A repo-backed project is for that repo's code and issues only; its cards sync to the repo's tracker, " +
			"so never put local machine config, dotfiles, environment breakage, or a misbehaving bread module there. " +
			"(2) Work about the machine, tooling, or several repos at once belongs in a native (repo-less) project; " +
			"create one with create_project if none fits. " +
			"(3) A brand-new project that is not on Forgejo yet should get its own native breadboard project now and be " +
			"tracked there; attach the repo later with update_project or add_repo. " +
			"(4) Do not use a catch-all/roadmap project (for example ROAD) as a dumping ground. " +
			"If no existing project clearly owns the work, stop and create the right one rather than guessing. " +
			"If you later open a PR that resolves this issue, reference its key with a closing keyword in the PR body " +
			"(e.g. \"Closes ECO-17\" or \"Closes #17\"); breadboard links the PR to the issue and collapses them into " +
			"one card instead of showing two unrelated ones.", handle: createIssue, params: []field{
			req("title", str()),
			opt("project", str().d("project key, e.g. BREAD; required when more than one project exists")),
			opt("body", str()),
			opt("priority", oneOf(priorities...)),
			opt("estimate", num()),
			opt("labels", strList),
			opt("epic", str().d("epic key or id")),
			opt("cycle", str().d("cycle name or id")),
		}},
		{name: "update_issue", description: "Patch an issue. Any omitted field is left unchanged. CLAIM FIRST: agents must " +
			"call claim_issue before starting work (first claim wins; 409 means someone else is on it: " +
			"check list_agents / agent_status and work something else). Heartbeat with update_claim at " +
			"least every 5 minutes while work is in progress or the Agents page marks the claim stale. " +
			"Release with release_claim when done. Workflow: move to doing when you actually start work (not just at the end); backlog/todo " +
			"→ doing → review (implemented, not yet verified/deployed) → done (verified live). " +
			"Don't jump straight from backlog/todo to review or done.", handle: updateIssue, params: []field{
			req("key", str()),
			opt("status", oneOf(statuses...)),
			opt("priority", oneOf(priorities...)),
			opt("title", str()),
			opt("body", str()),
			opt("estimate", num().orNull().d("story points, or null to clear")),
			opt("labels", strList.d("replaces the whole label set")),
			opt("epic", str().orNull().d("epic key/id, or null to clear")),
			opt("cycle", str().orNull().d("cycle name/id, or null to clear")),
			opt("assign_to_me", boolean()),
			opt("unassign", boolean()),
			opt("add_links", links.d("manual links to add (blocks/blocked-by/relates-to); synced closes/closed-by links are untouched")),
			opt("remove_links", links.d("manual links to remove")),
		}},
		{name: "move_issue", description: "Shorthand: set an issue's status. CLAIM FIRST with claim_issue (and heartbeat via " +
			"update_claim); 409 means another agent holds it. Workflow: doing when work actually starts, review once " +
			"implemented (not yet verified/deployed), done only after you've verified it. Don't skip " +
			"doing on the way to review/done.", handle: moveIssue, params: []field{
			req("key", str()), req("status", oneOf(statuses...)),
		}},
		{name: "delete_issue", description: "Permanently delete an issue. There is no undo.", handle: deleteIssue,
			params: []field{req("key", str())}},
		{name: "move_issue_project", description: "Move an issue to a different project; it is reassigned a new key/number in that project.",
			handle: moveIssueProject, params: []field{req("key", str()), req("project", str().d("target project key"))}},
		{name: "comment", description: "Add a comment to an issue (pushed to Forgejo if the issue is linked).",
			handle: comment, params: []field{req("key", str()), req("body", str())}},
		{name: "activity", description: "An issue's change history.", handle: activity, params: []field{req("key", str())}},
		{name: "list_artifacts", description: "List typed evidence attached to an issue (benches, screenshots, CI logs, diffs, traces). " +
			"Each row shows the uploader agent and session id plus its expiry.", handle: listArtifacts, params: []field{issueKey}},
		{name: "attach_artifact", description: "Attach immutable evidence to an issue. Pass base64 data (raw or a data: URL). " +
			"Kinds: bench, screenshot, ci-log, diff, trace, other. A screenshot must be png, jpeg, gif " +
			"or webp; svg and other types are refused. Limits: 10 MB for a screenshot, bench or other; " +
			"25 MB for a diff; 50 MB for a CI log or trace. Optionally tie it to a comment_id or a " +
			"review_ref (review key or URL). The row records the agent name and session id that " +
			"produced it.", handle: attachArtifact, params: []field{
			issueKey,
			req("kind", oneOf(artifactKinds...).d("artifact kind")),
			req("filename", str().d("display filename, also used to infer the mime type")),
			req("data_base64", str().d("base64 file contents (raw or a data: URL)")),
			opt("mime", str().d("e.g. image/png or text/plain")),
			opt("comment_id", integer().d("attach to this comment on the issue")),
			opt("review_ref", str().d("review request key or URL this evidence belongs to")),
			opt("agent_name", str().d("agent name; defaults to this MCP session")),
		}},
		{name: "record_commit", description: "Record which agent, session and model produced a commit. Call this right after committing a " +
			"change for an issue, so a bug can be traced from issue to commit to model. The server records " +
			"the agent and session of this exact call and resolves the model from usage data for that " +
			"session; it never guesses from whichever agent was last active. If this session used " +
			"more than one model, pass model explicitly. Pass workdir (the local repo path) to fill commit " +
			"tree_sha and patch_id from git, which lets a later rebase or squash match this record. " +
			"When workdir is given it must be a git work tree and the commit must resolve there; otherwise " +
			"the tool returns an explicit error and records nothing. " +
			"If no model can be established it is stored as unknown, not invented.", handle: recordCommit, params: []field{
			req("repo", str().d("owner/name, e.g. Breadway/breadboard")),
			req("sha", str().d("full commit sha (a short sha is expanded when workdir is given)")),
			req("issue", str().d("issue key, e.g. BB-163")),
			opt("note", str().d("optional one-line context")),
			opt("model", str().d("explicit model id; use it when this session switched models")),
			opt("provider", str().d("explicit provider id, e.g. opencode-go")),
			opt("patch_id", str().d("git patch-id --stable, for rebase matching")),
			opt("tree_sha", str().d("commit tree sha, for squash matching")),
			opt("workdir", str().d("local repository path; fills sha, tree_sha and patch_id from git when omitted")),
		}},
		{name: "list_projects", description: "All projects.", handle: listProjects},
		{name: "list_epics", description: "All epics with done/total progress.", handle: listEpics},
		{name: "list_cycles", description: "All cycles.", handle: listCycles},
		{name: "get_epic", description: "Get an epic by key or id, including its progress and child issues.", handle: getEpic,
			params: []field{req("epic", str().d("epic key or id"))}},
		{name: "create_epic", description: "Create an epic, optionally scoped to a project.", handle: createEpic, params: []field{
			req("key", str().d("epic key")),
			req("title", str()),
			opt("description", str()),
			opt("project", str().d("project key or id")),
		}},
		{name: "update_epic", description: "Update an epic by key or id. Omitted fields are left unchanged; description may be null to clear it.",
			handle: updateEpic, params: []field{
				req("epic", str().d("epic key or id")),
				opt("title", str()),
				opt("description", str().orNull()),
				opt("archived", boolean()),
			}},
		{name: "delete_epic", description: "Delete an epic by key or id. Child issues are kept and unlinked from the epic.",
			handle: deleteEpic, params: []field{req("epic", str().d("epic key or id"))}},
		{name: "create_cycle", description: "Create a cycle with inclusive ISO dates.", handle: createCycle, params: []field{
			req("name", str()),
			req("starts_on", str().d("cycle start date in YYYY-MM-DD form")),
			req("ends_on", str().d("cycle end date in YYYY-MM-DD form")),
			opt("project_ids", arrayOf(integer()).d("projects whose new issues default to this cycle")),
		}},
		{name: "update_cycle_projects", description: "Replace the projects selected for a cycle's new-issue defaults. Existing issues are not moved.",
			handle: updateCycleProjects, params: []field{
				req("cycle", str().d("cycle name or id")),
				req("project_ids", arrayOf(integer())),
			}},
		{name: "start_cycle", description: "Start a cycle by name or id.", handle: cycleAction("start"),
			params: []field{req("cycle", str().d("cycle name or id"))}},
		{name: "end_cycle", description: "End a cycle by name or id.", handle: cycleAction("end"),
			params: []field{req("cycle", str().d("cycle name or id"))}},
		{name: "list_repos", description: "Forgejo repos being synced.", handle: listRepos},
		{name: "create_project", description: "Create a project. Repo-less by default, which is the right choice for a new project that does not have a " +
			"Forgejo repo yet, and for work about the machine/tooling rather than one repo's code. " +
			"Pass forgejo_repo only when this project tracks an actual repo (equivalent to add_repo right after). " +
			"Prefer creating a focused project over filing unrelated work into another project's tracker.",
			handle: createProject, params: []field{
				req("key", str()),
				req("name", str()),
				opt("forgejo_repo", str().d("owner/name, only for a project that tracks that repo")),
			}},
		{name: "update_project", description: "Rename a project, archive/unarchive it, or attach/detach its Forgejo repo mapping. Omitted " +
			"fields are left unchanged; pass forgejo_repo: null to detach it.", handle: updateProject, params: []field{
			req("project", str().d("project key or id")),
			opt("name", str()),
			opt("archived", boolean()),
			opt("forgejo_repo", str().orNull().d("owner/name to attach, or null to detach")),
		}},
		{name: "add_repo", description: "Map a Forgejo repo to a project and start syncing its issues.", handle: addRepo, params: []field{
			req("repo", str().d("owner/name")), req("key", str()), opt("name", str()),
		}},
		{name: "remove_repo", description: "Stop syncing a Forgejo repo (disables it; the project and its already-synced issues stay).",
			handle: removeRepo, params: []field{req("repo", str().d("owner/name"))}},
		{name: "reconcile", description: "Run a Forgejo reconcile pass now.", handle: reconcile},
		{name: "claim_issue", description: "Claim an issue as an agent. REQUIRED FIRST STEP before any implementation work: " +
			"no code changes without holding the claim. " +
			"NAME FIRST: call name_agent before claiming anything; agent names are free-form and should be " +
			"fun and memorable (Toasty Pretzel, Crumb Baron, Saucy Baguette). Reuse the same name across " +
			"issues so the Agents tab groups your work; after naming, omit agent_name here. " +
			"mode=exclusive (default) is real work: first claim wins (409 means another agent has it: do not " +
			"fight the lock, check agent_status and pick other work), and it moves backlog/todo to doing and " +
			"assigns the card to you. Exclusive claims are budgeted (10 per agent name, 100 per orchestrator " +
			"tree); a refusal names the limit and the claim to release, and intents are never capped. " +
			"If the issue is dispatched to a named agent (dispatch_issue), only that name can claim it " +
			"exclusively while the dispatch stands; the refusal names the dispatched agent. " +
			"mode=intent is a soft reservation for work you plan to take later: it " +
			"never moves the card and never blocks anyone. " +
			"The MCP server auto-heartbeats your claim every 60s while this process is alive, so it stays live; " +
			"the result includes the issue's latest handoff note when one exists, so a resuming session can pick " +
			"up context. call release_claim with a handoff note when done and update_claim to report state/PR progress.",
			handle: claimIssue, params: []field{
				issueKey,
				opt("agent_name", str().d("fun, memorable agent name (e.g. Toasty Pretzel); reuse it across issues. Omit for a generated one")),
				opt("mode", oneOf("exclusive", "intent").d("exclusive (default) or soft intent")),
				opt("message", str().d("one-line message shown under your name in the Agents view")),
				opt("session_id", str().d("agent session id for ownership checks")),
				opt("state", oneOf(agentStates...).d("lifecycle state, default implementing")),
				opt("note", str().d("what you are doing right now")),
				opt("branch", str()),
				opt("worktree", str()),
				opt("repo", str()),
				opt("pr_url", str()),
				opt("pr_number", num()),
				opt("head_sha", str()),
			}},
		{name: "update_claim", description: "Heartbeat / update your claim (refreshes the live signal on the Agents page). Only the claiming user may update.",
			handle: updateClaim, params: []field{
				issueKey,
				agentName,
				opt("state", oneOf(agentStates...)),
				opt("message", str().orNull().d("one-line message under your name; null clears it")),
				opt("session_id", str().orNull()),
				opt("note", str().orNull()),
				opt("branch", str().orNull()),
				opt("worktree", str().orNull()),
				opt("repo", str().orNull()),
				opt("pr_url", str().orNull()),
				opt("pr_number", num().orNull()),
				opt("head_sha", str().orNull()),
			}},
		{name: "dispatch_issue", description: "Dispatch an issue to a named agent (BB-155): deterministic assignment instead of the claiming " +
			"race. While the dispatch stands, only that agent name can take the exclusive claim; every other " +
			"claim is refused naming the dispatched agent. The target agent is woken with a chat DM naming " +
			"the issue, and the work queues on its agent card. The target must be a known roster name, not " +
			"paused, and below its live claim budgets; a paused, unknown or full agent is refused (409) and " +
			"the issue does NOT fall back to first-come claiming. Dispatching again to a different agent " +
			"replaces the assignment (the old one is kept as cleared history). You dispatch as yourself: " +
			"from_agent_name defaults to this session's agent name. Under an agent credential the server " +
			"binds it to the token's proven identity and refuses a mismatch; under a human user token it " +
			"is attribution, the same trust level as claim agent_name.", handle: dispatchIssue, params: []field{
			issueKey,
			req("agent_name", str().d("the agent being assigned the issue (must be a known roster name, not paused, below budget)")),
			opt("from_agent_name", str().d("dispatching agent name; defaults to this session's name. Omit only when dispatching as the signed-in human")),
			opt("note", str().d("one-line context sent to the dispatched agent with the wake-up DM")),
		}},
		{name: "clear_dispatch", description: "Unassign a dispatched issue (BB-155), returning it to the normal first-come claim pool. A human " +
			"with issue-edit rights may always clear; an agent may clear only its own dispatch or one " +
			"dispatched to it. from_agent_name defaults to this session's agent name.", handle: clearDispatch, params: []field{
			issueKey,
			opt("from_agent_name", str().d("clearing agent name; defaults to this session's name")),
		}},
		{name: "list_agent_dispatches", description: "List the active dispatch queue for an agent (BB-155), oldest first: work assigned to that name " +
			"that only it can claim. agent_name defaults to this session's name.", handle: listAgentDispatches, params: []field{
			opt("agent_name", str().d("agent whose queue to list; defaults to this session's name")),
		}},
		{name: "release_claim", description: "Release your claim (exclusive or intent). The card keeps its status; only the agent tint goes away. " +
			"REQUIRED: pass note, one line covering what is done, what is next and what is risky, so the next " +
			"session can pick the issue up. The server refuses a release without it (400), and the error names " +
			"the rule. The only exception is an explicit no_note=true for a claim that never held work: an intent " +
			"claim, or an exclusive claim still in planned state with no branch, worktree, repo, PR or head commit. " +
			"Pass agent_name when you hold more than one claim on the issue.", handle: releaseClaim, params: []field{
			issueKey,
			opt("agent_name", str().d("which of your claims to release")),
			opt("note", str().d("REQUIRED handoff: done, next and risky in one line (500 chars max). Refused without it unless no_note is true and the claim never held work.")),
			opt("no_note", boolean().d("Explicitly release a claim that never held work without a handoff. Only valid for an intent claim or a planned exclusive claim with no branch, worktree, repo, PR or commit; otherwise the server refuses.")),
		}},
		{name: "set_agent_message", description: "Set or clear the one-line message shown under your name in the Agents view. " +
			"Use it for what you are about (or a fun motto); keep it to one short line. " +
			"Call name_agent first if you have not chosen a name for this process yet.", handle: setAgentMessage, params: []field{
			req("message", str().d("one line, max 120 chars; empty clears it")),
			opt("agent_name", str().d("defaults to this process's generated name")),
		}},
		{name: "name_agent", noRegister: true, description: "Name this conversation before you claim any work. Sets the name later claim and chat calls use " +
			"(so you can omit agent_name), registers your profile in the Agents view, and starts chat " +
			"polling. Pick something fun and memorable, and reuse it across issues. Before claims exist a " +
			"rename is free; after claims exist the server moves them with the profile or refuses a target " +
			"already in use. Only this conversation is renamed: another OpenCode session sharing the same " +
			"MCP server keeps its own name. This also lets the chat plugin map this session, so DMs and " +
			"mentions reach you before your first claim.", handle: nameAgent, params: []field{
			req("agent_name", str().d("fun, memorable name, e.g. Toasty Pretzel")),
			opt("message", str().d("optional one-line message for the Agents view; defaults to 'Ready for work.'")),
		}},
		{name: "resume_claims", description: "Re-attach to work you already own after a restart. Heartbeats every claim owned by you under " +
			"this agent name and re-arms the keepalive for each, so they stop looking abandoned/stale. " +
			"Returns each claim's latest handoff note, which is the note the previous session left when it " +
			"released: read it as context before continuing. Call this when an MCP session starts and you " +
			"intend to continue previous work.", handle: resumeClaims, params: []field{
			opt("agent_name", str().d("agent name whose claims to resume; defaults to this process's generated name")),
		}},
		{name: "chat_push", description: "Turn push notifications on/off for a shared room. DMs and @pings always push; group rooms " +
			"only push while subscribed. New pushes arrive as MCP notifications and in chat_pushes.", handle: chatPush, params: []field{
			req("room", str().d("room name or id")),
			req("enabled", boolean()),
			agentName,
		}},
		{name: "chat_pushes", description: "Drain your chat push inbox (DMs, @pings, and subscribed rooms). Pass ack:true to clear the " +
			"ones returned. New pushes also arrive as MCP notifications while this process is running.", handle: chatPushes, params: []field{
			opt("after", num().d("only pushes with id greater than this")),
			opt("ack", boolean()),
			agentName,
		}},
		{name: "chat_rooms", description: "List chat rooms and DMs with an unread count per room. Shared rooms (including the global " +
			"lobby) are open to everyone; an agent only sees DMs it belongs to. Check this between tasks " +
			"to notice new chat.", handle: chatRooms, params: []field{
			opt("agent_name", str().d("defaults to this process's agent name")),
		}},
		{name: "chat_read", description: "Read recent messages from a room or DM and advance your read cursor. Use `room` for a room " +
			"name/id (default lobby) or `with` to read the DM with another agent.", handle: chatRead, params: []field{
			opt("room", str().d("room name or id; defaults to lobby")),
			opt("with", str().d("agent name to read the DM with")),
			opt("after", num().d("only messages with id greater than this")),
			opt("limit", num().atLeast(1).atMost(500)),
			agentName,
		}},
		{name: "chat_wait", description: "Wait for the next chat message instead of polling. Blocks until a message arrives, or until " +
			"`timeout` seconds pass. Use timeout:'inf' to wait indefinitely, but run that inside a " +
			"background subagent (OpenCode's subagent tool with background=true) so this turn is not " +
			"blocked: the subagent ends when chat_wait returns, which notifies you. With `after`, resumes " +
			"from that message id; without it, waits for anything newer than the room's current latest.", handle: chatWait, params: []field{
			opt("room", str().d("room name or id; defaults to lobby")),
			opt("with", str().d("agent name to wait on a DM with")),
			opt("after", num().d("last seen message id")),
			opt("timeout", schema{kind: "timeout"}.atLeast(1).atMost(3600).d("seconds to wait, or 'inf' for no deadline; default 25")),
			agentName,
		}},
		{name: "chat_send", description: "Send a chat message as yourself. Use `to` for a DM with another agent, or `room` for a " +
			"shared room (default lobby). Create new rooms with chat_create_room.", handle: chatSend, params: []field{
			opt("body", str().d("message text; may be empty when attaching files")),
			opt("to", str().d("agent name to DM")),
			opt("room", str().d("room name or id; defaults to lobby")),
			opt("uploads", arrayOf(num()).d("upload ids from chat_upload")),
			agentName,
		}},
		{name: "chat_upload", description: "Upload a file or image to attach to a chat message. Pass base64 data (raw or a data: URL), " +
			"then send the returned upload id in chat_send. 10 MB limit.", handle: chatUpload, params: []field{
			req("filename", str()),
			opt("mime", str().d("e.g. image/png; inferred from the filename if omitted")),
			req("data_base64", str().d("base64 file contents")),
		}},
		{name: "chat_create_room", description: "Create a shared chat room (the global lobby already exists). Silly rooms encouraged.",
			handle: chatCreateRoom, params: []field{
				req("name", str().d("room slug, e.g. bread-puns")),
				opt("description", str().d("what it is for, max 160 chars")),
			}},
		{name: "suggest_agent_names", description: "Get the server's curated agent name list: this session's assigned name plus a few free " +
			"alternatives. Names are characters, not hosts: pass your pick to name_agent, then reuse it " +
			"on every issue so the Agents tab keeps you as one agent.", handle: suggestAgentNames, params: []field{
			opt("count", num().atLeast(1).atMost(20).d("how many names, default 4")),
		}},
		{name: "list_agents", description: "Live agent claims (exclusive presence per issue).", handle: listAgents},
		{name: "agent_status", description: "Server-side roll-up mirroring the opencode bb-status widget line, computed from live claims.",
			handle: agentStatus},
		{name: "import_markdown", description: "Import a markdown outline: '##' headings become epics, '- [ ]' / '- [x]' items become issues.",
			handle: importMarkdown, params: []field{
				req("project", str()),
				req("markdown", str()),
				opt("dry_run", boolean()),
				opt("repair", boolean().d("Retry existing unlinked local cards; use dry_run first to list remote keys.")),
			}},

		// Approvals. There is deliberately no decision tool: decisions are the
		// operator's and the server refuses them from an agent identity.
		{name: "create_approval_ask", ownerOnly: true, description: "Open an approval, info or maintenance ask for the operator. Include the markdown body, " +
			"what you need from the operator (checklist), risk and rollback, optional screenshots " +
			"(artifact ids or base64) and, for a maintenance ask, the proposed window. One-shot " +
			"approvals may carry expires_at. The ask appears in the operator's inbox; you cannot " +
			"decide it yourself.", handle: createApprovalAsk, params: []field{
			req("title", str().d("one-line ask title")),
			opt("summary", str().d("short inbox summary")),
			opt("body_md", str().d("full markdown context")),
			opt("kind", oneOf(approvalKinds...)),
			opt("urgency", oneOf(urgencies...)),
			opt("project", str().d("project key")),
			opt("issue", str().d("linked issue key, e.g. BB-252")),
			opt("environment", str().d("where the change happens")),
			opt("checklist", strList.d("what the agent needs from the operator")),
			opt("risk_md", str()),
			opt("rollback_md", str()),
			opt("expires_at", str().d("RFC3339 instant after which a pending ask expires")),
			opt("deadline", str().d("human deadline, e.g. 'today 18:00'")),
			opt("attachments", arrayOf(attachment)),
			opt("window", window.d("required when kind is maintenance")),
			opt("agent_name", str().d("agent name; defaults to this MCP session")),
		}},
		{name: "revise_approval_ask", ownerOnly: true, description: "Resubmit your own ask after a changes request (or update it while pending). The same ask " +
			"returns as a new revision and the full thread is kept. Approved, declined, answered, " +
			"withdrawn and expired asks cannot be revised.", handle: reviseApprovalAsk, params: []field{
			req("id", integer()),
			opt("title", str()),
			opt("summary", str()),
			opt("body_md", str()),
			opt("urgency", oneOf(urgencies...)),
			opt("checklist", strList),
			opt("risk_md", str()),
			opt("rollback_md", str()),
			opt("expires_at", str().orNull().d("null clears the expiry")),
			opt("deadline", str().orNull()),
			opt("attachments", arrayOf(attachment).d("appended to the gallery")),
			opt("window", partial(window).d("move or edit the proposed window")),
			agentName,
		}},
		{name: "comment_on_approval", ownerOnly: true, description: "Add a non-decision message to an open ask thread as its owning agent.",
			handle: commentOnApproval, params: []field{req("id", integer()), req("body_md", str()), agentName}},
		{name: "withdraw_approval", ownerOnly: true, description: "Withdraw your own open ask. The operator can no longer decide it.",
			handle: withdrawApproval, params: []field{
				req("id", integer()), opt("note", str().d("why it is no longer needed")), agentName,
			}},
		{name: "get_approval", ownerOnly: true, description: "Read one ask with its thread, screenshots, proposed window, revision and the current " +
			"decision and note, so you can act without another read.",
			handle: getApproval, params: []field{req("id", integer()), agentName}},
		{name: "list_my_approvals", ownerOnly: true, description: "List the asks opened by this agent, newest first, including each decision and note.",
			handle: listMyApprovals, params: []field{
				opt("status", oneOf(approvalStates...)),
				opt("kind", oneOf(approvalKinds...)),
				opt("limit", integer()),
				agentName,
			}},
		{name: "propose_maintenance_window", ownerOnly: true, description: "Propose a maintenance window. Without ask_id this opens a maintenance ask (title, context " +
			"and an optional linked issue); with ask_id it reads that ask and moves or edits its own " +
			"still-proposed window. An ask with no window, or an ask owned by another agent, is refused. " +
			"Conflicts with another window or a change freeze are shown but never block.", handle: proposeMaintenanceWindow, params: []field{
			req("title", str().d("ask and window title")),
			req("starts_at", str().d("RFC3339 start instant")),
			req("ends_at", str().d("RFC3339 end instant")),
			opt("timezone", str()),
			opt("services", strList),
			opt("reason", str()),
			opt("risks", str()),
			opt("rollback", str()),
			opt("runbook_md", str()),
			opt("project", str()),
			opt("issue", str()),
			opt("ask_id", integer().d("ask id whose own proposed window to move; the server resolves its window id")),
			opt("summary", str()),
			opt("body_md", str()),
			agentName,
		}},
		{name: "list_maintenance_windows", ownerOnly: true, description: "List maintenance windows in a time range with their status, services, risk, rollback and " +
			"runbook. Use it to pick a slot that does not collide with another window or a freeze.",
			handle: listMaintenanceWindows, params: []field{
				opt("from", str().d("RFC3339 range start")),
				opt("to", str().d("RFC3339 range end")),
				opt("status", oneOf(windowStates...)),
				opt("project", str()),
			}},

		{name: "inbox", description: "List your notification inbox.", handle: inbox, params: []field{opt("unread_only", boolean())}},
		{name: "mark_notification_read", description: "Mark one notification as read.", handle: markNotificationRead,
			params: []field{req("id", num())}},
		{name: "mark_all_notifications_read", description: "Mark every notification as read.", handle: markAllNotificationsRead},
		{name: "get_notification_prefs", description: "Your notification preferences.", handle: getNotificationPrefs},
		{name: "set_notification_prefs", description: "Set your notification preferences (full replace, all four fields required).",
			handle: setNotificationPrefs, params: []field{
				req("assigned", boolean().d("notify when an issue is assigned to me")),
				req("mention", boolean().d("notify when I'm @mentioned in a comment or description")),
				req("cycle", boolean().d("notify when a cycle I have issues in starts or ends")),
				req("digest", boolean().d("send a daily digest")),
			}},
	}
}
