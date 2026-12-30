package main

import (
	"bufio"
	"context"
	"encoding/json"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"os/exec"
	"path/filepath"
	"slices"
	"strings"
	"sync"
	"testing"
	"time"
)

// mockAPI is a breadboard server that records requests. Tokens "owner" and
// "friend" are valid; anything else is refused.
type mockAPI struct {
	*httptest.Server
	mu        sync.Mutex
	requests  []string
	heartbeat int // status for claim heartbeats
	pushes    bool
}

func newMockAPI(t *testing.T) *mockAPI {
	m := &mockAPI{heartbeat: 200}
	m.Server = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		token := strings.TrimPrefix(r.Header.Get("authorization"), "Bearer ")
		body, _ := io.ReadAll(r.Body)
		m.mu.Lock()
		m.requests = append(m.requests, r.Method+" "+r.URL.RequestURI()+" "+token+" "+string(body))
		heartbeat, pushes := m.heartbeat, m.pushes
		m.mu.Unlock()
		reply := func(status int, v any) {
			w.WriteHeader(status)
			_ = json.NewEncoder(w).Encode(v)
		}
		var in map[string]any
		_ = json.Unmarshal(body, &in)
		switch {
		case token != "owner" && token != "friend":
			reply(401, map[string]any{"error": "no"})
		case r.URL.Path == "/api/me":
			id := 1
			if token == "friend" {
				id = 2
			}
			reply(200, map[string]any{"id": id, "login": token, "is_owner": token == "owner"})
		case r.URL.Path == "/api/agents/register":
			name, _ := in["agent_name"].(string)
			reply(200, map[string]any{"agent_name": orElse(name, "agent-"+token)})
		case r.Method == "PUT" && strings.HasSuffix(r.URL.Path, "/claim"):
			reply(heartbeat, map[string]any{"agent_name": orElse(r.URL.Query().Get("agent"), "a"), "error": "x"})
		case strings.HasSuffix(r.URL.Path, "/claim"):
			reply(201, map[string]any{"agent_name": in["agent_name"]})
		case r.URL.Path == "/api/chat/rooms":
			reply(200, []any{map[string]any{"id": 1, "name": "lobby"}})
		case r.URL.Path == "/api/chat/pushes" && pushes && r.URL.Query().Get("after") == "":
			reply(200, []any{map[string]any{"id": 4, "kind": "dm", "message": map[string]any{"author_display": "boss", "body": "hello"}}})
		default:
			reply(200, []any{})
		}
	}))
	t.Cleanup(m.Close)
	return m
}

func (m *mockAPI) count(substr string) int {
	m.mu.Lock()
	defer m.mu.Unlock()
	n := 0
	for _, r := range m.requests {
		if strings.Contains(r, substr) {
			n++
		}
	}
	return n
}

func (m *mockAPI) set(f func()) { m.mu.Lock(); defer m.mu.Unlock(); f() }

func eventually(t *testing.T, label string, ok func() bool) {
	t.Helper()
	for deadline := time.Now().Add(5 * time.Second); !ok(); time.Sleep(5 * time.Millisecond) {
		if time.Now().After(deadline) {
			t.Fatal("timed out waiting for " + label)
		}
	}
}

func isolate(t *testing.T) string {
	dir := t.TempDir()
	t.Setenv("XDG_CONFIG_HOME", dir)
	for _, name := range []string{"BREADBOARD_SERVER", "BREADBOARD_TOKEN", "BREADBOARD_AGENT", "BREADBOARD_SESSION_ID",
		"BREADBOARD_CHAT_POLLER", "BREADBOARD_MCP_TRANSPORT", "MCP_TRANSPORT", "BREADBOARD_MCP_PORT"} {
		t.Setenv(name, "")
	}
	return dir
}

func shorten(t *testing.T, d *time.Duration, to time.Duration) {
	old := *d
	*d = to
	t.Cleanup(func() { *d = old })
}

// stdioClient drives runStdio over pipes.
type stdioClient struct {
	t    *testing.T
	in   io.Writer
	mu   sync.Mutex
	seen []map[string]any
}

func startStdio(t *testing.T, cfg apiConfig) *stdioClient {
	inR, inW := io.Pipe()
	outR, outW := io.Pipe()
	a := newApp()
	done := make(chan struct{})
	go func() {
		defer close(done)
		_ = runStdio(context.Background(), a, cfg, inR, outW)
		a.stopBackgroundWork()
		outW.Close()
	}()
	c := &stdioClient{t: t, in: inW}
	go func() {
		s := bufio.NewScanner(outR)
		for s.Scan() {
			var m map[string]any
			if json.Unmarshal(s.Bytes(), &m) == nil {
				c.mu.Lock()
				c.seen = append(c.seen, m)
				c.mu.Unlock()
			}
		}
	}()
	t.Cleanup(func() { inW.Close(); <-done })
	return c
}

