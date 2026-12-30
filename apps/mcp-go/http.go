package main

// Stateless Streamable HTTP. One process serves several users, so it holds no
// caller identity: every request presents its own bearer token and gets its own
// API client.
//
// Abuse controls, in the order they apply:
//  1. global and per-source auth-attempt buckets in front of token validation,
//     so rotating bogus tokens cannot amplify /api/me calls,
//  2. per-user request bucket after a token resolves,
//  3. request body cap, global and per-user concurrency caps,
//  4. client-facing errors that never echo the token or upstream text.

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/json"
	"errors"
	"fmt"
	"math"
	"mime"
	"net"
	"net/http"
	"net/netip"
	"os"
	"regexp"
	"slices"
	"strconv"
	"strings"
	"sync"
	"time"
)

const (
	authTimeout     = 10 * time.Second
	maxCachedTokens = 1024
	maxBuckets      = 4096
	maxBatch        = 100
)

var protocolVersions = []string{"2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05", "2024-10-07"}

type bucket struct {
	tokens float64
	at     time.Time
}

// keyedBuckets is a token bucket per key with a hard entry cap and expiry.
type keyedBuckets struct {
	mu               sync.Mutex
	perMinute, burst float64
	max              int
	entries          *fifo[*bucket]
}

func newBuckets(perMinute, burst int) *keyedBuckets {
	return &keyedBuckets{
		perMinute: float64(perMinute), burst: float64(burst),
		max: maxBuckets, entries: newFifo[*bucket](),
	}
}

// take consumes one token. It returns 0 on success, else seconds to retry.
func (k *keyedBuckets) take(key string) int {
	if k.perMinute <= 0 {
		return 0
	}
	k.mu.Lock()
	defer k.mu.Unlock()
	now := time.Now()
	b, ok := k.entries.get(key)
	if !ok {
		b = &bucket{k.burst, now}
		k.entries.set(key, b)
	}
	b.tokens = math.Min(k.burst, b.tokens+now.Sub(b.at).Minutes()*k.perMinute)
	b.at = now
	k.prune(now)
	if b.tokens < 1 {
		return max(1, int(math.Ceil((1-b.tokens)*60/k.perMinute)))
	}
	b.tokens--
	return 0
}

func (k *keyedBuckets) prune(now time.Time) {
	if k.entries.len() <= k.max {
		return
	}
	refill := time.Duration(float64(time.Minute) / math.Max(1, k.perMinute) * k.burst * 2)
	idle := max(refill, 10*time.Minute)
	k.entries.deleteIf(func(b *bucket) bool { return now.Sub(b.at) > idle })
	for k.entries.len() > k.max {
		k.entries.dropOldest()
	}
}

type caller struct {
	userID  int64
	isOwner bool
	expires time.Time
}

type rateLimited struct{ retryAfter int }

func (rateLimited) Error() string { return "rate limit exceeded" }

type hosted struct {
	settings httpSettings
	api      apiConfig
	owner    *toolServer
	member   *toolServer

	mu       sync.Mutex
	callers  *fifo[caller]
	refusals *fifo[time.Time]
	inflight int
	perUser  map[int64]int

	authGlobal, authSource, traffic *keyedBuckets
}

func newHosted(a *app, cfg apiConfig, s httpSettings) *hosted {
	return &hosted{
		settings: s, api: cfg,
		owner: a.newToolServer(true), member: a.newToolServer(false),
		callers: newFifo[caller](), refusals: newFifo[time.Time](), perUser: map[int64]int{},
		authGlobal: newBuckets(s.authAttemptsPerMinute, s.authAttemptsBurst),
		authSource: newBuckets(s.sourceAttemptsPerMinute, s.sourceAttemptsBurst),
		traffic:    newBuckets(s.ratePerMinute, s.rateBurst),
	}
}

var bearerHeader = regexp.MustCompile(`(?i)^Bearer\s+(.+)$`)

func bearerToken(header string) string {
	if m := bearerHeader.FindStringSubmatch(strings.TrimSpace(header)); m != nil {
		return strings.TrimSpace(m[1])
	}
	return ""
}

