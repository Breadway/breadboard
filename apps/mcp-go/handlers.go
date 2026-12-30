package main

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"net/http"
	"slices"
	"strconv"
	"strings"
	"time"
)

// --- argument and REST helpers --------------------------------------------

func (c *call) str(key string) string     { s, _ := c.args[key].(string); return s }
func (c *call) trimmed(key string) string { return strings.TrimSpace(c.str(key)) }
func (c *call) flag(key string) bool      { b, _ := c.args[key].(bool); return b }
func (c *call) number(key string) float64 { n, _ := c.args[key].(float64); return n }
func (c *call) has(key string) bool       { _, ok := c.args[key]; return ok }

// send performs one REST call and returns the server's JSON untouched.
func (c *call) send(method, path string, body any) (any, error) {
	raw, err := c.sc.api.do(c.bg(), method, path, body)
	if err != nil {
		return nil, err
	}
	return raw, nil
}

func (c *call) get(path string) (any, error)             { return c.send(http.MethodGet, path, nil) }
func (c *call) post(path string, body any) (any, error)  { return c.send(http.MethodPost, path, body) }
func (c *call) put(path string, body any) (any, error)   { return c.send(http.MethodPut, path, body) }
func (c *call) patch(path string, body any) (any, error) { return c.send(http.MethodPatch, path, body) }

// run performs a REST call whose response is not wanted and returns message.
func (c *call) run(method, path string, body any, message string) (any, error) {
	if _, err := c.send(method, path, body); err != nil {
		return nil, err
	}
	return message, nil
}

func (c *call) read(path string, out any) error { return c.sc.api.get(c.bg(), path, out) }

func issuePath(key string, rest ...string) string {
	return "/api/issues/" + seg(key) + strings.Join(rest, "")
}

func idPath(collection string, id float64, rest ...string) string {
	return collection + "/" + formatNumber(id) + strings.Join(rest, "")
}

// sessionValue appends this call's session id when there is one.
func (c *call) withSession(o obj) obj {
	if c.session != "" {
		o = o.set("session_id", c.session)
	}
	return o
}

func (c *call) name() string { return c.app.identityName(c) }

// speaker is the agent name to speak as: explicit, else this conversation's.
func (c *call) speaker(explicit string) (string, error) {
	name := orElse(strings.TrimSpace(explicit), c.name())
	if name == "" {
		return "", errors.New("no agent name yet: claim an issue or pass agent_name")
	}
	rememberAgent(c, name, c.session)
	return name, nil
}

// --- id resolution ---------------------------------------------------------

func parseID(s string) (int64, bool) {
	s = strings.TrimSpace(s)
	if s == "" {
		return 0, true
	}
	n, err := strconv.ParseInt(s, 10, 64)
	return n, err == nil
}

// lookup resolves "number or name" against a listing. ok is false when the
// argument is empty.
func (c *call) lookup(value, path, field, missing string) (id int64, ok bool, err error) {
	if value == "" {
		return 0, false, nil
	}
	if n, isID := parseID(value); isID {
		return n, true, nil
	}
	var rows []map[string]any
	if err := c.read(path, &rows); err != nil {
		return 0, false, err
	}
	for _, row := range rows {
		if s, _ := row[field].(string); strings.EqualFold(s, value) {
			n, _ := row["id"].(float64)
			return int64(n), true, nil
		}
	}
	return 0, false, fmt.Errorf("%s %s", missing, value)
}

func (c *call) epicID(v string) (int64, bool, error) {
	return c.lookup(v, "/api/epics", "key", "no epic with key")
}

func (c *call) cycleID(v string) (int64, bool, error) {
	return c.lookup(v, "/api/cycles", "name", "no cycle named")
}

func (c *call) requiredEpic() (int64, error) {
	id, ok, err := c.epicID(c.str("epic"))
	if err == nil && !ok {
		err = errors.New("epic key or id is required")
	}
	return id, err
}

func (c *call) requiredCycle() (int64, error) {
	id, ok, err := c.cycleID(c.str("cycle"))
	if err == nil && !ok {
		err = errors.New("cycle name or id is required")
	}
	return id, err
}

func (c *call) projectID(v string) (int64, error) {
	if n, isID := parseID(v); isID {
		return n, nil
	}
	id, _, err := c.lookup(v, "/api/projects", "key", "no project with key")
	return id, err
}

func (c *call) issueID(v string) (int64, error) {
	if n, isID := parseID(v); isID {
		return n, nil
	}
	var issue struct {
		ID int64 `json:"id"`
	}
	err := c.read(issuePath(v), &issue)
	return issue.ID, err
}

