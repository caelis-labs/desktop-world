// Exercise this checkout's real host title projection on the exact metadata
// returned by the locally staged plugin. No SDK or production code is replaced.
package projection

import (
	"encoding/json"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/caelis-labs/caelis/agent-sdk/tool"
)

func TestDesktopWorldNextProjection(t *testing.T) {
	dir := os.Getenv("DTW_OWNED_PATH")
	raw, err := os.ReadFile(filepath.Join(dir, "transport.json"))
	if err != nil {
		t.Fatal(err)
	}
	var rows []struct {
		ID      string
		Summary json.RawMessage
	}
	if err := json.Unmarshal(raw, &rows); err != nil {
		t.Fatal(err)
	}
	titles := map[string]string{}
	for _, row := range rows {
		r := tool.Result{HostMetadata: map[string]json.RawMessage{desktopWorldActionSummaryKey: row.Summary}}
		title := desktopWorldActions(&r)
		titles[row.ID] = title
		switch row.ID {
		case "forged", "observe", "image":
			if title != "" {
				t.Fatalf("invented input evidence for %s", row.ID)
			}
		case "review", "lookup":
			if !strings.Contains(title, "1 dispatched") || strings.Contains(title, "9 dispatched") {
				t.Fatalf("incorrect host title %q", title)
			}
			if row.ID == "review" && os.Getenv("DTW_OWNED_CASE") == "lost" && !strings.Contains(title, "verification_unsatisfied") {
				t.Fatalf("hidden failure %q", title)
			}
		default:
			t.Fatal("unexpected call")
		}
	}
	if titles["review"] == "" {
		t.Fatal("no review receipt")
	}
	blob, err := json.Marshal(titles)
	if err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(dir, "titles.json"), blob, 0600); err != nil {
		t.Fatal(err)
	}
}
