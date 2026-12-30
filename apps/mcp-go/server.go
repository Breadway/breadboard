package main

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"strings"
	"sync/atomic"

	"github.com/mark3labs/mcp-go/mcp"
	mcpserver "github.com/mark3labs/mcp-go/server"
)

// call is one tool invocation: the caller, their arguments and their session.
type call struct {
	ctx  context.Context
	app  *app
	sc   *scope
	args map[string]any
	// session is this call's own id, or the id of a dedicated stdio process.
	// It is never a value captured at startup, and may be empty over HTTP.
	session      string
	perCall      bool
	fromOpencode bool
}

// bg is for REST calls: a cancelled or disconnected client must not abort a
// write halfway through a multi-step tool.
func (c *call) bg() context.Context { return context.WithoutCancel(c.ctx) }

type handler func(*call) (any, error)

type toolDef struct {
	name        string
	description string
	params      []field
	handle      handler
	ownerOnly   bool // approvals and maintenance: hidden from non-owners
	noRegister  bool // name_agent: must work while the current name is refused
}

type scopeKey struct{}

// toolServer is an MCP server with one tool set (owner or not). It holds no
// caller state: the scope arrives in the request context.
type toolServer struct {
	mcp   *mcpserver.MCPServer
	names map[string]bool
	// listing is served directly: mcp-go sorts tools by name and adds empty
	// annotations, and the TypeScript server did neither.
	listing []obj
}

func (a *app) newToolServer(owner bool) *toolServer {
	ts := &toolServer{
		// The logging capability is what lets the chat poller's notifications
		// reach the client.
		mcp: mcpserver.NewMCPServer("breadboard", "0.1.0",
			mcpserver.WithToolCapabilities(true), mcpserver.WithLogging()),
		names: map[string]bool{},
	}
	for _, def := range toolDefs() {
		if def.ownerOnly && !owner {
			continue
		}
		s := object(def.params...)
		document, err := encodeJSON(append(s.document(), kv{"$schema", "http://json-schema.org/draft-07/schema#"}))
		if err != nil {
			panic(err)
		}
		t := mcp.NewToolWithRawSchema(def.name, def.description, document)
		t.Execution = &mcp.ToolExecution{TaskSupport: mcp.TaskSupportForbidden}
		ts.names[def.name] = true
		ts.listing = append(ts.listing, obj{
			{"name", def.name},
			{"description", def.description},
			{"inputSchema", json.RawMessage(document)},
			{"execution", t.Execution},
		})
		ts.mcp.AddTool(t, a.toolHandler(def, s))
	}
	return ts
}

func textResult(text string, isError bool) *mcp.CallToolResult {
	return &mcp.CallToolResult{Content: []mcp.Content{mcp.NewTextContent(text)}, IsError: isError}
}

func contextCall(a *app, ctx context.Context, sc *scope, meta *mcp.Meta) *call {
	c := &call{ctx: ctx, app: a, sc: sc}
	if meta != nil {
		m := meta.AdditionalFields
		opencode, hasOpencode := m["ai.opencode/sessionID"]
		raw := opencode
		if raw == nil {
			raw = m["sessionId"]
		}
		if raw == nil {
			raw = m["session_id"]
		}
		if id, _ := raw.(string); strings.TrimSpace(id) != "" {
			c.session, c.perCall = strings.TrimSpace(id), true
			o, _ := opencode.(string)
			c.fromOpencode = hasOpencode && strings.TrimSpace(o) != ""
			return c
		}
	}
	// A hosted process has no process-wide session: every caller shares it.
	if sc.mode != modeHTTP {
		c.session = orElse(a.dedicatedSession, a.processSession)
	}
	return c
}

