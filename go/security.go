package main

import (
	"crypto/subtle"
	"os"
	"path/filepath"
	"sort"
	"strings"
)

func trustedHosts() map[string]bool {
	allowed := map[string]bool{
		"127.0.0.1": true,
		"localhost": true,
		"::1":       true,
		"[::1]":     true,
	}
	if extra := os.Getenv("TRUSTED_HOSTS"); extra != "" {
		for _, item := range strings.Split(extra, ",") {
			h := strings.ToLower(strings.TrimSpace(item))
			if h != "" {
				allowed[h] = true
			}
		}
	}
	return allowed
}

func normalizeHost(raw string) string {
	s := strings.ToLower(strings.TrimSpace(raw))
	if strings.HasPrefix(s, "[") {
		if end := strings.Index(s, "]"); end != -1 {
			return s[:end+1]
		}
		return s
	}
	if idx := strings.Index(s, ":"); idx != -1 {
		return s[:idx]
	}
	return s
}

func isHostTrusted(raw string, allowed map[string]bool) bool {
	return allowed[normalizeHost(raw)] || allowed[strings.ToLower(strings.TrimSpace(raw))]
}

func constantTimeTokenEq(a, b string) bool {
	return len(a) == len(b) && subtle.ConstantTimeCompare([]byte(a), []byte(b)) == 1
}

func sanitizeWorkspace(raw string) (string, bool) {
	name := strings.TrimSpace(raw)
	if name == "" {
		return "default", true
	}
	if len(name) > 40 {
		return "", false
	}
	for _, r := range name {
		isAlnum := (r >= 'a' && r <= 'z') || (r >= 'A' && r <= 'Z') || (r >= '0' && r <= '9')
		if !isAlnum && r != '-' && r != '_' {
			return "", false
		}
	}
	return strings.ToLower(name), true
}

func workspaceDir(dataRoot, ws string) string {
	if ws == "default" {
		return dataRoot
	}
	return filepath.Join(dataRoot, "workspaces", ws)
}

func listWorkspaces(dataRoot string) []string {
	seen := map[string]bool{"default": true}
	entries, err := os.ReadDir(filepath.Join(dataRoot, "workspaces"))
	if err == nil {
		for _, e := range entries {
			if e.IsDir() {
				if clean, ok := sanitizeWorkspace(e.Name()); ok {
					seen[clean] = true
				}
			}
		}
	}
	out := make([]string, 0, len(seen))
	for k := range seen {
		out = append(out, k)
	}
	sort.Strings(out)
	return out
}
