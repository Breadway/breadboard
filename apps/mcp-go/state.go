package main

// Process-wide state, never a process-wide identity. Every key includes the
// caller (user id, or "local" for stdio) so two users on one hosted process
// cannot collide on an agent name, session or issue.

import (
	"context"
	"crypto/rand"
	"encoding/json"
	"fmt"
	"net/http"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"time"
)

const (
	registerRefresh = time.Minute
	maxIdentities   = 2048
)

// Variables so tests can shorten them.
var (
	keepaliveEvery = time.Minute
	chatPollEvery  = 5 * time.Second
)

// scope is what one request may act as.
type scope struct {
	mode      string
	api       *api
	serverURL string
	userID    int64 // 0 in stdio mode
	// configuredAgent is the cli.toml/BREADBOARD_AGENT name; stdio only.
	configuredAgent string
	maxWait         time.Duration
	// notify delivers a logging notification; nil when the transport cannot.
	notify func(text string)
}

func (s *scope) callerKey() string {
	if s.userID == 0 {
		return "local"
	}
	return fmt.Sprintf("user:%d", s.userID)
}

type identity struct {
	name string
	// confirmed is true once the server accepted name. A name from config
	// alone is not safe to rename from: the server may have refused it.
	confirmed    bool
	alternatives []string
	registeredAt time.Time
	pending      *registration
}

type registration struct {
	done chan struct{}
	name string
	err  error
}

type keepalive struct {
	caller, key, agent string
	owner              *api
	stop               context.CancelFunc
}

type app struct {
	mu         sync.Mutex
	identities *fifo[*identity]
	keepalives map[string]*keepalive
	pollers    map[string]context.CancelFunc

	// processSession is stable for the process lifetime, so a harness that
	// sends no session metadata still has a working identity.
	processSession   string
	dedicatedSession string
	host             string
}

func newApp() *app {
	host, _ := os.Hostname()
	return &app{
		identities:       newFifo[*identity](),
		keepalives:       map[string]*keepalive{},
		pollers:          map[string]context.CancelFunc{},
		processSession:   "ses_" + uuid(),
		dedicatedSession: strings.TrimSpace(os.Getenv("BREADBOARD_SESSION_ID")),
		host:             strings.TrimSpace(host),
	}
}

func uuid() string {
	var b [16]byte
	_, _ = rand.Read(b[:])
	b[6] = b[6]&0x0f | 0x40
	b[8] = b[8]&0x3f | 0x80
	return fmt.Sprintf("%x-%x-%x-%x-%x", b[0:4], b[4:6], b[6:8], b[8:10], b[10:])
}

// stopBackgroundWork cancels every keepalive and poller.
func (a *app) stopBackgroundWork() {
	a.mu.Lock()
	defer a.mu.Unlock()
	for id, k := range a.keepalives {
		k.stop()
		delete(a.keepalives, id)
	}
	a.stopPollersLocked()
}

// --- identity --------------------------------------------------------------

// identityLocked returns the identity of this call's conversation. a.mu must
// be held.
func (a *app) identityLocked(c *call) *identity {
	key := c.sc.callerKey() + ":" + c.session
	if found, ok := a.identities.get(key); ok {
		return found
	}
	found := &identity{}
	// A configured name belongs to the process, so it only seeds the
	// process-wide stdio identity.
	if !c.perCall {
		found.name = strings.ToLower(strings.TrimSpace(c.sc.configuredAgent))
	}
	// Dropping an entry only forgets a cached name; the server still knows the
	// session's registration.
	for a.identities.len() >= maxIdentities {
		a.identities.dropOldest()
	}
	a.identities.set(key, found)
	return found
}

func (a *app) identityName(c *call) string {
	a.mu.Lock()
	defer a.mu.Unlock()
	return a.identityLocked(c).name
}