func (h *hosted) sourceKey(r *http.Request) string {
	if h.settings.trustProxy {
		first, _, _ := strings.Cut(r.Header.Get("x-forwarded-for"), ",")
		if first = strings.TrimSpace(first); first != "" {
			return "addr:" + first
		}
	}
	host, _, err := net.SplitHostPort(r.RemoteAddr)
	if err != nil {
		host = r.RemoteAddr
	}
	return "addr:" + host
}

// resolveCaller maps a token to its user through GET /api/me. Only a cache miss
// spends auth-attempt budget. Results are cached by token hash for a short TTL;
// the token is never stored. A nil caller means the server refused the token.
func (h *hosted) resolveCaller(ctx context.Context, token, source string) (*caller, error) {
	hash := fmt.Sprintf("%x", sha256.Sum256([]byte(token)))

	h.mu.Lock()
	if c, ok := h.callers.get(hash); ok {
		if c.expires.After(time.Now()) {
			h.mu.Unlock()
			return &c, nil
		}
		h.callers.delete(hash)
	}
	if until, ok := h.refusals.get(hash); ok {
		if until.After(time.Now()) {
			h.mu.Unlock()
			return nil, nil
		}
		h.refusals.delete(hash)
	}
	h.mu.Unlock()

	if retry := h.authGlobal.take("global"); retry > 0 {
		return nil, rateLimited{retry}
	}
	if retry := h.authSource.take(source); retry > 0 {
		return nil, rateLimited{retry}
	}

	ctx, cancel := context.WithTimeout(ctx, authTimeout)
	defer cancel()
	var user struct {
		ID      int64 `json:"id"`
		IsOwner bool  `json:"is_owner"`
	}
	err := newAPI(h.api.server, token).get(ctx, "/api/me", &user)
	if status := statusOf(err); status == 401 || status == 403 {
		h.mu.Lock()
		defer h.mu.Unlock()
		if h.settings.negativeCache > 0 {
			now := time.Now()
			if h.refusals.len() >= maxCachedTokens {
				h.refusals.deleteIf(func(until time.Time) bool { return !until.After(now) })
				for h.refusals.len() >= maxCachedTokens {
					h.refusals.dropOldest()
				}
			}
			h.refusals.set(hash, now.Add(h.settings.negativeCache))
		}
		return nil, nil
	}
	if err != nil || user.ID == 0 {
		return nil, errors.New("authentication service unavailable")
	}
	c := caller{user.ID, user.IsOwner, time.Now().Add(h.settings.authCache)}
	if h.settings.authCache > 0 {
		h.mu.Lock()
		defer h.mu.Unlock()
		if h.callers.len() >= maxCachedTokens {
			now := time.Now()
			h.callers.deleteIf(func(c caller) bool { return !c.expires.After(now) })
			for h.callers.len() >= maxCachedTokens {
				h.callers.dropOldest()
			}
		}
		h.callers.set(hash, c)
	}
	return &c, nil
}

func sendJSON(w http.ResponseWriter, status int, body any, headers ...string) {
	b, err := encodeJSON(body)
	if err != nil {
		status, b = 500, []byte(`{"error":"internal error"}`)
	}
	w.Header().Set("content-type", "application/json; charset=utf-8")
	w.Header().Set("cache-control", "no-store")
	w.Header().Set("x-content-type-options", "nosniff")
	for i := 0; i+1 < len(headers); i += 2 {
		w.Header().Set(headers[i], headers[i+1])
	}
	w.WriteHeader(status)
	_, _ = w.Write(b)
}

func rpcError(w http.ResponseWriter, status, code int, message string, headers ...string) {
	sendJSON(w, status, obj{
		{"jsonrpc", "2.0"},
		{"error", obj{{"code", code}, {"message", message}}},
		{"id", nil},
	}, headers...)
}

func unauthorized(w http.ResponseWriter) {
	rpcError(w, 401, -32001, "unauthorized", "www-authenticate", `Bearer realm="breadboard-mcp"`)
}

