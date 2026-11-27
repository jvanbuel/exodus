package plan

import (
	"strings"
	"testing"

	"github.com/jvanbuel/exodus/internal/catalog"
	"github.com/jvanbuel/exodus/internal/scan"
	"github.com/jvanbuel/exodus/internal/state"
)

func TestBuildPhasesChoicesAndProgress(t *testing.T) {
	cat := catalog.Default()
	rep := &scan.Report{Root: "/x", Hits: []scan.Hit{
		{VendorID: "aws", Count: 1, Evidence: []scan.Evidence{{Kind: scan.KindTerraform, Detail: "terraform provider aws", File: "main.tf", Line: 3}}},
		{VendorID: "google-fonts", Count: 1},
	}}
	scan.SortHits(cat, rep.Hits)
	st, _ := state.Load(t.TempDir())
	st.SetAlternative("aws", "hetzner")
	st.SetStatus("slack", state.InProgress) // migrated: no longer in the report

	p := Build(cat, rep, st)
	if len(p.Phases) != 3 || p.Phases[0].Number != 1 || p.Phases[2].Number != 3 {
		t.Fatalf("unexpected phases: %+v", p.Phases)
	}
	var aws, slack *Item
	for _, it := range p.Items() {
		switch it.VendorID {
		case "aws":
			aws = it
		case "slack":
			slack = it
		}
	}
	if aws == nil || aws.AltID != "hetzner" {
		t.Fatalf("saved choice not applied: %+v", aws)
	}
	if slack == nil || !slack.Gone || !slack.Done() {
		t.Fatalf("migrated vendor should be gone+done: %+v", slack)
	}
	if done, total := p.Progress(); done != 1 || total != 3 {
		t.Errorf("progress = %d/%d, want 1/3", done, total)
	}
	md := p.Markdown(cat)
	for _, want := range []string{"Phase 1", "Hetzner", "exodus migrate terraform-scaffold --vendor aws --to hetzner", "`main.tf:3`"} {
		if !strings.Contains(md, want) {
			t.Errorf("markdown missing %q", want)
		}
	}
}
