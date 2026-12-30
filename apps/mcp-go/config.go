package main

import (
	"errors"
	"fmt"
	"math"
	"os"
	"path/filepath"
	"regexp"
	"strconv"
	"strings"
	"time"
)

const (
	modeStdio     = "stdio"
	modeHTTP      = "http"
	defaultServer = "https://breadboard.breadway.dev"
	miB           = 1024 * 1024
)

const usage = `breadboard-mcp [--http|--stdio] [--host <addr>] [--port <n>]

  --http        serve MCP over Streamable HTTP (multi-user, bearer auth)
  --stdio       serve MCP over stdio (default; one local user)
  --host <a>    HTTP bind address (default 127.0.0.1, env BREADBOARD_MCP_HOST)
  --port <n>    HTTP port, 0 picks a free one (default 7408, env BREADBOARD_MCP_PORT)

HTTP mode reads BREADBOARD_SERVER for the breadboard API origin and never
uses BREADBOARD_TOKEN: every request must send its own Authorization header.`

var errHelp = errors.New("help requested")

type apiConfig struct {
	server string
	// token and agent are only set in stdio mode. HTTP mode resolves both per
	// caller.
	token string
	agent string
}

type httpSettings struct {
	host                    string
	port                    int
	maxBodyBytes            int64
	ratePerMinute           int
	rateBurst               int
	authAttemptsPerMinute   int
	authAttemptsBurst       int
	sourceAttemptsPerMinute int
	sourceAttemptsBurst     int
	maxConcurrent           int
	maxConcurrentPerUser    int
	authCache               time.Duration
	negativeCache           time.Duration
	maxWait                 time.Duration
	trustProxy              bool
}

type settings struct {
	mode string
	http httpSettings
}

func strEnv(names ...string) string {
	for _, name := range names {
		if v := strings.TrimSpace(os.Getenv(name)); v != "" {
			return v
		}
	}
	return ""
}

func configHome() string {
	if v, ok := os.LookupEnv("XDG_CONFIG_HOME"); ok {
		return v
	}
	home, _ := os.UserHomeDir()
	return filepath.Join(home, ".config")
}

var (
	tomlServer = regexp.MustCompile(`(?m)^\s*server\s*=\s*"([^"]+)"`)
	tomlToken  = regexp.MustCompile(`(?m)^\s*token\s*=\s*"([^"]+)"`)
	tomlAgent  = regexp.MustCompile(`(?m)^\s*agent\s*=\s*"([^"]+)"`)
)

// loadAPIConfig reads the API client config. allowLocalToken is false in HTTP
// mode: a hosted server must never fall back to a token from its own
// environment or from the operator's cli.toml.
func loadAPIConfig(allowLocalToken bool) apiConfig {
	server := strEnv("BREADBOARD_SERVER")
	if !allowLocalToken {
		if server == "" {
			server = defaultServer
		}
		return apiConfig{server: server}
	}
	token := os.Getenv("BREADBOARD_TOKEN")
	agent := ""
	if raw, err := os.ReadFile(filepath.Join(configHome(), "breadboard", "cli.toml")); err == nil {
		match := func(re *regexp.Regexp) string {
			if m := re.FindSubmatch(raw); m != nil {
				return string(m[1])
			}
			return ""
		}
		if server == "" {
			server = match(tomlServer)
		}
		if token == "" {
			token = match(tomlToken)
		}
		agent = strings.TrimSpace(match(tomlAgent))
	}
	if server == "" {
		server = defaultServer
	}
	if v := strEnv("BREADBOARD_AGENT"); v != "" {
		agent = v
	}
	return apiConfig{server: server, token: token, agent: agent}
}

func parseNumber(raw string) (float64, bool) {
	raw = strings.TrimSpace(raw)
	if raw == "" {
		return 0, true
	}
	if n, err := strconv.ParseInt(raw, 0, 64); err == nil {
		return float64(n), true
	}
	f, err := strconv.ParseFloat(raw, 64)
	if err != nil || math.IsNaN(f) || math.IsInf(f, 0) {
		return 0, false
	}
	return f, true
}