// filter builds the shared part of an issue filter.
func (c *call) filter(keys ...string) (issueFilter, error) {
	f := issueFilter{}
	for _, k := range keys {
		if v, ok := c.args[k]; ok {
			f[k] = v
		}
	}
	if id, ok, err := c.cycleID(c.str("cycle")); err != nil {
		return nil, err
	} else if ok {
		f["cycle_id"] = float64(id)
	}
	if id, ok, err := c.epicID(c.str("epic")); err != nil {
		return nil, err
	} else if ok {
		f["epic_id"] = float64(id)
	}
	return f, nil
}

// --- issues ----------------------------------------------------------------

func whoami(c *call) (any, error) {
	user, err := c.get("/api/me")
	if err != nil {
		return nil, err
	}
	return obj{{"server", c.sc.serverURL}, {"user", user}}, nil
}

func listIssues(c *call) (any, error) {
	f, err := c.filter("project", "status", "mine", "assignee_id", "limit", "offset")
	if err != nil {
		return nil, err
	}
	// With no explicit limit, return the whole set by paging, so a caller
	// that enumerates the board is not silently cut off at one page.
	if c.has("limit") {
		return c.sc.api.listIssues(c.bg(), f)
	}
	return c.sc.api.listAllIssues(c.bg(), f)
}

func getIssue(c *call) (any, error) { return c.get(issuePath(c.str("key"))) }

func board(c *call) (any, error) {
	f, err := c.filter("project", "assignee_id")
	if err != nil {
		return nil, err
	}
	raw, err := c.sc.api.listAllIssues(c.bg(), f)
	if err != nil {
		return nil, err
	}
	columns := map[string][]string{}
	for _, item := range raw {
		var issue struct{ Key, Title, Status string }
		if err := json.Unmarshal(item, &issue); err != nil {
			return nil, err
		}
		columns[issue.Status] = append(columns[issue.Status], issue.Key+"  "+issue.Title)
	}
	out := []obj{}
	for _, s := range statuses {
		titles := columns[s]
		if titles == nil {
			titles = []string{}
		}
		out = append(out, obj{{"status", s}, {"count", len(titles)}, {"issues", titles}})
	}
	return out, nil
}

func createIssue(c *call) (any, error) {
	body := pick(c.args, "title", "project", "body", "priority", "estimate", "labels")
	if id, ok, err := c.epicID(c.str("epic")); err != nil {
		return nil, err
	} else if ok {
		body = append(body, kv{"epic_id", id})
	}
	if id, ok, err := c.cycleID(c.str("cycle")); err != nil {
		return nil, err
	} else if ok {
		body = append(body, kv{"cycle_id", id})
	}
	return c.post("/api/issues", body)
}

type issueLink struct {
	kind   string
	target int64
	raw    any
}

func (c *call) linkArgs(key string) ([]issueLink, error) {
	items, _ := c.args[key].([]any)
	out := make([]issueLink, 0, len(items))
	for _, item := range items {
		m, _ := item.(map[string]any)
		kind, _ := m["kind"].(string)
		target, _ := m["target"].(string)
		id, err := c.issueID(target)
		if err != nil {
			return nil, err
		}
		out = append(out, issueLink{kind, id, obj{{"kind", kind}, {"target_id", id}}})
	}
	return out, nil
}

// mergeLinks: a patch replaces an issue's entire link set (which also holds
// sync-managed closes/closed-by links), so changing one manual link means
// writing the whole set back.
func (c *call) mergeLinks(key string) ([]any, error) {
	var current struct {
		Links []json.RawMessage `json:"links"`
	}
	if err := c.read(issuePath(key), &current); err != nil {
		return nil, err
	}
	links := []issueLink{}
	for _, raw := range current.Links {
		var l struct {
			Kind   string `json:"kind"`
			Target int64  `json:"target_id"`
		}
		if err := json.Unmarshal(raw, &l); err != nil {
			return nil, err
		}
		links = append(links, issueLink{l.Kind, l.Target, raw})
	}
	same := func(a issueLink) func(issueLink) bool {
		return func(b issueLink) bool { return a.kind == b.kind && a.target == b.target }
	}
	remove, err := c.linkArgs("remove_links")
	if err != nil {
		return nil, err
	}
	links = slices.DeleteFunc(links, func(l issueLink) bool { return slices.ContainsFunc(remove, same(l)) })
	add, err := c.linkArgs("add_links")
	if err != nil {
		return nil, err
	}
	for _, l := range add {
		if !slices.ContainsFunc(links, same(l)) {
			links = append(links, l)
		}
	}
	out := []any{}
	for _, l := range links {
		out = append(out, l.raw)
	}
	return out, nil
}