func (c *stdioClient) send(message string) {
	if _, err := io.WriteString(c.in, message+"\n"); err != nil {
		c.t.Fatal(err)
	}
}

func (c *stdioClient) call(id, tool, args string) {
	c.send(`{"jsonrpc":"2.0","id":` + id + `,"method":"tools/call","params":{"name":"` + tool + `","arguments":` + args + `}}`)
}

func (c *stdioClient) find(match func(map[string]any) bool) map[string]any {
	c.mu.Lock()
	defer c.mu.Unlock()
	if i := slices.IndexFunc(c.seen, match); i >= 0 {
		return c.seen[i]
	}
	return nil
}

func (c *stdioClient) reply(id float64) string {
	c.t.Helper()
	var found map[string]any
	eventually(c.t, "a reply", func() bool {
		found = c.find(func(m map[string]any) bool { return m["id"] == id })
		return found != nil
	})
	b, _ := json.Marshal(found)
	return string(b)
}

func TestKeepaliveFollowsRenameAndStops(t *testing.T) {
	isolate(t)
	shorten(t, &keepaliveEvery, 20*time.Millisecond)
	mock := newMockAPI(t)
	c := startStdio(t, apiConfig{server: mock.URL, token: "owner"})

	c.call("1", "name_agent", `{"agent_name":"old"}`)
	c.reply(1)
	c.call("2", "claim_issue", `{"key":"BB-1"}`)
	c.reply(2)
	eventually(t, "a heartbeat", func() bool { return mock.count("PUT /api/issues/BB-1/claim?agent=old") > 0 })

	c.call("3", "name_agent", `{"agent_name":"new"}`)
	c.reply(3)
	eventually(t, "a heartbeat under the new name", func() bool { return mock.count("PUT /api/issues/BB-1/claim?agent=new") > 0 })

	// A transient failure keeps the timer, a missing claim stops it.
	mock.set(func() { mock.heartbeat = 503 })
	before := mock.count("claim?agent=new")
	eventually(t, "retries", func() bool { return mock.count("claim?agent=new") > before+2 })
	mock.set(func() { mock.heartbeat = 404 })
	time.Sleep(100 * time.Millisecond)
	stopped := mock.count("claim?agent=new")
	time.Sleep(100 * time.Millisecond)
	if got := mock.count("claim?agent=new"); got != stopped {
		t.Fatalf("keepalive kept running after 404: %d then %d", stopped, got)
	}
}

func TestChatPollerNotifies(t *testing.T) {
	dir := isolate(t)
	shorten(t, &chatPollEvery, 20*time.Millisecond)
	mock := newMockAPI(t)
	mock.pushes = true
	c := startStdio(t, apiConfig{server: mock.URL, token: "owner"})
	c.call("1", "name_agent", `{"agent_name":"poller"}`)
	eventually(t, "a notification", func() bool {
		return c.find(func(m map[string]any) bool {
			p, _ := m["params"].(map[string]any)
			return m["method"] == "notifications/message" && p["data"] == "[chat dm] boss in DM: hello"
		}) != nil
	})
	eventually(t, "the cursor to advance", func() bool { return mock.count("after=4") > 0 })
	state, err := os.ReadFile(filepath.Join(dir, "breadboard", "agent.json"))
	if err != nil || !strings.HasPrefix(string(state), `{"name":"poller","session_id":"ses_`) {
		t.Fatalf("agent.json = %q, %v", state, err)
	}
}

func TestStdioWaitsDoNotBlockAndCancel(t *testing.T) {
	isolate(t)
	t.Setenv("BREADBOARD_CHAT_POLLER", "0")
	shorten(t, &chatWaitPoll, 20*time.Millisecond)
	mock := newMockAPI(t)
	c := startStdio(t, apiConfig{server: mock.URL, token: "owner"})
	for _, id := range []string{"1", "2", "3", "4", "5", "6"} {
		c.call(id, "chat_wait", `{"timeout":"inf","after":1}`)
	}
	c.send(`{"jsonrpc":"2.0","id":7,"method":"ping"}`)
	c.reply(7)
	eventually(t, "the waits to poll", func() bool { return mock.count("/api/chat/rooms/1/messages") >= 6 })
	for _, id := range []string{"1", "2", "3", "4", "5", "6"} {
		c.send(`{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":` + id + `}}`)
	}
	time.Sleep(100 * time.Millisecond)
	stopped := mock.count("/messages")
	time.Sleep(100 * time.Millisecond)
	if got := mock.count("/messages"); got != stopped {
		t.Fatalf("cancelled waits kept polling: %d then %d", stopped, got)
	}
	if c.find(func(m map[string]any) bool { return m["id"] == float64(1) }) != nil {
		t.Fatal("a cancelled request must not be answered")
	}
}