// rememberAgent mirrors the name we speak as into a small state file, which the
// chat-inject plugin reads. HTTP mode skips it: the file is host-wide and
// several users share the hosted process.
func rememberAgent(c *call, name, session string) {
	if c.sc.mode == modeHTTP {
		return
	}
	var sessionValue any
	if session != "" {
		sessionValue = session
	}
	line, err := encodeJSON(obj{
		{"name", name},
		{"session_id", sessionValue},
		{"pid", os.Getpid()},
		{"at", time.Now().UTC().Format("2006-01-02T15:04:05.000Z")},
	})
	if err != nil {
		return
	}
	// Best effort. Written through a rename so a reader never sees half a file.
	dir := filepath.Join(configHome(), "breadboard")
	if os.MkdirAll(dir, 0o755) != nil {
		return
	}
	tmp, err := os.CreateTemp(dir, ".agent-*.json")
	if err != nil {
		return
	}
	defer os.Remove(tmp.Name())
	_, writeErr := tmp.Write(append(line, '\n'))
	chmodErr := tmp.Chmod(0o644)
	if tmp.Close() == nil && writeErr == nil && chmodErr == nil {
		_ = os.Rename(tmp.Name(), filepath.Join(dir, "agent.json"))
	}
}

// ensureRegistered registers the calling session and refreshes last_seen,
// throttled per identity. Concurrent calls share one registration.
func (a *app) ensureRegistered(c *call, force bool) (string, error) {
	a.mu.Lock()
	id := a.identityLocked(c)
	if !force && id.name != "" && time.Since(id.registeredAt) < registerRefresh {
		name := id.name
		a.mu.Unlock()
		return name, nil
	}
	if p := id.pending; p != nil {
		a.mu.Unlock()
		<-p.done
		return p.name, p.err
	}
	p := &registration{done: make(chan struct{})}
	id.pending = p
	body := obj{}
	if id.name != "" {
		body = append(body, kv{"agent_name", id.name})
	}
	a.mu.Unlock()

	defer func() {
		a.mu.Lock()
		id.pending = nil
		a.mu.Unlock()
		close(p.done)
	}()

	if c.session != "" {
		body = append(body, kv{"session_id", c.session})
	}
	// Host and pid describe the machine running the client. A hosted process
	// speaks for many callers, so it reports neither.
	if c.sc.mode == modeStdio {
		if a.host != "" {
			body = append(body, kv{"host", a.host})
		}
		body = append(body, kv{"pid", os.Getpid()}, kv{"note", "opencode mcp"})
	} else {
		body = append(body, kv{"note", "hosted mcp"})
	}
	var res struct {
		AgentName    string   `json:"agent_name"`
		Alternatives []string `json:"alternatives"`
	}
	raw, err := c.sc.api.do(c.bg(), http.MethodPost, "/api/agents/register", body)
	if err == nil {
		err = json.Unmarshal(raw, &res)
	}
	if err != nil {
		p.err = err
		return "", err
	}
	a.mu.Lock()
	id.name, id.confirmed, id.alternatives, id.registeredAt = res.AgentName, true, res.Alternatives, time.Now()
	a.mu.Unlock()
	p.name = res.AgentName
	rememberAgent(c, res.AgentName, c.session)
	a.ensureChatPoller(c, res.AgentName)
	return res.AgentName, nil
}

// --- keepalives ------------------------------------------------------------

func keepaliveID(caller, key, agent string) string { return caller + ":" + key + ":" + agent }

func (a *app) startKeepalive(c *call, key, agent string) {
	a.mu.Lock()
	defer a.mu.Unlock()
	// Bound to this request's client: a hosted process must heartbeat with the
	// caller's own token, never whoever called last.
	a.startKeepaliveLocked(c.sc.callerKey(), key, agent, c.sc.api)
}

func (a *app) startKeepaliveLocked(caller, key, agent string, owner *api) {
	id := keepaliveID(caller, key, agent)
	if _, ok := a.keepalives[id]; ok {
		return
	}
	ctx, cancel := context.WithCancel(context.Background())
	k := &keepalive{caller, key, agent, owner, cancel}
	a.keepalives[id] = k
	every := keepaliveEvery
	go func() {
		t := time.NewTicker(every)
		defer t.Stop()
		for {
			select {
			case <-ctx.Done():
				return
			case <-t.C:
			}
			_, err := owner.do(ctx, http.MethodPut,
				query{}.add("agent", agent).on("/api/issues/"+seg(key)+"/claim"),
				obj{{"agent_name", agent}})
			if err == nil || ctx.Err() != nil {
				continue
			}
			// A missing claim or a revoked token stops the timer. A network
			// blip or a transient 5xx must not let the claim go stale.
			switch statusOf(err) {
			case http.StatusNotFound, http.StatusGone, http.StatusUnauthorized:
				a.mu.Lock()
				if a.keepalives[id] == k {
					delete(a.keepalives, id)
				}
				a.mu.Unlock()
				cancel()
				return
			}
			fmt.Fprintf(os.Stderr, "breadboard keepalive failed for %s/%s: %s\n",
				key, agent, redactSecrets(err.Error(), owner.token))
		}
	}()
}