func updateIssue(c *call) (any, error) {
	key := c.str("key")
	patch := pick(c.args, "status", "priority", "title", "body", "estimate", "labels")
	for _, ref := range []struct {
		arg, field string
		resolve    func(string) (int64, bool, error)
	}{{"epic", "epic_id", c.epicID}, {"cycle", "cycle_id", c.cycleID}} {
		value, present := c.args[ref.arg]
		if !present {
			continue
		}
		if value == nil {
			patch = patch.set(ref.field, nil)
			continue
		}
		id, ok, err := ref.resolve(c.str(ref.arg))
		if err != nil {
			return nil, err
		}
		if ok {
			patch = patch.set(ref.field, id)
		}
	}
	if c.flag("assign_to_me") {
		var me struct {
			ID int64 `json:"id"`
		}
		if err := c.read("/api/me", &me); err != nil {
			return nil, err
		}
		patch = patch.set("assignee_id", me.ID)
	}
	if c.flag("unassign") {
		patch = patch.set("assignee_id", nil)
	}
	if c.has("add_links") || c.has("remove_links") {
		links, err := c.mergeLinks(key)
		if err != nil {
			return nil, err
		}
		patch = patch.set("links", links)
	}
	return c.patch(issuePath(key), patch)
}

func moveIssue(c *call) (any, error) {
	return c.patch(issuePath(c.str("key")), pick(c.args, "status"))
}

func deleteIssue(c *call) (any, error) {
	key := c.str("key")
	return c.run(http.MethodDelete, issuePath(key), nil, "deleted "+key)
}

func moveIssueProject(c *call) (any, error) {
	return c.put(issuePath(c.str("key"), "/project"), obj{{"project", strings.ToUpper(c.str("project"))}})
}

func comment(c *call) (any, error) {
	return c.post(issuePath(c.str("key"), "/comments"), pick(c.args, "body"))
}

func activity(c *call) (any, error)      { return c.get(issuePath(c.str("key"), "/activity")) }
func listArtifacts(c *call) (any, error) { return c.get(issuePath(c.str("key"), "/artifacts")) }

func attachArtifact(c *call) (any, error) {
	name, err := c.speaker(c.str("agent_name"))
	if err != nil {
		return nil, err
	}
	body := pick(c.args, "kind", "filename", "data_base64", "mime", "comment_id", "review_ref")
	body = c.withSession(append(body, kv{"agent_name", name}))
	return c.post(issuePath(c.str("key"), "/artifacts/base64"), body)
}

func recordCommit(c *call) (any, error) {
	body := pick(c.args, "repo", "issue", "note", "model", "provider", "patch_id", "tree_sha")
	sha := c.trimmed("sha")
	if workdir := c.str("workdir"); workdir != "" {
		// A hosted caller is not on this machine: running git against an
		// arbitrary path would read this server's filesystem for them.
		if c.sc.mode == modeHTTP {
			return nil, errors.New("workdir is local-only and is not available on a hosted MCP; pass sha (and tree_sha/patch_id if you have them)")
		}
		meta, err := resolveCommitMetadata(workdir, sha)
		if err != nil {
			return nil, err
		}
		sha = meta.sha
		if c.str("tree_sha") == "" {
			body = body.set("tree_sha", meta.treeSHA)
		}
		if c.str("patch_id") == "" {
			body = body.set("patch_id", meta.patchID)
		}
	}
	name := c.name()
	if name == "" {
		return nil, errors.New("agent is not registered yet; call name_agent or retry")
	}
	body = c.withSession(append(body, kv{"sha", sha}, kv{"agent_name", name}))
	return c.post("/api/commits", body)
}

// --- projects, epics, cycles, repos ----------------------------------------

func listProjects(c *call) (any, error) { return c.get("/api/projects") }
func listEpics(c *call) (any, error)    { return c.get("/api/epics") }
func listCycles(c *call) (any, error)   { return c.get("/api/cycles") }
func listRepos(c *call) (any, error)    { return c.get("/api/repos") }

func getEpic(c *call) (any, error) {
	id, err := c.requiredEpic()
	if err != nil {
		return nil, err
	}
	raw, err := c.sc.api.do(c.bg(), http.MethodGet, idPath("/api/epics", float64(id)), nil)
	if err != nil {
		return nil, err
	}
	issues, err := c.sc.api.listAllIssues(c.bg(), issueFilter{"epic_id": float64(id)})
	if err != nil {
		return nil, err
	}
	return objectOf(raw).set("issues", issues), nil
}

func createEpic(c *call) (any, error) {
	body := pick(c.args, "title", "description")
	body = append(body, kv{"key", strings.ToUpper(c.str("key"))})
	if c.has("project") {
		id, err := c.projectID(c.str("project"))
		if err != nil {
			return nil, err
		}
		body = append(body, kv{"project_id", id})
	}
	return c.post("/api/epics", body)
}

func updateEpic(c *call) (any, error) {
	id, err := c.requiredEpic()
	if err != nil {
		return nil, err
	}
	return c.patch(idPath("/api/epics", float64(id)), pick(c.args, "title", "description", "archived"))
}

func deleteEpic(c *call) (any, error) {
	id, err := c.requiredEpic()
	if err != nil {
		return nil, err
	}
	return c.run(http.MethodDelete, idPath("/api/epics", float64(id)), nil,
		fmt.Sprintf("deleted epic %s; child issues were kept and unlinked", c.str("epic")))
}