func TestArgumentsCannotEscapeTheirPathSegment(t *testing.T) {
	isolate(t)
	t.Setenv("BREADBOARD_CHAT_POLLER", "0")
	mock := newMockAPI(t)
	c := startStdio(t, apiConfig{server: mock.URL, token: "owner"})
	c.call("1", "delete_issue", `{"key":"../projects/1"}`)
	c.reply(1)
	c.call("2", "get_issue", `{"key":".."}`)
	c.reply(2)
	if mock.count("DELETE /api/issues/..%2Fprojects%2F1 ") != 1 || mock.count("GET /api/issues/%2E%2E ") != 1 {
		t.Fatalf("requests: %v", mock.requests)
	}
}

func testSettings() httpSettings {
	return httpSettings{
		maxBodyBytes: 4096, ratePerMinute: 0, maxConcurrent: 8, maxConcurrentPerUser: 4,
		authCache: time.Minute, negativeCache: time.Minute, maxWait: 200 * time.Millisecond,
	}
}

func post(t *testing.T, base, token, body string) (int, string) {
	t.Helper()
	r, _ := http.NewRequest("POST", base+"/mcp", strings.NewReader(body))
	r.Header.Set("content-type", "application/json")
	r.Header.Set("accept", "application/json, text/event-stream")
	r.Header.Set("authorization", "Bearer "+token)
	res, err := http.DefaultClient.Do(r)
	if err != nil {
		t.Error(err)
		return 0, ""
	}
	defer res.Body.Close()
	b, _ := io.ReadAll(res.Body)
	return res.StatusCode, string(b)
}

const whoamiCall = `{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"whoami"}}`

func TestHTTPIsolationAndLimits(t *testing.T) {
	isolate(t)
	mock := newMockAPI(t)
	s := testSettings()
	s.maxConcurrent, s.maxConcurrentPerUser = 64, 40
	server := httptest.NewServer(newHosted(newApp(), apiConfig{server: mock.URL}, s))
	defer server.Close()

	var wg sync.WaitGroup
	for i := range 40 {
		token := []string{"owner", "friend"}[i%2]
		wg.Add(1)
		go func() {
			defer wg.Done()
			status, body := post(t, server.URL, token, whoamiCall)
			if status != 200 || !strings.Contains(body, `\"login\": \"`+token+`\"`) {
				t.Errorf("%s got %d %s", token, status, body)
			}
		}()
	}
	wg.Wait()

	for range 3 {
		if status, _ := post(t, server.URL, "bogus", whoamiCall); status != 401 {
			t.Errorf("bogus token: %d", status)
		}
	}
	if n := mock.count(" bogus "); n != 1 {
		t.Errorf("a refused token should be cached, validated %d times", n)
	}
	if status, _ := post(t, server.URL, "owner", strings.Repeat(" ", 5000)); status != 413 {
		t.Errorf("large body: %d", status)
	}
	// A chunked body has no declared length.
	r, _ := http.NewRequest("POST", server.URL+"/mcp", io.MultiReader(strings.NewReader(strings.Repeat(" ", 5000))))
	r.Header.Set("authorization", "Bearer owner")
	if res, err := http.DefaultClient.Do(r); err != nil || res.StatusCode != 413 {
		t.Errorf("chunked large body: %v %v", res, err)
	}
	wait := `{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"chat_wait","arguments":{"timeout":"inf","agent_name":"a","after":1}}}`
	if status, body := post(t, server.URL, "owner", wait); status != 200 || !strings.Contains(body, `\"timed_out\": true`) {
		t.Errorf("capped wait: %d %s", status, body)
	}
}

func TestUpstreamAddressNotLeakedOverHTTP(t *testing.T) {
	isolate(t)
	mock := newMockAPI(t)
	h := newHosted(newApp(), apiConfig{server: mock.URL}, testSettings())
	server := httptest.NewServer(h)
	defer server.Close()
	post(t, server.URL, "owner", whoamiCall)
	mock.Close()
	_, body := post(t, server.URL, "owner", whoamiCall)
	if !strings.Contains(body, `"fetch failed"`) || strings.Contains(body, "127.0.0.1") {
		t.Fatalf("body: %s", body)
	}
}

