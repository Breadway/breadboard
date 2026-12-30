package main

// JSON helpers. Tool results are the server's JSON re-indented, so key order
// survives and output matches what the TypeScript server printed.

import (
	"bytes"
	"encoding/json"
	"regexp"
	"strconv"
	"strings"
)

type kv struct {
	K string
	V any
}

// obj is a JSON object that keeps insertion order.
type obj []kv

func (o obj) MarshalJSON() ([]byte, error) {
	var b bytes.Buffer
	err := writeJSON(&b, o)
	return b.Bytes(), err
}

// writeJSON appends v to b. Objects are walked here so a large upload is not
// re-encoded and copied once per level of nesting.
func writeJSON(b *bytes.Buffer, v any) error {
	switch t := v.(type) {
	case obj:
		b.WriteByte('{')
		for i, p := range t {
			if i > 0 {
				b.WriteByte(',')
			}
			if err := writeJSON(b, p.K); err != nil {
				return err
			}
			b.WriteByte(':')
			if err := writeJSON(b, p.V); err != nil {
				return err
			}
		}
		b.WriteByte('}')
		return nil
	case json.RawMessage:
		if len(t) == 0 {
			b.WriteString("null")
			return nil
		}
	case string:
		b.Grow(len(t) + 64)
	}
	e := json.NewEncoder(b)
	e.SetEscapeHTML(false)
	if err := e.Encode(v); err != nil {
		return err
	}
	b.Truncate(b.Len() - 1) // the encoder's newline
	return nil
}

// set replaces a key in place, or appends it.
func (o obj) set(k string, v any) obj {
	for i := range o {
		if o[i].K == k {
			o[i].V = v
			return o
		}
	}
	return append(o, kv{k, v})
}

// pick copies the named arguments that the caller actually sent. An explicit
// null is kept; an absent key stays absent.
func pick(args map[string]any, keys ...string) obj {
	o := obj{}
	for _, k := range keys {
		if v, ok := args[k]; ok {
			o = append(o, kv{k, v})
		}
	}
	return o
}

// objectOf splits a JSON object into ordered fields. Anything else is empty.
func objectOf(raw json.RawMessage) obj {
	d := json.NewDecoder(bytes.NewReader(raw))
	out := obj{}
	if t, err := d.Token(); err != nil || t != json.Delim('{') {
		return out
	}
	for d.More() {
		k, err := d.Token()
		if err != nil {
			return out
		}
		var v json.RawMessage
		if err := d.Decode(&v); err != nil {
			return out
		}
		key, _ := k.(string)
		out = out.set(key, v)
	}
	return out
}

func encodeJSON(v any) ([]byte, error) {
	var b bytes.Buffer
	if err := writeJSON(&b, v); err != nil {
		return nil, err
	}
	return b.Bytes(), nil
}

// pretty renders a value the way JSON.stringify(value, null, 2) does.
func pretty(v any) (string, error) {
	compact, err := encodeJSON(v)
	if err != nil {
		return "", err
	}
	var b bytes.Buffer
	if err := json.Indent(&b, bytes.TrimSpace(compact), "", "  "); err != nil {
		return "", err
	}
	return jsStyle(b.String()), nil
}

var stringOrFloat = regexp.MustCompile(`"(?:[^"\\]|\\.)*"|-?\d+(?:\.\d+(?:[eE][+-]?\d+)?|[eE][+-]?\d+)`)

var lineSeparators = strings.NewReplacer(`\\`, `\\`, `\u2028`, "\u2028", `\u2029`, "\u2029")

// jsStyle rewrites float literals such as 2.0 as 2, and leaves U+2028/2029
// unescaped, as JavaScript prints them.
func jsStyle(s string) string {
	return stringOrFloat.ReplaceAllStringFunc(s, func(m string) string {
		if strings.HasPrefix(m, `"`) {
			return lineSeparators.Replace(m)
		}
		f, err := strconv.ParseFloat(m, 64)
		if err != nil {
			return m
		}
		out, err := json.Marshal(f)
		if err != nil {
			return m
		}
		return string(out)
	})
}