func createCycle(c *call) (any, error) {
	return c.post("/api/cycles", pick(c.args, "name", "starts_on", "ends_on", "project_ids"))
}

func updateCycleProjects(c *call) (any, error) {
	id, err := c.requiredCycle()
	if err != nil {
		return nil, err
	}
	return c.patch(idPath("/api/cycles", float64(id)), pick(c.args, "project_ids"))
}

func cycleAction(action string) handler {
	return func(c *call) (any, error) {
		id, err := c.requiredCycle()
		if err != nil {
			return nil, err
		}
		return c.post(idPath("/api/cycles", float64(id), "/", action), nil)
	}
}

func createProject(c *call) (any, error) {
	body := pick(c.args, "name", "forgejo_repo")
	return c.post("/api/projects", append(body, kv{"key", strings.ToUpper(c.str("key"))}))
}

func updateProject(c *call) (any, error) {
	id, err := c.projectID(c.str("project"))
	if err != nil {
		return nil, err
	}
	return c.patch(idPath("/api/projects", float64(id)), pick(c.args, "name", "archived", "forgejo_repo"))
}

func addRepo(c *call) (any, error) {
	body := pick(c.args, "repo", "name")
	return c.post("/api/repos", append(body, kv{"key", strings.ToUpper(c.str("key"))}, kv{"provider", "forgejo"}))
}

func removeRepo(c *call) (any, error) {
	repo := c.str("repo")
	parts := strings.Split(repo, "/")
	for i := range parts {
		parts[i] = seg(parts[i])
	}
	return c.run(http.MethodDelete, "/api/repos/"+strings.Join(parts, "/")+"?provider=forgejo", nil, "disabled "+repo)
}

func reconcile(c *call) (any, error) {
	return c.run(http.MethodPost, "/api/sync/reconcile", nil, "reconcile queued")
}

// --- claims and agents -----------------------------------------------------

type claimRow struct {
	Key       string `json:"key"`
	Mode      string `json:"mode"`
	AgentName string `json:"agent_name"`
	ClaimedBy int64  `json:"claimed_by"`
}

// ownClaims lists claims owned by the signed-in user under this agent name.
func (c *call) ownClaims(agent string) ([]claimRow, error) {
	var me struct {
		ID int64 `json:"id"`
	}
	if err := c.read("/api/me", &me); err != nil {
		return nil, err
	}
	var claims []claimRow
	if err := c.read("/api/agents", &claims); err != nil {
		return nil, err
	}
	name := strings.ToLower(strings.TrimSpace(agent))
	return slices.DeleteFunc(claims, func(r claimRow) bool {
		return r.ClaimedBy != me.ID || strings.ToLower(r.AgentName) != name
	}), nil
}

// heartbeatWithRetry retries transient failures with backoff: a resume burst
// contends on the server's single SQLite writer (BB-122). Definitive answers
// (404 gone, 409 mismatch) fail fast.
func (c *call) heartbeatWithRetry(key, name string) (json.RawMessage, error) {
	delays := []time.Duration{200 * time.Millisecond, 600 * time.Millisecond, 1500 * time.Millisecond}
	path := query{}.add("agent", name).on(issuePath(key, "/claim"))
	body := c.withSession(obj{{"agent_name", name}})
	for attempt := 0; ; attempt++ {
		raw, err := c.sc.api.do(c.bg(), http.MethodPut, path, body)
		if err == nil {
			return raw, nil
		}
		status := statusOf(err)
		if (status != 0 && status != 429 && status < 500) || attempt >= len(delays) {
			return nil, err
		}
		time.Sleep(delays[attempt])
	}
}

// lastHandoff is the issue's latest handoff note, or null.
func (c *call) lastHandoff(key string) json.RawMessage {
	var issue struct {
		LastHandoff json.RawMessage `json:"last_handoff"`
	}
	if c.read(issuePath(key), &issue) != nil {
		return nil
	}
	return issue.LastHandoff
}

// holdClaim arms the keepalive and poller for a claim the server returned.
func (c *call) holdClaim(key string, raw json.RawMessage) (obj, error) {
	var row claimRow
	if err := json.Unmarshal(raw, &row); err != nil {
		return nil, fmt.Errorf("unexpected claim response: %w", err)
	}
	c.app.startKeepalive(c, key, row.AgentName)
	c.app.ensureChatPoller(c, row.AgentName)
	return objectOf(raw), nil
}

