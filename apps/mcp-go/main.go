// breadboard-mcp: MCP server for breadboard, over stdio (default, one local
// user) or stateless Streamable HTTP (multi-user, bearer auth per request).
// It is a port of apps/mcp (TypeScript) and keeps its tool surface.
package main

import (
	"context"
	"errors"
	"fmt"
	"os"
	"os/signal"
	"syscall"
)

func main() {
	settings, err := loadSettings(os.Args[1:])
	if errors.Is(err, errHelp) {
		fmt.Println(usage)
		return
	}
	if err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(2)
	}

	ctx, stop := signal.NotifyContext(context.Background(), syscall.SIGINT, syscall.SIGTERM)
	defer stop()

	app := newApp()
	if settings.mode == modeHTTP {
		err = runHTTP(ctx, app, loadAPIConfig(false), settings.http)
	} else {
		err = runStdio(ctx, app, loadAPIConfig(true), os.Stdin, os.Stdout)
	}
	app.stopBackgroundWork()
	if err != nil {
		fmt.Fprintf(os.Stderr, "breadboard-mcp: %s\n", redactSecrets(err.Error()))
		os.Exit(1)
	}
}
