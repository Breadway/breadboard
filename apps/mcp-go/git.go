package main

import (
	"bytes"
	"context"
	"errors"
	"fmt"
	"os/exec"
	"strings"
	"time"
)

// Git metadata for commit attribution. It is never best-effort: silently
// recording null rewrite metadata defeats the feature, so any failure is an
// error naming the path and reason.

type commitMetadata struct{ sha, treeSHA, patchID string }

const gitOutputLimit = 32 * miB

type cappedBuffer struct{ bytes.Buffer }

func (b *cappedBuffer) Write(p []byte) (int, error) {
	if b.Len()+len(p) > gitOutputLimit {
		return 0, errors.New("git output exceeded the buffer limit")
	}
	return b.Buffer.Write(p)
}

func runGit(input string, args ...string) (stdout, reason string, ok bool) {
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	cmd := exec.CommandContext(ctx, "git", args...)
	var out, errOut cappedBuffer
	cmd.Stdout, cmd.Stderr = &out, &errOut
	cmd.Stdin = strings.NewReader(input)
	err := cmd.Run()
	stdout = strings.TrimSpace(out.String())
	stderr := strings.TrimSpace(errOut.String())
	var exit *exec.ExitError
	switch {
	case ctx.Err() != nil:
		reason = "git timed out"
	case err != nil && !errors.As(err, &exit):
		reason = err.Error()
	case stderr != "":
		reason = stderr
	case err != nil:
		reason = fmt.Sprintf("git exited with status %d", exit.ExitCode())
	}
	return stdout, reason, err == nil
}

func firstField(s string) string {
	if f := strings.Fields(s); len(f) > 0 {
		return f[0]
	}
	return ""
}

func orElse(a, b string) string {
	if a != "" {
		return a
	}
	return b
}

// resolveCommitMetadata resolves a commit in a real work tree to its full SHA,
// tree and stable patch id.
func resolveCommitMetadata(workdir, sha string) (commitMetadata, error) {
	var none commitMetadata
	path := strings.TrimSpace(workdir)
	if path == "" {
		return none, errors.New("workdir is empty")
	}

	out, reason, ok := runGit("", "-C", path, "rev-parse", "--is-inside-work-tree")
	if !ok || out != "true" {
		return none, fmt.Errorf("workdir is not a git work tree: %s (%s)", path, orElse(reason, "not a git repository"))
	}
	out, reason, ok = runGit("", "-C", path, "rev-parse", "--verify", sha+"^{commit}")
	full := firstField(out)
	if !ok || full == "" {
		return none, fmt.Errorf("commit %s does not resolve in %s (%s)", sha, path, orElse(reason, "unknown revision"))
	}
	out, reason, ok = runGit("", "-C", path, "rev-parse", full+"^{tree}")
	tree := firstField(out)
	if !ok || tree == "" {
		return none, fmt.Errorf("could not read the tree of commit %s in %s (%s)", sha, path, orElse(reason, "no tree"))
	}
	// `git show` is empty for a merge commit, so patch-id has no stable value
	// there. Refuse rather than record a partial attribution.
	patch, reason, ok := runGit("", "-C", path, "show", "--no-color", "--pretty=format:", full)
	if !ok {
		return none, fmt.Errorf("could not read commit %s in %s (%s)", sha, path, orElse(reason, "git show failed"))
	}
	out, reason, ok = runGit(patch, "-C", path, "patch-id", "--stable")
	patchID := firstField(out)
	if !ok || patchID == "" {
		return none, fmt.Errorf("could not compute patch id for commit %s in %s (%s)", sha, path, orElse(reason, "no patch id"))
	}
	return commitMetadata{sha: full, treeSHA: tree, patchID: patchID}, nil
}