func claimIssue(c *call) (any, error) {
	key := c.str("key")
	name := orElse(c.trimmed("agent_name"), c.name())
	if name == "" {
		return nil, errors.New("agent is not registered yet; call name_agent or retry")
	}
	mode := orElse(c.str("mode"), "exclusive")
	body := pick(c.args, "mode", "message", "state", "note", "branch", "worktree", "repo", "pr_url", "pr_number", "head_sha")
	body = append(body, kv{"agent_name", name})
	// Bind the claim to the conversation that made the call.
	if session := orElse(c.trimmed("session_id"), c.session); session != "" {
		body = append(body, kv{"session_id", session})
	}

	raw, err := c.sc.api.do(c.bg(), http.MethodPost, issuePath(key, "/claim"), body)
	if err == nil {
		claim, err := c.holdClaim(key, raw)
		if err != nil {
			return nil, err
		}
		return claim.set("last_handoff", c.lastHandoff(key)), nil
	}
	if statusOf(err) != http.StatusConflict {
		return nil, err
	}
	// Re-claiming your own claim after a restart is not a conflict. Only the
	// same mode resumes: an intent blocked by someone else's exclusive claim
	// must still report the conflict.
	mine, listErr := c.ownClaims(name)
	if listErr != nil {
		return nil, listErr
	}
	if !slices.ContainsFunc(mine, func(r claimRow) bool {
		return strings.EqualFold(r.Key, key) && r.Mode == mode
	}) {
		return nil, err
	}
	raw, err = c.heartbeatWithRetry(key, name)
	if err != nil {
		return nil, err
	}
	claim, err := c.holdClaim(key, raw)
	if err != nil {
		return nil, err
	}
	return claim.set("resumed", true).set("last_handoff", c.lastHandoff(key)), nil
}

func updateClaim(c *call) (any, error) {
	body := pick(c.args, "agent_name", "state", "message", "note", "branch", "worktree", "repo", "pr_url", "pr_number", "head_sha")
	// An absent session_id means this conversation; an explicit null clears it.
	if value, present := c.args["session_id"]; present && value == nil {
		body = append(body, kv{"session_id", nil})
	} else if session := orElse(c.trimmed("session_id"), c.session); session != "" {
		body = append(body, kv{"session_id", session})
	}
	return c.put(issuePath(c.str("key"), "/claim"), body)
}

func dispatchIssue(c *call) (any, error) {
	body := pick(c.args, "agent_name")
	if from := orElse(c.trimmed("from_agent_name"), c.name()); from != "" {
		body = append(body, kv{"from_agent_name", from})
	}
	if note := c.str("note"); note != "" {
		body = append(body, kv{"note", note})
	}
	return c.post(issuePath(c.str("key"), "/dispatch"), body)
}

func clearDispatch(c *call) (any, error) {
	body := obj{}
	if from := orElse(c.trimmed("from_agent_name"), c.name()); from != "" {
		body = append(body, kv{"from_agent_name", from})
	}
	return c.post(issuePath(c.str("key"), "/dispatch/clear"), body)
}

func listAgentDispatches(c *call) (any, error) {
	name := orElse(c.trimmed("agent_name"), c.name())
	if name == "" {
		return nil, errors.New("no agent name yet: pass agent_name or call name_agent first")
	}
	return c.get("/api/agents/" + seg(name) + "/dispatches")
}

func releaseClaim(c *call) (any, error) {
	key := c.str("key")
	who := orElse(c.trimmed("agent_name"), c.name())
	if who == "" {
		return nil, errors.New("no agent name yet: pass agent_name or claim the issue first")
	}
	q := query{}.add("agent", who)
	if c.has("note") {
		q = q.add("note", c.str("note"))
	}
	if c.flag("no_note") {
		q = q.add("no_note", "true")
	}
	if _, err := c.send(http.MethodDelete, q.on(issuePath(key, "/claim")), nil); err != nil {
		return nil, err
	}
	c.app.stopKeepalive(c, key, who)
	return "released " + key, nil
}

func (c *call) postAgentMessage(name, message string) (any, error) {
	return c.put("/api/agents/message", obj{{"agent_name", name}, {"message", message}})
}

func setAgentMessage(c *call) (any, error) {
	name := orElse(c.trimmed("agent_name"), c.name())
	if name == "" {
		return nil, errors.New("no agent name yet: pass agent_name or call claim_issue first")
	}
	c.app.ensureChatPoller(c, name)
	return c.postAgentMessage(name, c.str("message"))
}

func nameAgent(c *call) (any, error) {
	name := strings.ToLower(c.trimmed("agent_name"))
	if name == "" {
		return nil, errors.New("agent_name is required")
	}
	line := orElse(c.trimmed("message"), "Ready for work.")

	a := c.app
	a.mu.Lock()
	id := a.identityLocked(c)
	previous, confirmed := id.name, id.confirmed
	a.mu.Unlock()

	renamed := false
	err := func() error {
		// Only rename from a name the server has accepted. One that came from
		// config but failed registration may belong to another live session.
		if confirmed && previous != "" && previous != name {
			// The session id lets the server refuse when the name has been
			// reclaimed by another session (BB-187).
			body := c.withSession(obj{{"new_name", name}})
			if _, err := c.post("/api/agents/"+seg(previous)+"/rename", body); err != nil {
				return err
			}
			renamed = true
			a.renamed(c, previous, name)
		}
		a.mu.Lock()
		id.name, id.registeredAt = name, time.Time{}
		a.mu.Unlock()
		_, err := a.ensureRegistered(c, true)
		return err
	}()
	if err != nil {
		// A refused registration must not strand this conversation on a name
		// another session owns. After a rename the server has already moved us.
		a.mu.Lock()
		if !renamed {
			id.name, id.confirmed = previous, confirmed
		}
		id.registeredAt = time.Time{}
		alternatives := id.alternatives
		a.mu.Unlock()
		return nil, explainRegistrationError(err, alternatives)
	}
	a.ensureChatPoller(c, name)
	return c.postAgentMessage(name, line)
}