func loadSettings(argv []string) (settings, error) {
	var out settings
	var mode, host, port string
	var hostSet, portSet bool

	next := func(i *int) (string, bool) {
		*i++
		if *i < len(argv) {
			return argv[*i], true
		}
		return "", false
	}
	for i := 0; i < len(argv); i++ {
		arg := argv[i]
		switch {
		case arg == "--http":
			mode = modeHTTP
		case arg == "--stdio":
			mode = modeStdio
		case arg == "--host":
			host, hostSet = next(&i)
		case strings.HasPrefix(arg, "--host="):
			host, hostSet = strings.TrimPrefix(arg, "--host="), true
		case arg == "--port":
			v, ok := next(&i)
			if !ok {
				v = "missing"
			}
			port, portSet = v, true
		case strings.HasPrefix(arg, "--port="):
			port, portSet = strings.TrimPrefix(arg, "--port="), true
		case arg == "--help" || arg == "-h":
			return out, errHelp
		default:
			return out, fmt.Errorf("unknown argument '%s'\n\n%s", arg, usage)
		}
	}

	envMode := strings.ToLower(strEnv("BREADBOARD_MCP_TRANSPORT", "MCP_TRANSPORT"))
	if mode == "" && envMode != "" {
		if envMode != modeHTTP && envMode != modeStdio {
			return out, fmt.Errorf("MCP transport must be 'http' or 'stdio', got '%s'", envMode)
		}
		mode = envMode
	}
	if mode == "" {
		mode = modeStdio
	}

	var envErr error
	intEnv := func(name string, fallback int) int {
		raw := strEnv(name)
		if raw == "" {
			return fallback
		}
		v, ok := parseNumber(raw)
		if !ok || v < 0 || v > math.MaxInt32 {
			if envErr == nil {
				envErr = fmt.Errorf("%s must be a non-negative number, got '%s'", name, os.Getenv(name))
			}
			return fallback
		}
		return int(v)
	}

	resolvedPort := 0
	if portSet {
		v, ok := parseNumber(port)
		if !ok || v != math.Trunc(v) || v < 0 || v > 65535 {
			return out, fmt.Errorf("port must be an integer between 0 and 65535, got '%s'", port)
		}
		resolvedPort = int(v)
	} else {
		resolvedPort = intEnv("BREADBOARD_MCP_PORT", 7408)
		if envErr == nil && resolvedPort > 65535 {
			return out, fmt.Errorf("port must be an integer between 0 and 65535, got '%d'", resolvedPort)
		}
	}

	if !hostSet {
		host = strEnv("BREADBOARD_MCP_HOST")
		if host == "" {
			host = "127.0.0.1"
		}
	}
	trust := strings.ToLower(strEnv("BREADBOARD_MCP_TRUST_PROXY"))
	millis := func(n int) time.Duration { return time.Duration(n) * time.Millisecond }

	out = settings{mode: mode, http: httpSettings{
		host: host,
		port: resolvedPort,
		// The artifact route accepts 72 MiB of base64 (a 50 MiB decoded CI
		// log). 80 MiB carries that plus JSON-RPC overhead.
		maxBodyBytes:            int64(intEnv("BREADBOARD_MCP_MAX_BODY_BYTES", 80*miB)),
		ratePerMinute:           intEnv("BREADBOARD_MCP_RATE_PER_MIN", 120),
		rateBurst:               intEnv("BREADBOARD_MCP_RATE_BURST", 60),
		authAttemptsPerMinute:   intEnv("BREADBOARD_MCP_AUTH_ATTEMPTS_PER_MIN", 300),
		authAttemptsBurst:       intEnv("BREADBOARD_MCP_AUTH_ATTEMPTS_BURST", 100),
		sourceAttemptsPerMinute: intEnv("BREADBOARD_MCP_SOURCE_ATTEMPTS_PER_MIN", 60),
		sourceAttemptsBurst:     intEnv("BREADBOARD_MCP_SOURCE_ATTEMPTS_BURST", 30),
		maxConcurrent:           max(1, intEnv("BREADBOARD_MCP_MAX_CONCURRENT", 8)),
		maxConcurrentPerUser:    max(1, intEnv("BREADBOARD_MCP_MAX_CONCURRENT_PER_USER", 4)),
		authCache:               millis(intEnv("BREADBOARD_MCP_AUTH_CACHE_MS", 30_000)),
		negativeCache:           millis(intEnv("BREADBOARD_MCP_NEGATIVE_CACHE_MS", 5_000)),
		maxWait:                 millis(max(1_000, intEnv("BREADBOARD_MCP_HTTP_MAX_WAIT_MS", 25_000))),
		trustProxy:              trust == "1" || trust == "true" || trust == "yes" || trust == "on",
	}}
	return out, envErr
}
