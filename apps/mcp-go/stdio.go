package main

// The stdio loop. mcp-go's own runs tool calls on a small fixed pool and does
// not act on notifications/cancelled, so a few long chat_wait calls would stall
// every other tool. Here each request gets a goroutine that can be cancelled.

import (
	"bufio"
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"io"
	"os"
	"sync"
	"time"
)

const stdioDrain = 10 * time.Second

func runStdio(ctx context.Context, a *app, cfg apiConfig, in io.Reader, out io.Writer) error {
	var writeMu sync.Mutex
	write := func(message any) {
		b, err := encodeJSON(message)
		if err != nil {
			fmt.Fprintf(os.Stderr, "breadboard-mcp: could not encode a response: %v\n", err)
			return
		}
		writeMu.Lock()
		defer writeMu.Unlock()
		_, _ = out.Write(append(b, '\n'))
	}

	sess := newSession("stdio")
	sc := &scope{
		mode:            modeStdio,
		api:             newAPI(cfg.server, cfg.token),
		serverURL:       cfg.server,
		configuredAgent: cfg.agent,
	}
	sc.notify = func(text string) {
		switch sess.GetLogLevel() {
		case "debug", "info":
			write(obj{
				{"jsonrpc", "2.0"},
				{"method", "notifications/message"},
				{"params", obj{{"level", "info"}, {"logger", "breadboard-chat"}, {"data", text}}},
			})
		}
	}
	ts := a.newToolServer(true)

	note := ""
	if cfg.token == "" {
		note = " (no token: read-only calls will 401)"
	}
	fmt.Fprintf(os.Stderr, "breadboard-mcp ready -> %s%s\n", cfg.server, note)

	lines := make(chan []byte)
	readErr := make(chan error, 1)
	go func() {
		r := bufio.NewReader(in)
		for {
			line, err := r.ReadBytes('\n')
			if len(bytes.TrimSpace(line)) > 0 {
				lines <- line
			}
			if err != nil {
				if err == io.EOF {
					err = nil
				}
				readErr <- err
				return
			}
		}
	}()

	reqCtx, cancelAll := context.WithCancel(context.Background())
	defer cancelAll()
	var mu sync.Mutex
	running := map[string]context.CancelFunc{}
	var wg sync.WaitGroup

	handle := func(line []byte) {
		var e envelope
		if json.Unmarshal(line, &e) != nil {
			return
		}
		if !e.isRequest() {
			if e.Method == "notifications/cancelled" {
				var p struct {
					Params struct {
						RequestID json.RawMessage `json:"requestId"`
					} `json:"params"`
				}
				if json.Unmarshal(line, &p) == nil {
					id := string(p.Params.RequestID)
					mu.Lock()
					if cancel, ok := running[id]; ok {
						cancel()
						delete(running, id)
					}
					mu.Unlock()
				}
				return
			}
			ts.dispatch(reqCtx, sc, sess, line)
			return
		}
		id := string(e.ID)
		one, cancel := context.WithCancel(reqCtx)
		mu.Lock()
		running[id] = cancel
		mu.Unlock()
		wg.Add(1)
		go func() {
			defer wg.Done()
			response := ts.dispatch(one, sc, sess, line)
			mu.Lock()
			// A request the client cancelled gets no response.
			_, wanted := running[id]
			delete(running, id)
			mu.Unlock()
			cancel()
			if wanted && response != nil {
				write(response)
			}
		}()
	}

	for {
		select {
		case <-ctx.Done():
			return nil
		case line := <-lines:
			handle(line)
		case err := <-readErr:
			// The client has gone. Release waits, then let writes finish.
			cancelAll()
			done := make(chan struct{})
			go func() { wg.Wait(); close(done) }()
			select {
			case <-done:
			case <-time.After(stdioDrain):
			case <-ctx.Done():
			}
			return err
		}
	}
}