// explainRegistrationError adds free alternatives to a name collision.
func explainRegistrationError(err error, fallback []string) error {
	var e *apiError
	if !errors.As(err, &e) || e.status != http.StatusConflict {
		return err
	}
	alternatives := e.alternatives
	if alternatives == nil {
		alternatives = fallback
	}
	if len(alternatives) == 0 {
		return errors.New(e.message)
	}
	return fmt.Errorf("%s Try: %s", e.message, strings.Join(alternatives, ", "))
}

func resumeClaims(c *call) (any, error) {
	name := orElse(c.trimmed("agent_name"), c.name())
	if name == "" {
		return nil, errors.New("no agent name yet: pass agent_name or call claim_issue first")
	}
	mine, err := c.ownClaims(name)
	if err != nil {
		return nil, err
	}
	if len(mine) == 0 {
		return "no claims found for " + name, nil
	}
	resumed, failed := []obj{}, []string{}
	for _, claim := range mine {
		if _, err := c.heartbeatWithRetry(claim.Key, name); err != nil {
			failed = append(failed, claim.Key)
			continue
		}
		c.app.startKeepalive(c, claim.Key, name)
		resumed = append(resumed, obj{{"key", claim.Key}, {"last_handoff", c.lastHandoff(claim.Key)}})
	}
	out := obj{{"agent_name", name}, {"resumed", resumed}}
	if len(failed) > 0 {
		out = append(out, kv{"failed", failed})
	}
	return out, nil
}

func suggestAgentNames(c *call) (any, error) {
	c.app.mu.Lock()
	id := c.app.identityLocked(c)
	all := append([]string{id.name}, id.alternatives...)
	c.app.mu.Unlock()
	count := 4
	if c.has("count") {
		count = int(c.number("count"))
	}
	names := []string{}
	for _, n := range all {
		if n != "" && len(names) < count && !slices.Contains(names, n) {
			names = append(names, n)
		}
	}
	return names, nil
}

func listAgents(c *call) (any, error)  { return c.get("/api/agents") }
func agentStatus(c *call) (any, error) { return c.get("/api/agents/status") }

func importMarkdown(c *call) (any, error) {
	return c.post("/api/import", pick(c.args, "project", "markdown", "dry_run", "repair"))
}

// --- chat ------------------------------------------------------------------

type chatRoom struct {
	ID          int64  `json:"id"`
	Name        string `json:"name"`
	LastMessage *struct {
		ID int64 `json:"id"`
	} `json:"last_message"`
}

func (c *call) rooms(name string) ([]chatRoom, error) {
	var rooms []chatRoom
	err := c.read(query{}.add("agent", name).on("/api/chat/rooms"), &rooms)
	return rooms, err
}

// chatRoomID resolves a room name or id, or the DM with another agent.
func (c *call) chatRoomID(name string) (int64, error) {
	if peer := c.str("with"); peer != "" {
		var room chatRoom
		body := c.withSession(obj{{"with", peer}, {"agent_name", name}})
		raw, err := c.sc.api.do(c.bg(), http.MethodPost, "/api/chat/dm", body)
		if err == nil {
			err = json.Unmarshal(raw, &room)
		}
		return room.ID, err
	}
	rooms, err := c.rooms(name)
	if err != nil {
		return 0, err
	}
	want := orElse(c.trimmed("room"), "lobby")
	for _, r := range rooms {
		if strconv.FormatInt(r.ID, 10) == want || r.Name == want {
			return r.ID, nil
		}
	}
	return 0, fmt.Errorf("no room %s", want)
}

func messagesPath(room int64, name string, after, limit float64) string {
	q := query{}.add("agent", name)
	if after != 0 {
		q = q.add("after", formatNumber(after))
	}
	if limit != 0 {
		q = q.add("limit", formatNumber(limit))
	}
	return q.on(fmt.Sprintf("/api/chat/rooms/%d/messages", room))
}

func chatPush(c *call) (any, error) {
	name, err := c.speaker(c.str("agent_name"))
	if err != nil {
		return nil, err
	}
	c.app.ensureChatPoller(c, name)
	body := append(pick(c.args, "room", "enabled"), kv{"agent_name", name})
	state := "push off"
	if c.flag("enabled") {
		state = "push on"
	}
	return c.run(http.MethodPut, "/api/chat/push-subs", body, state+" for "+c.str("room"))
}