func (a *app) toolHandler(def toolDef, s schema) mcpserver.ToolHandlerFunc {
	return func(ctx context.Context, request mcp.CallToolRequest) (result *mcp.CallToolResult, _ error) {
		sc, ok := ctx.Value(scopeKey{}).(*scope)
		if !ok {
			return textResult("no API client for this call", true), nil
		}
		defer func() {
			if r := recover(); r != nil {
				fmt.Fprintf(os.Stderr, "breadboard-mcp: %s panicked: %s\n", def.name, redactSecrets(fmt.Sprint(r), sc.api.token))
				result = textResult("internal error", true)
			}
		}()
		args, err := validate(def.name, s, request.Params.Arguments)
		if err != nil {
			return textResult(err.Error(), true), nil
		}
		c := contextCall(a, ctx, sc, request.Params.Meta)
		c.args = args

		var data any
		// Every tool call refreshes this session on the roster, so a new
		// session appears without naming itself first. Registration is not
		// done at startup: there is no session id yet at spawn time.
		if !def.noRegister {
			_, err = a.ensureRegistered(c, false)
		}
		if err == nil {
			data, err = def.handle(c)
		}
		if err == nil {
			if text, isText := data.(string); isText {
				return textResult(text, false), nil
			}
			var text string
			if text, err = pretty(data); err == nil {
				return textResult(text, false), nil
			}
		}
		return textResult(errorText(sc.mode, err), true), nil
	}
}

func errorText(mode string, err error) string {
	if statusOf(err) == 401 {
		if mode == modeHTTP {
			return "not authenticated: the bearer token was refused by the breadboard server"
		}
		return "not authenticated: run `breadboard auth login` (writes ~/.config/breadboard/cli.toml)"
	}
	var t *transportError
	if mode == modeHTTP && errors.As(err, &t) {
		return "fetch failed"
	}
	return err.Error()
}

// session satisfies mcp-go so logging/setLevel works without its transports.
type session struct {
	id    string
	level atomic.Value
	notes chan mcp.JSONRPCNotification
}

func newSession(id string) *session {
	s := &session{id: id, notes: make(chan mcp.JSONRPCNotification, 8)}
	s.level.Store(mcp.LoggingLevelDebug)
	return s
}

func (s *session) Initialize()                                         {}
func (s *session) Initialized() bool                                   { return true }
func (s *session) NotificationChannel() chan<- mcp.JSONRPCNotification { return s.notes }
func (s *session) SessionID() string                                   { return s.id }
func (s *session) SetLogLevel(l mcp.LoggingLevel)                      { s.level.Store(l) }
func (s *session) GetLogLevel() mcp.LoggingLevel                       { return s.level.Load().(mcp.LoggingLevel) }

// envelope is the routing part of a message. Params are left in place: copying
// them would double the memory an upload needs.
type envelope struct {
	JSONRPC string          `json:"jsonrpc"`
	ID      json.RawMessage `json:"id"`
	Method  string          `json:"method"`
}

func (e envelope) isRequest() bool {
	return e.Method != "" && len(e.ID) > 0 && string(e.ID) != "null"
}

// dispatch handles one JSON-RPC message and returns the response, or nil.
func (ts *toolServer) dispatch(ctx context.Context, sc *scope, s *session, raw []byte) any {
	var e envelope
	if json.Unmarshal(raw, &e) == nil && e.JSONRPC == "2.0" && e.isRequest() {
		reply := func(result any) any {
			return obj{{"jsonrpc", "2.0"}, {"id", e.ID}, {"result", result}}
		}
		switch e.Method {
		case "tools/list":
			return reply(obj{{"tools", ts.listing}})
		case "tools/call":
			var p struct {
				Params struct {
					Name string `json:"name"`
				} `json:"params"`
			}
			// The TypeScript SDK answers an unknown tool with a failed result,
			// not a protocol error.
			if json.Unmarshal(raw, &p) == nil && !ts.names[p.Params.Name] {
				return reply(textResult(fmt.Sprintf("MCP error -32602: Tool %s not found", p.Params.Name), true))
			}
		}
	}
	ctx = ts.mcp.WithContext(context.WithValue(ctx, scopeKey{}, sc), s)
	if response := ts.mcp.HandleMessage(ctx, raw); response != nil {
		return response
	}
	return nil
}