// acquire takes a global and a per-user concurrency slot.
func (h *hosted) acquire(w http.ResponseWriter, userID int64) (release func(), ok bool) {
	h.mu.Lock()
	defer h.mu.Unlock()
	if h.inflight >= h.settings.maxConcurrent {
		rpcError(w, 503, -32000, "server busy, retry shortly", "retry-after", "1")
		return nil, false
	}
	if h.perUser[userID] >= h.settings.maxConcurrentPerUser {
		rpcError(w, 503, -32000, "too many concurrent requests for this token", "retry-after", "1")
		return nil, false
	}
	h.inflight++
	h.perUser[userID]++
	return func() {
		h.mu.Lock()
		defer h.mu.Unlock()
		h.inflight--
		if h.perUser[userID]--; h.perUser[userID] <= 0 {
			delete(h.perUser, userID)
		}
	}, true
}

func (h *hosted) readBody(w http.ResponseWriter, r *http.Request) ([]byte, bool) {
	// Reject an oversized declared body before reading it.
	if r.ContentLength > h.settings.maxBodyBytes {
		rpcError(w, 413, -32600, "request body too large")
		return nil, false
	}
	var buf bytes.Buffer
	if r.ContentLength > 0 {
		buf.Grow(int(r.ContentLength) + bytes.MinRead)
	}
	_, err := buf.ReadFrom(http.MaxBytesReader(w, r.Body, h.settings.maxBodyBytes))
	body := buf.Bytes()
	var tooLarge *http.MaxBytesError
	switch {
	case errors.As(err, &tooLarge):
		rpcError(w, 413, -32600, "request body too large")
	case err != nil:
		rpcError(w, 400, -32600, "invalid request: could not read body")
	case len(body) == 0:
		rpcError(w, 400, -32600, "invalid request: empty body")
	case !json.Valid(body):
		rpcError(w, 400, -32700, "parse error: invalid JSON")
	default:
		return body, true
	}
	return nil, false
}

func (h *hosted) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	token := bearerToken(r.Header.Get("authorization"))
	defer func() {
		if p := recover(); p != nil {
			fmt.Fprintf(os.Stderr, "breadboard-mcp: unhandled request error: %s\n", redactSecrets(fmt.Sprint(p), token))
			rpcError(w, 500, -32603, "internal error")
		}
	}()

	switch r.URL.Path {
	case "/healthz":
		sendJSON(w, 200, obj{{"status", "ok"}, {"transport", "streamable-http"}})
		return
	case "/mcp":
	default:
		sendJSON(w, 404, obj{{"error", "not found"}})
		return
	}
	if token == "" {
		unauthorized(w)
		return
	}
	who, err := h.resolveCaller(r.Context(), token, h.sourceKey(r))
	var limited rateLimited
	if err == nil && who != nil {
		// Keyed by user, not token, so minting more tokens does not help.
		if retry := h.traffic.take(fmt.Sprintf("user:%d", who.userID)); retry > 0 {
			err = rateLimited{retry}
		}
	}
	switch {
	case errors.As(err, &limited):
		rpcError(w, 429, -32000, "rate limit exceeded", "retry-after", strconv.Itoa(limited.retryAfter))
		return
	case err != nil:
		fmt.Fprintf(os.Stderr, "breadboard-mcp: request failed: %s\n", redactSecrets(err.Error(), token))
		rpcError(w, 503, -32000, "upstream unavailable")
		return
	case who == nil:
		unauthorized(w)
		return
	}

	if r.Method == http.MethodGet || r.Method == http.MethodDelete {
		rpcError(w, 405, -32000, "method not allowed: stateless server, use POST", "allow", "POST")
		return
	}
	if r.Method != http.MethodPost {
		rpcError(w, 405, -32000, "method not allowed", "allow", "POST")
		return
	}
	release, ok := h.acquire(w, who.userID)
	if !ok {
		return
	}
	defer release()
	body, ok := h.readBody(w, r)
	if !ok {
		return
	}
	h.serveMCP(w, r, body, token, who)
}