func chatPushes(c *call) (any, error) {
	name, err := c.speaker(c.str("agent_name"))
	if err != nil {
		return nil, err
	}
	c.app.ensureChatPoller(c, name)
	q := query{}.add("agent", name)
	if after := c.number("after"); after != 0 {
		q = q.add("after", formatNumber(after))
	}
	var pushes []json.RawMessage
	if err := c.read(q.add("limit", "100").on("/api/chat/pushes"), &pushes); err != nil {
		return nil, err
	}
	if c.flag("ack") && len(pushes) > 0 {
		var last struct {
			ID int64 `json:"id"`
		}
		if err := json.Unmarshal(pushes[len(pushes)-1], &last); err != nil {
			return nil, err
		}
		if _, err := c.post("/api/chat/pushes/ack", obj{{"up_to", last.ID}, {"agent_name", name}}); err != nil {
			return nil, err
		}
	}
	return obj{{"pushes", pushes}}, nil
}

func chatRooms(c *call) (any, error) {
	name, err := c.speaker(c.str("agent_name"))
	if err != nil {
		return nil, err
	}
	c.app.ensureChatPoller(c, name)
	return c.get(query{}.add("agent", name).on("/api/chat/rooms"))
}

func chatRead(c *call) (any, error) {
	name, err := c.speaker(c.str("agent_name"))
	if err != nil {
		return nil, err
	}
	c.app.ensureChatPoller(c, name)
	room, err := c.chatRoomID(name)
	if err != nil {
		return nil, err
	}
	messages, err := c.get(messagesPath(room, name, c.number("after"), c.number("limit")))
	if err != nil {
		return nil, err
	}
	return obj{{"room_id", room}, {"messages", messages}}, nil
}

var chatWaitPoll = time.Second

func chatWait(c *call) (any, error) {
	name, err := c.speaker(c.str("agent_name"))
	if err != nil {
		return nil, err
	}
	room, err := c.chatRoomID(name)
	if err != nil {
		return nil, err
	}

	infinite := c.args["timeout"] == "inf"
	wait := 25 * time.Second
	if c.has("timeout") {
		wait = time.Duration(c.number("timeout") * float64(time.Second))
	}
	// A hosted caller holds a concurrency slot while it waits, so a long or
	// infinite poll is capped there and the client re-issues it.
	if c.sc.mode == modeHTTP && (infinite || wait > c.sc.maxWait) {
		infinite, wait = false, c.sc.maxWait
	}
	deadline := time.Now().Add(wait)

	seen := c.number("after")
	if !c.has("after") {
		rooms, err := c.rooms(name)
		if err != nil {
			return nil, err
		}
		for _, r := range rooms {
			if r.ID == room && r.LastMessage != nil {
				seen = float64(r.LastMessage.ID)
			}
		}
	}

	result := func(messages any, extra kv) obj {
		return obj{{"room_id", room}, {"messages", messages}, extra}
	}
	for {
		// The call context ends when the client cancels or disconnects.
		var messages []json.RawMessage
		err := c.sc.api.get(c.ctx, messagesPath(room, name, seen, 100), &messages)
		if errors.Is(c.ctx.Err(), context.Canceled) {
			return result([]any{}, kv{"aborted", true}), nil
		}
		if err != nil {
			return nil, err
		}
		if len(messages) > 0 {
			return result(messages, kv{"timed_out", false}), nil
		}
		if !infinite && !time.Now().Before(deadline) {
			return result([]any{}, kv{"timed_out", true}), nil
		}
		select {
		case <-c.ctx.Done():
			return result([]any{}, kv{"aborted", true}), nil
		case <-time.After(chatWaitPoll):
		}
	}
}

func chatSend(c *call) (any, error) {
	uploads, _ := c.args["uploads"].([]any)
	if c.trimmed("body") == "" && len(uploads) == 0 {
		return nil, errors.New("message needs text or at least one upload")
	}
	c.app.ensureChatPoller(c, c.trimmed("agent_name"))
	name, err := c.speaker(c.str("agent_name"))
	if err != nil {
		return nil, err
	}
	body := pick(c.args, "to", "room", "uploads")
	body = append(body, kv{"body", c.str("body")}, kv{"agent_name", name})
	return c.post("/api/chat/messages", c.withSession(body))
}

func chatUpload(c *call) (any, error) {
	return c.post("/api/chat/uploads/base64", pick(c.args, "filename", "mime", "data_base64"))
}

func chatCreateRoom(c *call) (any, error) {
	return c.post("/api/chat/rooms", pick(c.args, "name", "description"))
}

// --- approvals and maintenance ---------------------------------------------

