package main

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"strconv"
	"strings"
	"time"
)

// apiError is a non-2xx answer from the breadboard server.
type apiError struct {
	status       int
	message      string
	alternatives []string // set on a 409 name collision
}

func (e *apiError) Error() string { return e.message }

func statusOf(err error) int {
	var a *apiError
	if errors.As(err, &a) {
		return a.status
	}
	return 0
}

// transportError is a request that got no answer. A hosted caller only sees
// "fetch failed", so the server's internal API address is not disclosed.
type transportError struct{ cause error }

func (e *transportError) Error() string { return "fetch failed: " + e.cause.Error() }
func (e *transportError) Unwrap() error { return e.cause }

var httpClient = &http.Client{Timeout: 5 * time.Minute}

// api is a REST client bound to one caller's token.
type api struct {
	base  string
	token string
}

func newAPI(base, token string) *api {
	return &api{base: strings.TrimSuffix(base, "/"), token: token}
}

// do sends one request. Void, empty and non-JSON responses yield nil.
func (a *api) do(ctx context.Context, method, path string, body any) (json.RawMessage, error) {
	var reader io.Reader
	if body != nil {
		b, err := encodeJSON(body)
		if err != nil {
			return nil, err
		}
		reader = bytes.NewReader(b)
	}
	req, err := http.NewRequestWithContext(ctx, method, a.base+path, reader)
	if err != nil {
		return nil, err
	}
	if body != nil {
		req.Header.Set("content-type", "application/json")
	}
	if a.token != "" {
		req.Header.Set("authorization", "Bearer "+a.token)
	}
	res, err := httpClient.Do(req)
	if err != nil {
		return nil, &transportError{err}
	}
	defer res.Body.Close()
	data, readErr := io.ReadAll(res.Body)
	if res.StatusCode < 200 || res.StatusCode > 299 {
		e := &apiError{status: res.StatusCode, message: http.StatusText(res.StatusCode)}
		var j struct {
			Error        string   `json:"error"`
			Alternatives []string `json:"alternatives"`
		}
		if json.Unmarshal(data, &j) == nil {
			if j.Error != "" {
				e.message = j.Error
			}
			e.alternatives = j.Alternatives
		}
		return nil, e
	}
	if readErr != nil {
		return nil, &transportError{readErr}
	}
	if len(bytes.TrimSpace(data)) == 0 || !json.Valid(data) {
		return nil, nil
	}
	return data, nil
}

func (a *api) get(ctx context.Context, path string, out any) error {
	raw, err := a.do(ctx, http.MethodGet, path, nil)
	if err != nil {
		return err
	}
	if err := json.Unmarshal(raw, out); err != nil {
		return fmt.Errorf("unexpected response from GET %s: %w", path, err)
	}
	return nil
}

// seg escapes a caller-supplied value used as one path segment, so a key such
// as "x/../y" cannot reach another route.
func seg(s string) string {
	if s == "." || s == ".." {
		return strings.ReplaceAll(s, ".", "%2E")
	}
	return url.PathEscape(s)
}

type query []string

func (q query) add(k, v string) query {
	return append(q, url.QueryEscape(k)+"="+url.QueryEscape(v))
}

func (q query) on(path string) string {
	if len(q) == 0 {
		return path
	}
	return path + "?" + strings.Join(q, "&")
}

// queryValue formats a scalar argument for a query string.
func queryValue(v any) string {
	switch t := v.(type) {
	case float64:
		return formatNumber(t)
	case string:
		return t
	default:
		return fmt.Sprint(t)
	}
}

func formatNumber(f float64) string {
	return strconv.FormatFloat(f, 'f', -1, 64)
}

// --- issue listing ---------------------------------------------------------

type issueFilter map[string]any

func (a *api) listIssues(ctx context.Context, f issueFilter) (json.RawMessage, error) {
	q := query{}
	for _, k := range []string{"project", "status", "cycle_id", "epic_id", "assignee_id", "mine", "limit", "offset"} {
		if v, ok := f[k]; ok && v != false {
			q = q.add(k, queryValue(v))
		}
	}
	return a.do(ctx, http.MethodGet, q.on("/api/issues"), nil)
}

// listAllIssues pages until the set is complete (bounded at 40 pages).
func (a *api) listAllIssues(ctx context.Context, f issueFilter) ([]json.RawMessage, error) {
	pageSize := 500.0
	if v, ok := f["limit"].(float64); ok {
		pageSize = v
	}
	start, _ := f["offset"].(float64)
	out := []json.RawMessage{}
	for n := 0; n < 40; n++ {
		page := issueFilter{}
		for k, v := range f {
			page[k] = v
		}
		page["limit"] = pageSize
		page["offset"] = start + float64(n)*pageSize
		raw, err := a.listIssues(ctx, page)
		if err != nil {
			return nil, err
		}
		var items []json.RawMessage
		if err := json.Unmarshal(raw, &items); err != nil {
			return nil, fmt.Errorf("unexpected issue list response: %w", err)
		}
		out = append(out, items...)
		if float64(len(items)) < pageSize {
			break
		}
	}
	return out, nil
}
