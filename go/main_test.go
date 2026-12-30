package main

import (
	"strings"
	"testing"
)

func TestHostValidation(t *testing.T) {
	allowed := map[string]bool{"127.0.0.1": true, "localhost": true, "studio.lan": true}
	if !isHostTrusted("localhost:5077", allowed) {
		t.Fatal("expected localhost:5077 to be trusted")
	}
	if !isHostTrusted("studio.lan:5077", allowed) {
		t.Fatal("expected studio.lan:5077 to be trusted")
	}
	if isHostTrusted("evil.example:5077", allowed) {
		t.Fatal("expected evil.example:5077 to be rejected")
	}
}

func TestTokenComparison(t *testing.T) {
	if !constantTimeTokenEq("abc-123", "abc-123") {
		t.Fatal("matching tokens should return true")
	}
	if constantTimeTokenEq("abc-123", "abc-124") || constantTimeTokenEq("short", "longer") {
		t.Fatal("mismatched tokens should return false")
	}
}

func TestWorkspaceSanitization(t *testing.T) {
	if ws, ok := sanitizeWorkspace(""); !ok || ws != "default" {
		t.Fatalf("expected default, got %q (%v)", ws, ok)
	}
	if ws, ok := sanitizeWorkspace("Gaming_TH-01"); !ok || ws != "gaming_th-01" {
		t.Fatalf("expected gaming_th-01, got %q (%v)", ws, ok)
	}
	if _, ok := sanitizeWorkspace("../escape"); ok {
		t.Fatal("path traversal must be rejected")
	}
}

func TestSRTFormatting(t *testing.T) {
	if got := formatSRTTimestamp(65.25); got != "00:01:05,250" {
		t.Fatalf("unexpected timestamp: %s", got)
	}
	srt := buildSRT([]SRTSegment{
		{Duration: 5.0, Text: "Hello"},
		{Duration: 3.5, Text: "   "},
		{Duration: 4.2, Text: "World"},
	})
	if !strings.Contains(srt, "1\n00:00:00,000 --> 00:00:05,000\nHello") ||
		!strings.Contains(srt, "2\n00:00:08,500 --> 00:00:12,700\nWorld") {
		t.Fatalf("unexpected SRT:\n%s", srt)
	}
}

func TestCostEstimator(t *testing.T) {
	est := estimateCost(4, 7, true, 1000, 0.05, 0.002, 0.18)
	if est.TotalSeconds != 28 || est.TotalUSD != 1.59 {
		t.Fatalf("unexpected estimate: %+v", est)
	}
}

func TestDirtyFlagInvalidation(t *testing.T) {
	p := Project{
		Final:   "final.mp4",
		SRTFile: "final.srt",
		Scenes: []Scene{
			{ID: "s1", Prompt: "keep", Narration: "old", File: "s1.mp4", Dub: "s1_dub.mp4"},
			{ID: "s2", Prompt: "keep", Narration: "same", File: "s2.mp4", Dub: "s2_dub.mp4"},
		},
	}
	dirty := applySceneUpdates(&p, []any{map[string]any{"id": "s1", "narration": "new"}})
	if !dirty || p.Final != "" || p.SRTFile != "" {
		t.Fatal("expected dirty project with cleared final/srt")
	}
	if p.Scenes[0].File != "s1.mp4" || p.Scenes[0].Dub != "" {
		t.Fatal("scene 1 should keep video and clear dub only")
	}
	if p.Scenes[1].Dub != "s2_dub.mp4" {
		t.Fatal("scene 2 should be untouched")
	}
}

func TestRangeHeaderParsing(t *testing.T) {
	if end, ok := parseUploadedEnd("bytes=0-2097151"); !ok || end != 2097152 {
		t.Fatalf("unexpected range end: %d (%v)", end, ok)
	}
	if _, ok := parseUploadedEnd("invalid"); ok {
		t.Fatal("invalid range should fail")
	}
}