// ownedBody is the call's arguments, minus routing ones, signed with the
// speaking agent and session.
func (c *call) ownedBody(keys ...string) (obj, error) {
	name, err := c.speaker(c.str("agent_name"))
	if err != nil {
		return nil, err
	}
	return c.withSession(append(pick(c.args, keys...), kv{"agent_name", name})), nil
}

func (c *call) postOwned(path string, keys ...string) (any, error) {
	body, err := c.ownedBody(keys...)
	if err != nil {
		return nil, err
	}
	return c.post(path, body)
}

func createApprovalAsk(c *call) (any, error) {
	return c.postOwned("/api/approvals", "title", "summary", "body_md", "kind", "urgency", "project", "issue",
		"environment", "checklist", "risk_md", "rollback_md", "expires_at", "deadline", "attachments", "window")
}

func reviseApprovalAsk(c *call) (any, error) {
	return c.postOwned(idPath("/api/approvals", c.number("id"), "/revisions"), "title", "summary", "body_md",
		"urgency", "checklist", "risk_md", "rollback_md", "expires_at", "deadline", "attachments", "window")
}

func commentOnApproval(c *call) (any, error) {
	return c.postOwned(idPath("/api/approvals", c.number("id"), "/comments"), "body_md")
}

func withdrawApproval(c *call) (any, error) {
	return c.postOwned(idPath("/api/approvals", c.number("id"), "/withdraw"), "note")
}

func getApproval(c *call) (any, error) {
	name, err := c.speaker(c.str("agent_name"))
	if err != nil {
		return nil, err
	}
	return c.get(query{}.add("agent", name).on(idPath("/api/approvals", c.number("id"))))
}

// listQuery adds the named arguments that are present and non-empty.
func (c *call) listQuery(q query, keys ...string) query {
	for _, k := range keys {
		if v, ok := c.args[k]; ok && v != "" {
			q = q.add(k, queryValue(v))
		}
	}
	return q
}

func listMyApprovals(c *call) (any, error) {
	name, err := c.speaker(c.str("agent_name"))
	if err != nil {
		return nil, err
	}
	return c.get(c.listQuery(query{}.add("agent", name), "status", "kind", "limit").on("/api/approvals"))
}

// sameAgent matches with spaces or hyphens, the same rule the server uses.
func sameAgent(a, b string) bool {
	norm := func(s string) string {
		return strings.ReplaceAll(strings.ToLower(strings.TrimSpace(s)), " ", "-")
	}
	return norm(a) == norm(b)
}

var windowFields = []string{"title", "starts_at", "ends_at", "timezone", "services", "reason", "risks", "rollback", "runbook_md"}

func proposeMaintenanceWindow(c *call) (any, error) {
	name, err := c.speaker(c.str("agent_name"))
	if err != nil {
		return nil, err
	}
	if askID := c.number("ask_id"); askID != 0 {
		var ask struct {
			AgentName string `json:"agent_name"`
			Window    *struct {
				ID int64 `json:"id"`
			} `json:"window"`
		}
		if err := c.read(query{}.add("agent", name).on(idPath("/api/approvals", askID)), &ask); err != nil {
			return nil, err
		}
		if ask.Window == nil {
			return nil, fmt.Errorf("ask %s has no proposed maintenance window; open one with propose_maintenance_window", formatNumber(askID))
		}
		if !sameAgent(ask.AgentName, name) {
			return nil, fmt.Errorf("ask %s belongs to %s; you can only move your own proposed window", formatNumber(askID), ask.AgentName)
		}
		body := c.withSession(append(pick(c.args, windowFields...), kv{"agent_name", name}))
		return c.patch(fmt.Sprintf("/api/maintenance/windows/%d", ask.Window.ID), body)
	}
	body := pick(c.args, "title", "summary", "body_md", "project", "issue")
	body = append(body, kv{"agent_name", name}, kv{"kind", "maintenance"}, kv{"window", pick(c.args, windowFields...)})
	return c.post("/api/approvals", c.withSession(body))
}

func listMaintenanceWindows(c *call) (any, error) {
	return c.get(c.listQuery(query{}, "from", "to", "status", "project").on("/api/maintenance/windows"))
}

// --- notifications ---------------------------------------------------------

func inbox(c *call) (any, error) {
	path := "/api/notifications"
	if c.flag("unread_only") {
		path += "?unread=true"
	}
	return c.get(path)
}

func markNotificationRead(c *call) (any, error) {
	return c.run(http.MethodPost, idPath("/api/notifications", c.number("id"), "/read"), nil, "marked read")
}

func markAllNotificationsRead(c *call) (any, error) {
	return c.run(http.MethodPost, "/api/notifications/read-all", nil, "all marked read")
}

func getNotificationPrefs(c *call) (any, error) { return c.get("/api/notifications/prefs") }

func setNotificationPrefs(c *call) (any, error) {
	return c.put("/api/notifications/prefs", pick(c.args, "assigned", "mention", "cycle", "digest"))
}
