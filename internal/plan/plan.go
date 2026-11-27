// Package plan turns a scan report into a phased migration plan.
package plan

import (
	"fmt"
	"sort"
	"strings"
	"time"

	"github.com/jvanbuel/exodus/internal/catalog"
	"github.com/jvanbuel/exodus/internal/scan"
	"github.com/jvanbuel/exodus/internal/state"
)

// PhaseTitles names the three migration phases.
var PhaseTitles = map[int]string{
	1: "Quick wins — web assets, analytics & desktop apps",
	2: "SaaS, collaboration & developer services",
	3: "Infrastructure, data & hosting",
}

// Item is one vendor to migrate away from.
type Item struct {
	Vendor      *catalog.Vendor        `json:"-"`
	VendorID    string                 `json:"vendor"`
	VendorName  string                 `json:"vendor_name"`
	Category    string                 `json:"category"`
	Difficulty  catalog.Difficulty     `json:"difficulty"`
	Alternative *catalog.Alternative   `json:"-"`
	AltID       string                 `json:"alternative"`
	AltName     string                 `json:"alternative_name"`
	Options     []*catalog.Alternative `json:"-"`
	Status      state.Status           `json:"status"`
	Evidence    []scan.Evidence        `json:"evidence"`
	EvidenceN   int                    `json:"evidence_count"`
	Steps       []string               `json:"steps"`
	Automations []string               `json:"automations,omitempty"`
	Notes       string                 `json:"notes,omitempty"`
	Phase       int                    `json:"phase"`
	// Gone is true when a vendor recorded in the state is no longer detected.
	Gone bool `json:"no_longer_detected,omitempty"`
}

// Done reports whether the item counts as migrated.
func (it *Item) Done() bool {
	return it.Status == state.Done || it.Status == state.Skipped || it.Gone
}

// Phase groups items.
type Phase struct {
	Number int     `json:"number"`
	Title  string  `json:"title"`
	Items  []*Item `json:"items"`
}

// Plan is the full migration plan.
type Plan struct {
	Root        string    `json:"root"`
	GeneratedAt time.Time `json:"generated_at"`
	Phases      []*Phase  `json:"phases"`
}

// Build assembles a plan from a report and saved choices.
func Build(cat *catalog.Catalog, rep *scan.Report, st *state.State) *Plan {
	p := &Plan{Root: rep.Root, GeneratedAt: time.Now().UTC()}
	byPhase := map[int]*Phase{}
	for _, h := range rep.Hits {
		v, ok := cat.Vendor(h.VendorID)
		if !ok {
			continue
		}
		it := NewItem(cat, v, st)
		it.Evidence = h.Evidence
		it.EvidenceN = h.Count
		ph, ok := byPhase[it.Phase]
		if !ok {
			ph = &Phase{Number: it.Phase, Title: PhaseTitles[it.Phase]}
			byPhase[it.Phase] = ph
		}
		ph.Items = append(ph.Items, it)
	}
	// Vendors the user has worked on that are no longer detected: migrated.
	if st != nil {
		ids := make([]string, 0, len(st.Choices))
		for id := range st.Choices {
			ids = append(ids, id)
		}
		sort.Strings(ids)
		for _, id := range ids {
			v, ok := cat.Vendor(id)
			if _, found := rep.Hit(id); found || !ok {
				continue
			}
			if st.Get(id).Status == state.Todo {
				continue
			}
			it := NewItem(cat, v, st)
			it.Gone = true
			ph, ok := byPhase[it.Phase]
			if !ok {
				ph = &Phase{Number: it.Phase, Title: PhaseTitles[it.Phase]}
				byPhase[it.Phase] = ph
			}
			ph.Items = append(ph.Items, it)
		}
	}
	for _, ph := range byPhase {
		sort.SliceStable(ph.Items, func(i, j int) bool {
			a, b := ph.Items[i], ph.Items[j]
			if a.Difficulty.Rank() != b.Difficulty.Rank() {
				return a.Difficulty.Rank() < b.Difficulty.Rank()
			}
			return a.VendorName < b.VendorName
		})
		p.Phases = append(p.Phases, ph)
	}
	sort.Slice(p.Phases, func(i, j int) bool { return p.Phases[i].Number < p.Phases[j].Number })
	return p
}

// NewItem resolves a vendor plus saved choice into a plan item.
func NewItem(cat *catalog.Catalog, v *catalog.Vendor, st *state.State) *Item {
	ch := state.Choice{Status: state.Todo}
	if st != nil {
		ch = st.Get(v.ID)
	}
	opts := cat.AlternativesFor(v)
	var alt *catalog.Alternative
	if ch.Alternative != "" {
		alt, _ = cat.Alternative(ch.Alternative)
	}
	if alt == nil && len(opts) > 0 {
		alt = opts[0]
	}
	it := &Item{
		Vendor: v, VendorID: v.ID, VendorName: v.Name, Category: v.Category,
		Difficulty: v.Difficulty, Alternative: alt, Options: opts, Status: ch.Status,
		Steps: v.Steps, Automations: v.Automations, Notes: v.Notes,
		Phase: cat.Category(v.Category).Phase,
	}
	if alt != nil {
		it.AltID, it.AltName = alt.ID, alt.Name
	}
	return it
}

