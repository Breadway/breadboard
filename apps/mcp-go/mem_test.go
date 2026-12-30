package main

import (
	"io"
	"net/http"
	"net/http/httptest"
	"runtime"
	"strings"
	"testing"
)

// One upload must not be copied many times over: the body cap times the
// concurrency cap is the server's memory budget.
func TestLargeUploadAllocations(t *testing.T) {
	isolate(t)
	api := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		_, _ = io.Copy(io.Discard, r.Body)
		if r.URL.Path == "/api/me" {
			_, _ = w.Write([]byte(`{"id":1}`))
			return
		}
		_, _ = w.Write([]byte(`{"agent_name":"a"}`))
	}))
	defer api.Close()
	s := testSettings()
	s.maxBodyBytes = 80 * miB
	server := httptest.NewServer(newHosted(newApp(), apiConfig{server: api.URL}, s))
	defer server.Close()
	body := `{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"attach_artifact","arguments":` +
		`{"key":"B-1","kind":"ci-log","filename":"x","agent_name":"a","data_base64":"` + strings.Repeat("A", 32*miB) + `"}}}`

	var before, after runtime.MemStats
	runtime.ReadMemStats(&before)
	status, out := post(t, server.URL, "owner", body)
	runtime.ReadMemStats(&after)
	if status != 200 || strings.Contains(out, "isError") {
		t.Fatalf("%d %.200s", status, out)
	}
	ratio := float64(after.TotalAlloc-before.TotalAlloc) / float64(len(body))
	t.Logf("allocated %.1fx the request size", ratio)
	// About 4x on Go 1.27 and 5x before it; -race on the older ones reaches 8x.
	if ratio > 10 {
		t.Errorf("allocated %.1fx the request size", ratio)
	}
}
