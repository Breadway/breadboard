package main

// One schema definition per tool drives both tools/list and argument
// validation. The JSON and the error text mirror what the TypeScript server
// (zod) produced, and unknown keys are dropped as zod dropped them.

import (
	"fmt"
	"math"
	"slices"
	"strings"
)

const maxSafeInteger = 9007199254740991

type schema struct {
	kind     string // string, number, integer, boolean, array, object, timeout
	desc     string
	enum     []string
	nullable bool
	min      *float64
	max      *float64
	above    *float64 // exclusive minimum
	items    *schema
	fields   []field
}

type field struct {
	name     string
	s        schema
	required bool
}

func str() schema     { return schema{kind: "string"} }
func num() schema     { return schema{kind: "number"} }
func boolean() schema { return schema{kind: "boolean"} }

func integer() schema {
	return schema{kind: "integer"}.atLeast(-maxSafeInteger).atMost(maxSafeInteger)
}
func oneOf(values ...string) schema { return schema{kind: "string", enum: values} }
func arrayOf(items schema) schema   { return schema{kind: "array", items: &items} }
func object(f ...field) schema      { return schema{kind: "object", fields: f} }

func (s schema) d(text string) schema      { s.desc = text; return s }
func (s schema) orNull() schema            { s.nullable = true; return s }
func (s schema) atLeast(v float64) schema  { s.min = &v; return s }
func (s schema) atMost(v float64) schema   { s.max = &v; return s }
func (s schema) moreThan(v float64) schema { s.above, s.min = &v, nil; return s }

func req(name string, s schema) field { return field{name, s, true} }
func opt(name string, s schema) field { return field{name, s, false} }

// partial makes every field optional.
func partial(s schema) schema {
	fields := slices.Clone(s.fields)
	for i := range fields {
		fields[i].required = false
	}
	s.fields = fields
	return s
}

func (s schema) document() obj {
	o := obj{}
	if s.desc != "" {
		o = append(o, kv{"description", s.desc})
	}
	if s.kind == "timeout" {
		return append(o, kv{"anyOf", []obj{
			{{"type", "number"}, {"minimum", *s.min}, {"maximum", *s.max}},
			{{"type", "string"}, {"const", "inf"}},
		}})
	}
	if s.nullable {
		o = append(o, kv{"type", []string{s.kind, "null"}})
	} else {
		o = append(o, kv{"type", s.kind})
	}
	if s.enum != nil {
		o = append(o, kv{"enum", s.enum})
	}
	if s.above != nil {
		o = append(o, kv{"exclusiveMinimum", *s.above})
	}
	if s.min != nil {
		o = append(o, kv{"minimum", *s.min})
	}
	if s.max != nil {
		o = append(o, kv{"maximum", *s.max})
	}
	if s.items != nil {
		o = append(o, kv{"items", s.items.document()})
	}
	if s.kind == "object" {
		props, required := obj{}, []string{}
		for _, f := range s.fields {
			props = append(props, kv{f.name, f.s.document()})
			if f.required {
				required = append(required, f.name)
			}
		}
		o = append(o, kv{"properties", props})
		if len(required) > 0 {
			o = append(o, kv{"required", required})
		}
	}
	return o
}

func typeName(v any, present bool) string {
	if !present {
		return "undefined"
	}
	switch v.(type) {
	case nil:
		return "null"
	case string:
		return "string"
	case float64:
		return "number"
	case bool:
		return "boolean"
	case []any:
		return "array"
	}
	return "object"
}

type validator struct{ problems []string }

func (v *validator) fail(path, format string, args ...any) {
	msg := fmt.Sprintf(format, args...)
	if path != "" {
		msg += " at " + path
	}
	v.problems = append(v.problems, msg)
}

func (v *validator) bounds(s schema, n float64, path string) {
	if s.above != nil && n <= *s.above {
		v.fail(path, "Too small: expected number to be >%s", formatNumber(*s.above))
	}
	if s.min != nil && n < *s.min {
		v.fail(path, "Too small: expected number to be >=%s", formatNumber(*s.min))
	}
	if s.max != nil && n > *s.max {
		v.fail(path, "Too big: expected number to be <=%s", formatNumber(*s.max))
	}
}

func (v *validator) check(s schema, value any, present bool, path string) any {
	if present && value == nil && s.nullable {
		return nil
	}
	wrong := func(expected string) {
		v.fail(path, "Invalid input: expected %s, received %s", expected, typeName(value, present))
	}
	if s.enum != nil {
		if t, ok := value.(string); !ok || !slices.Contains(s.enum, t) {
			v.fail(path, `Invalid option: expected one of "%s"`, strings.Join(s.enum, `"|"`))
		}
		return value
	}
	switch s.kind {
	case "string":
		if _, ok := value.(string); !ok {
			wrong("string")
		}
	case "boolean":
		if _, ok := value.(bool); !ok {
			wrong("boolean")
		}
	case "number", "integer":
		n, ok := value.(float64)
		switch {
		case !ok:
			wrong("number")
		case s.kind == "integer" && n != math.Trunc(n):
			v.fail(path, "Invalid input: expected int, received number")
		default:
			v.bounds(s, n, path)
		}
	case "timeout":
		if n, ok := value.(float64); ok {
			v.bounds(s, n, path)
		} else if value != "inf" {
			v.fail(path, "Invalid input")
		}
	case "array":
		items, ok := value.([]any)
		if !ok {
			wrong("array")
			return value
		}
		out := make([]any, len(items))
		for i, item := range items {
			out[i] = v.check(*s.items, item, true, fmt.Sprintf("%s[%d]", path, i))
		}
		return out
	case "object":
		m, ok := value.(map[string]any)
		if !ok {
			wrong("object")
			return value
		}
		out := map[string]any{}
		for _, f := range s.fields {
			fieldPath := f.name
			if path != "" {
				fieldPath = path + "." + f.name
			}
			item, has := m[f.name]
			if !has && !f.required {
				continue
			}
			out[f.name] = v.check(f.s, item, has, fieldPath)
		}
		return out
	}
	return value
}

// validate returns the arguments with undeclared keys removed.
func validate(tool string, s schema, arguments any) (map[string]any, error) {
	if arguments == nil {
		arguments = map[string]any{}
	}
	v := &validator{}
	out := v.check(s, arguments, true, "")
	if len(v.problems) > 0 {
		return nil, fmt.Errorf("MCP error -32602: Input validation error: Invalid arguments for tool %s: %s",
			tool, strings.Join(v.problems, "\n"))
	}
	m, _ := out.(map[string]any)
	return m, nil
}