// Items returns all items in plan order.
func (p *Plan) Items() []*Item {
	var out []*Item
	for _, ph := range p.Phases {
		out = append(out, ph.Items...)
	}
	return out
}

// Progress returns done (incl. skipped) and total counts.
func (p *Plan) Progress() (done, total int) {
	for _, it := range p.Items() {
		total++
		if it.Done() {
			done++
		}
	}
	return
}

func statusBox(it *Item) string {
	switch it.Status {
	case state.Done:
		return "[x]"
	case state.InProgress:
		return "[~]"
	case state.Skipped:
		return "[-]"
	}
	if it.Gone {
		return "[x]"
	}
	return "[ ]"
}

// Markdown renders the plan as a Markdown document.
func (p *Plan) Markdown(cat *catalog.Catalog) string {
	var b strings.Builder
	done, total := p.Progress()
	fmt.Fprintf(&b, "# Exodus migration plan\n\n")
	fmt.Fprintf(&b, "_Generated %s for `%s` — %d/%d vendors migrated._\n\n", p.GeneratedAt.Format("2006-01-02"), p.Root, done, total)
	if total == 0 {
		b.WriteString("No US vendors detected. 🎉\n")
		return b.String()
	}
	b.WriteString("## Overview\n\n| | Vendor | Category | Difficulty | Proposed alternative | Automation |\n|---|---|---|---|---|---|\n")
	for _, it := range p.Items() {
		alt := "—"
		if it.Alternative != nil {
			alt = fmt.Sprintf("%s (%s)", it.Alternative.Name, it.Alternative.Country)
		}
		auto := "—"
		if len(it.Automations) > 0 {
			auto = "`" + strings.Join(it.Automations, "`, `") + "`"
		}
		fmt.Fprintf(&b, "| %s | %s | %s | %s | %s | %s |\n", statusBox(it), it.VendorName, cat.Category(it.Category).Name, it.Difficulty, alt, auto)
	}
	b.WriteString("\n")
	for _, ph := range p.Phases {
		fmt.Fprintf(&b, "## Phase %d — %s\n\n", ph.Number, ph.Title)
		for _, it := range ph.Items {
			fmt.Fprintf(&b, "### %s %s → %s\n\n", statusBox(it), it.VendorName, orDash(it.AltName))
			if it.Gone {
				fmt.Fprintf(&b, "**Difficulty:** %s · ✅ no longer detected\n\n", it.Difficulty)
			} else {
				fmt.Fprintf(&b, "**Difficulty:** %s · **Detected via:** %d signal(s)\n\n", it.Difficulty, it.EvidenceN)
			}
			for i, e := range it.Evidence {
				if i == 5 {
					fmt.Fprintf(&b, "- … and %d more\n", it.EvidenceN-5)
					break
				}
				loc := e.Location()
				if loc != "" {
					loc = " — `" + loc + "`"
				}
				fmt.Fprintf(&b, "- %s%s\n", e.Detail, loc)
			}
			b.WriteString("\n")
			if it.Notes != "" {
				fmt.Fprintf(&b, "> %s\n\n", it.Notes)
			}
			if it.Alternative != nil {
				a := it.Alternative
				fmt.Fprintf(&b, "**%s** (%s, %s) — %s %s\n\n", a.Name, a.Country, a.Region(), a.Description, a.URL)
			}
			if len(it.Options) > 1 {
				var others []string
				for _, o := range it.Options {
					if it.Alternative == nil || o.ID != it.Alternative.ID {
						others = append(others, fmt.Sprintf("%s (%s)", o.Name, o.Country))
					}
				}
				fmt.Fprintf(&b, "Other options: %s\n\n", strings.Join(others, ", "))
			}
			if len(it.Steps) > 0 {
				b.WriteString("Steps:\n\n")
				for i, s := range it.Steps {
					fmt.Fprintf(&b, "%d. %s\n", i+1, s)
				}
				b.WriteString("\n")
			}
			for _, a := range it.Automations {
				to := ""
				if it.AltID != "" {
					to = " --to " + it.AltID
				}
				fmt.Fprintf(&b, "```sh\nexodus migrate %s --vendor %s%s          # dry run\nexodus migrate %s --vendor %s%s --apply\n```\n\n", a, it.VendorID, to, a, it.VendorID, to)
			}
		}
	}
	return b.String()
}

func orDash(s string) string {
	if s == "" {
		return "—"
	}
	return s
}
