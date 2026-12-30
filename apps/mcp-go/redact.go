package main

import (
	"regexp"
	"strings"
)

var (
	bearerPattern = regexp.MustCompile(`(?i)\bBearer\s+[A-Za-z0-9._~+/=-]+`)
	hexPattern    = regexp.MustCompile(`(?i)\b[0-9a-f]{64}\b`)
)

// redactSecrets scrubs bearer tokens and token-shaped hex strings before
// logging. Pass the exact secrets you hold; the patterns catch the rest.
func redactSecrets(text string, secrets ...string) string {
	for _, s := range secrets {
		if s != "" {
			text = strings.ReplaceAll(text, s, "[redacted]")
		}
	}
	text = bearerPattern.ReplaceAllString(text, "Bearer [redacted]")
	return hexPattern.ReplaceAllString(text, "[redacted]")
}