// serveMCP applies the Streamable HTTP framing rules and answers with JSON.
func (h *hosted) serveMCP(w http.ResponseWriter, r *http.Request, body []byte, token string, who *caller) {
	accept := r.Header.Get("accept")
	if !strings.Contains(accept, "application/json") || !strings.Contains(accept, "text/event-stream") {
		rpcError(w, 406, -32000, "Not Acceptable: Client must accept both application/json and text/event-stream")
		return
	}
	if t, _, err := mime.ParseMediaType(r.Header.Get("content-type")); err != nil || t != "application/json" {
		rpcError(w, 415, -32000, "Unsupported Media Type: Content-Type must be application/json")
		return
	}
	batch := []json.RawMessage{body}
	isBatch := bytes.HasPrefix(bytes.TrimSpace(body), []byte("["))
	if isBatch {
		if json.Unmarshal(body, &batch) != nil || len(batch) > maxBatch {
			rpcError(w, 400, -32600, fmt.Sprintf("Invalid Request: Batch must not exceed %d messages", maxBatch))
			return
		}
	}
	messages := make([]envelope, len(batch))
	initialize, requests := false, false
	for i, raw := range batch {
		var probe struct {
			envelope
			Result json.RawMessage `json:"result"`
			Error  json.RawMessage `json:"error"`
		}
		if json.Unmarshal(raw, &probe) != nil || probe.JSONRPC != "2.0" ||
			(probe.Method == "" && probe.Result == nil && probe.Error == nil) {
			rpcError(w, 400, -32700, "Parse error: Invalid JSON-RPC message")
			return
		}
		messages[i] = probe.envelope
		initialize = initialize || (probe.Method == "initialize" && probe.isRequest())
		requests = requests || probe.isRequest()
	}
	if initialize && len(batch) > 1 {
		rpcError(w, 400, -32600, "Invalid Request: Only one initialization request is allowed")
		return
	}
	if v := r.Header.Get("mcp-protocol-version"); !initialize && v != "" && !slices.Contains(protocolVersions, v) {
		rpcError(w, 400, -32000, fmt.Sprintf("Bad Request: Unsupported protocol version: %s (supported versions: %s)",
			v, strings.Join(protocolVersions, ", ")))
		return
	}
	if !requests {
		w.WriteHeader(http.StatusAccepted)
		return
	}

	ts := h.member
	if who.isOwner {
		ts = h.owner
	}
	sc := &scope{
		mode:      modeHTTP,
		api:       newAPI(h.api.server, token),
		serverURL: h.api.server,
		userID:    who.userID,
		maxWait:   h.settings.maxWait,
	}
	responses := make([]any, len(batch))
	var wg sync.WaitGroup
	for i := range batch {
		if !messages[i].isRequest() {
			continue
		}
		wg.Add(1)
		go func() {
			defer wg.Done()
			responses[i] = ts.dispatch(r.Context(), sc, newSession(""), batch[i])
		}()
	}
	wg.Wait()
	responses = slices.DeleteFunc(responses, func(v any) bool { return v == nil })

	var out any = responses
	if len(responses) == 1 {
		out = responses[0]
	}
	b, err := encodeJSON(out)
	if err != nil {
		rpcError(w, 500, -32603, "internal error")
		return
	}
	w.Header().Set("content-type", "application/json")
	_, _ = w.Write(b)
}

func runHTTP(ctx context.Context, a *app, cfg apiConfig, s httpSettings) error {
	network := "tcp"
	// "tcp" would turn 0.0.0.0 into a dual-stack wildcard.
	if ip, err := netip.ParseAddr(s.host); err == nil && ip.Is4() {
		network = "tcp4"
	}
	listener, err := net.Listen(network, net.JoinHostPort(s.host, strconv.Itoa(s.port)))
	if err != nil {
		return err
	}
	server := &http.Server{
		Handler:           newHosted(a, cfg, s),
		ReadHeaderTimeout: time.Minute,
		ReadTimeout:       5 * time.Minute,
		IdleTimeout:       time.Minute,
		MaxHeaderBytes:    16 << 10,
	}
	fmt.Fprintf(os.Stderr, "breadboard-mcp listening on http://%s:%d (streamable http, bearer auth)\n",
		s.host, listener.Addr().(*net.TCPAddr).Port)

	served := make(chan error, 1)
	go func() { served <- server.Serve(listener) }()
	select {
	case err := <-served:
		return err
	case <-ctx.Done():
		a.stopBackgroundWork()
		deadline, cancel := context.WithTimeout(context.Background(), 30*time.Second)
		defer cancel()
		if server.Shutdown(deadline) != nil {
			_ = server.Close()
		}
		return nil
	}
}