func (a *app) stopKeepalive(c *call, key, agent string) {
	a.mu.Lock()
	defer a.mu.Unlock()
	id := keepaliveID(c.sc.callerKey(), key, agent)
	if k, ok := a.keepalives[id]; ok {
		k.stop()
		delete(a.keepalives, id)
	}
}

// renamed moves keepalives to the new name, since the server moved the claims,
// and stops polling the old name's inbox.
func (a *app) renamed(c *call, from, to string) {
	a.mu.Lock()
	defer a.mu.Unlock()
	caller := c.sc.callerKey()
	var moved []*keepalive
	for id, k := range a.keepalives {
		if k.caller == caller && strings.EqualFold(k.agent, from) {
			k.stop()
			delete(a.keepalives, id)
			moved = append(moved, k)
		}
	}
	for _, k := range moved {
		a.startKeepaliveLocked(caller, k.key, to, k.owner)
	}
	if stop, ok := a.pollers[caller+":"+from]; ok {
		stop()
		delete(a.pollers, caller+":"+from)
	}
}

// --- chat push -------------------------------------------------------------
//
// DMs and @pings always push; group rooms push when subscribed with chat_push.
// The server keeps the inbox; this loop turns new rows into MCP logging
// notifications so the client sees them without polling tools.

// chatPollerEnabled: the breadboard-chat plugin already injects pushes into
// OpenCode sessions, so the poller would wake the same agent twice. Any other
// harness has no injection and the poller is its delivery path.
// BREADBOARD_CHAT_POLLER overrides either way. HTTP mode never polls: a
// stateless transport cannot deliver notifications.
func chatPollerEnabled(c *call) bool {
	if c.sc.mode == modeHTTP {
		return false
	}
	switch strings.ToLower(strings.TrimSpace(os.Getenv("BREADBOARD_CHAT_POLLER"))) {
	case "0", "off", "false", "no":
		return false
	case "1", "on", "true", "yes":
		return true
	}
	if !c.fromOpencode {
		return true
	}
	_, err := os.Stat(filepath.Join(configHome(), "opencode", "plugins", "breadboard-chat"))
	return err != nil
}

func (a *app) stopPollersLocked() {
	for key, stop := range a.pollers {
		stop()
		delete(a.pollers, key)
	}
}

// ensureChatPoller starts one fallback poller per agent name. An empty name
// means this conversation's identity.
func (a *app) ensureChatPoller(c *call, explicit string) {
	enabled := chatPollerEnabled(c)
	a.mu.Lock()
	defer a.mu.Unlock()
	if !enabled {
		if c.sc.mode != modeHTTP {
			a.stopPollersLocked()
		}
		return
	}
	name := strings.TrimSpace(explicit)
	if name == "" {
		name = a.identityLocked(c).name
	}
	key := c.sc.callerKey() + ":" + name
	if _, ok := a.pollers[key]; ok || name == "" {
		return
	}
	ctx, cancel := context.WithCancel(context.Background())
	a.pollers[key] = cancel
	go pollChat(ctx, c.sc, name, chatPollEvery)
}

func pollChat(ctx context.Context, sc *scope, name string, every time.Duration) {
	t := time.NewTicker(every)
	defer t.Stop()
	var last int64
	for {
		select {
		case <-ctx.Done():
			return
		case <-t.C:
		}
		q := query{}.add("agent", name)
		if last > 0 {
			q = q.add("after", fmt.Sprint(last))
		}
		var pushes []struct {
			ID       int64  `json:"id"`
			Kind     string `json:"kind"`
			RoomName string `json:"room_name"`
			Message  struct {
				Author string `json:"author_display"`
				Body   string `json:"body"`
			} `json:"message"`
		}
		if sc.api.get(ctx, q.add("limit", "20").on("/api/chat/pushes"), &pushes) != nil {
			continue
		}
		for _, p := range pushes {
			last = max(last, p.ID)
			where := "DM"
			if p.RoomName != "" {
				where = "#" + p.RoomName
			}
			text := fmt.Sprintf("[chat %s] %s in %s: %s",
				p.Kind, p.Message.Author, where, orElse(p.Message.Body, "(attachment)"))
			fmt.Fprintln(os.Stderr, text)
			if sc.notify != nil {
				sc.notify(text)
			}
		}
	}
}