func TestBuckets(t *testing.T) {
	b := newBuckets(6, 2)
	got := []int{b.take("a"), b.take("a"), b.take("a"), b.take("b")}
	if !slices.Equal(got, []int{0, 0, 10, 0}) {
		t.Fatalf("got %v", got)
	}
	b.max = 1
	b.take("c")
	if b.entries.len() != 1 {
		t.Fatalf("not bounded: %d", b.entries.len())
	}
}

func TestConfig(t *testing.T) {
	dir := isolate(t)
	if err := os.MkdirAll(filepath.Join(dir, "breadboard"), 0o755); err != nil {
		t.Fatal(err)
	}
	toml := "server = \"http://file\"\ntoken = \"filetoken\"\nagent = \" Baker \"\n"
	if err := os.WriteFile(filepath.Join(dir, "breadboard", "cli.toml"), []byte(toml), 0o600); err != nil {
		t.Fatal(err)
	}
	if got := loadAPIConfig(true); got != (apiConfig{"http://file", "filetoken", "Baker"}) {
		t.Errorf("stdio: %+v", got)
	}
	t.Setenv("BREADBOARD_TOKEN", "envtoken")
	if got := loadAPIConfig(false); got != (apiConfig{server: defaultServer}) {
		t.Errorf("http must ignore local credentials: %+v", got)
	}

	s, err := loadSettings([]string{"--http", "--port=0", "--host", "::1"})
	if err != nil || s.mode != modeHTTP || s.http.port != 0 || s.http.host != "::1" ||
		s.http.maxBodyBytes != 80*miB || s.http.maxWait != 25*time.Second {
		t.Errorf("flags: %+v %v", s, err)
	}
	t.Setenv("MCP_TRANSPORT", "HTTP")
	if s, _ := loadSettings(nil); s.mode != modeHTTP {
		t.Errorf("env transport: %s", s.mode)
	}
	for _, args := range [][]string{{"--port", "70000"}, {"--port"}, {"--nope"}} {
		if _, err := loadSettings(args); err == nil {
			t.Errorf("%v should fail", args)
		}
	}
	t.Setenv("BREADBOARD_MCP_RATE_PER_MIN", "-1")
	if _, err := loadSettings(nil); err == nil {
		t.Error("negative env should fail")
	}
}

func TestRedactAndPretty(t *testing.T) {
	hex := strings.Repeat("ab", 32)
	if got := redactSecrets("s3cret Bearer abc.def "+hex, "s3cret"); got != "[redacted] Bearer [redacted] [redacted]" {
		t.Errorf("redact: %s", got)
	}
	got, err := pretty(json.RawMessage(`{"z":2.0,"a":"2.0 <&> \u2028","e":[],"o":{}}`))
	want := "{\n  \"z\": 2,\n  \"a\": \"2.0 <&> \u2028\",\n  \"e\": [],\n  \"o\": {}\n}"
	if err != nil || got != want {
		t.Errorf("pretty: %q %v", got, err)
	}
}

func TestResolveCommitMetadata(t *testing.T) {
	dir := t.TempDir()
	git := func(args ...string) string {
		cmd := exec.Command("git", append([]string{"-C", dir, "-c", "user.name=t", "-c", "user.email=t@e", "-c", "commit.gpgsign=false"}, args...)...)
		out, err := cmd.CombinedOutput()
		if err != nil {
			t.Fatalf("git %v: %s", args, out)
		}
		return strings.TrimSpace(string(out))
	}
	git("init", "-q")
	if err := os.WriteFile(filepath.Join(dir, "f"), []byte("x\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	git("add", "f")
	git("commit", "-qm", "one")
	sha := git("rev-parse", "HEAD")

	meta, err := resolveCommitMetadata(dir, sha[:8])
	if err != nil || meta.sha != sha || meta.treeSHA != git("rev-parse", "HEAD^{tree}") || len(meta.patchID) != 40 {
		t.Fatalf("%+v %v", meta, err)
	}
	for _, bad := range [][2]string{{"", sha}, {t.TempDir(), sha}, {dir, "deadbeef"}} {
		if _, err := resolveCommitMetadata(bad[0], bad[1]); err == nil {
			t.Errorf("%v should fail", bad)
		}
	}
}
