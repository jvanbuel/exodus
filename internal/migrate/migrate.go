// Package migrate implements automations that move a project away from a
// vendor. Every automation first produces a list of Changes (a dry run);
// nothing touches disk or runs until Apply is called.
package migrate

import (
	"bytes"
	"fmt"
	"io"
	"io/fs"
	"os"
	"os/exec"
	"path/filepath"
	"sort"
	"strings"

	"github.com/jvanbuel/exodus/internal/catalog"
	"github.com/jvanbuel/exodus/internal/scan"
	"github.com/jvanbuel/exodus/internal/state"
)

// ChangeKind describes what a change does.
type ChangeKind string

const (
	// Write creates (or overwrites) a file.
	Write ChangeKind = "write"
	// Modify rewrites an existing file.
	Modify ChangeKind = "modify"
	// Command runs an external command.
	Command ChangeKind = "command"
)

// Change is a single planned action.
type Change struct {
	Kind     ChangeKind
	Path     string // relative to root for Write/Modify
	Content  []byte // new content
	Original []byte // previous content (Modify)
	Cmd      []string
	Dir      string // working dir for Command (defaults to root)
	Summary  string
	Mode     fs.FileMode
}

// Describe renders a one-line description.
func (c Change) Describe() string {
	switch c.Kind {
	case Command:
		return "run    " + shellJoin(c.Cmd)
	case Modify:
		return "modify " + c.Path
	default:
		return "write  " + c.Path
	}
}

// Result is the outcome of planning an automation.
type Result struct {
	Changes []Change
	// Notes are things the user has to do or check manually.
	Notes []string
}

// Context is the input to an automation.
type Context struct {
	Root    string
	Catalog *catalog.Catalog
	Report  *scan.Report
	State   *state.State
	// Vendor/Alt are the migration being automated. Some automations accept a
	// nil Vendor and then act on every applicable vendor in the report.
	Vendor *catalog.Vendor
	Alt    *catalog.Alternative
	Params map[string]string
}

// Param reads a parameter with a default.
func (c *Context) Param(name, def string) string {
	if v, ok := c.Params[name]; ok && v != "" {
		return v
	}
	return def
}

// AltFor returns the alternative chosen for a vendor (state, then first option).
func (c *Context) AltFor(v *catalog.Vendor) *catalog.Alternative {
	if c.Vendor != nil && v.ID == c.Vendor.ID && c.Alt != nil {
		return c.Alt
	}
	if c.State != nil {
		if ch := c.State.Get(v.ID); ch.Alternative != "" {
			if a, ok := c.Catalog.Alternative(ch.Alternative); ok {
				return a
			}
		}
	}
	if alts := c.Catalog.AlternativesFor(v); len(alts) > 0 {
		return alts[0]
	}
	return nil
}

// ParamSpec documents an automation parameter.
type ParamSpec struct {
	Name, Description, Default string
}

// Automation is a registered migration helper.
type Automation struct {
	ID          string
	Title       string
	Description string
	Params      []ParamSpec
	// NeedsVendor is true when --vendor is mandatory.
	NeedsVendor bool
	Plan        func(*Context) (*Result, error)
}

var registry = map[string]*Automation{}

func register(a *Automation) { registry[a.ID] = a }

// Get returns an automation by id.
func Get(id string) (*Automation, bool) { a, ok := registry[id]; return a, ok }

// All returns all automations sorted by id.
func All() []*Automation {
	out := make([]*Automation, 0, len(registry))
	for _, a := range registry {
		out = append(out, a)
	}
	sort.Slice(out, func(i, j int) bool { return out[i].ID < out[j].ID })
	return out
}

// Apply executes changes. Command output is streamed to out.
func Apply(root string, changes []Change, out io.Writer) error {
	for _, c := range changes {
		fmt.Fprintf(out, "→ %s\n", c.Describe())
		switch c.Kind {
		case Write, Modify:
			p := filepath.Join(root, filepath.FromSlash(c.Path))
			if err := os.MkdirAll(filepath.Dir(p), 0o755); err != nil {
				return err
			}
			mode := c.Mode
			if mode == 0 {
				mode = 0o644
				if info, err := os.Stat(p); err == nil {
					mode = info.Mode().Perm()
				}
			}
			if err := os.WriteFile(p, c.Content, mode); err != nil {
				return err
			}
		case Command:
			dir := c.Dir
			if dir == "" {
				dir = root
			}
			cmd := exec.Command(c.Cmd[0], c.Cmd[1:]...)
			cmd.Dir = dir
			cmd.Stdout, cmd.Stderr, cmd.Stdin = out, out, os.Stdin
			if err := cmd.Run(); err != nil {
				return fmt.Errorf("%s: %w", shellJoin(c.Cmd), err)
			}
		}
	}
	return nil
}

// Preview renders a dry-run description with diffs.
func Preview(res *Result) string {
	var b strings.Builder
	if len(res.Changes) == 0 {
		b.WriteString("No changes needed.\n")
	}
	for _, c := range res.Changes {
		b.WriteString(c.Describe())
		if c.Summary != "" {
			b.WriteString("  # " + c.Summary)
		}
		b.WriteString("\n")
		switch c.Kind {
		case Modify:
			b.WriteString(Diff(string(c.Original), string(c.Content), 2))
		case Write:
			b.WriteString(indentPreview(string(c.Content), 12))
		}
	}
	if len(res.Notes) > 0 {
		b.WriteString("\nManual follow-up:\n")
		for _, n := range res.Notes {
			b.WriteString("  • " + n + "\n")
		}
	}
	return b.String()
}

func indentPreview(s string, maxLines int) string {
	lines := strings.Split(strings.TrimRight(s, "\n"), "\n")
	var b strings.Builder
	for i, l := range lines {
		if i == maxLines {
			fmt.Fprintf(&b, "    │ … (%d more lines)\n", len(lines)-maxLines)
			break
		}
		b.WriteString("    │ " + l + "\n")
	}
	return b.String()
}

// Diff returns a compact unified-style line diff of a and b.
func Diff(a, b string, context int) string {
	al, bl := strings.Split(a, "\n"), strings.Split(b, "\n")
	type op struct {
		kind byte // ' ', '-', '+'
		text string
		ln   int
	}
	var ops []op
	if len(al)*len(bl) > 4_000_000 {
		// Too large for LCS: fall back to positional comparison.
		for i := 0; i < len(al) || i < len(bl); i++ {
			switch {
			case i < len(al) && i < len(bl) && al[i] == bl[i]:
				ops = append(ops, op{' ', al[i], i + 1})
			default:
				if i < len(al) {
					ops = append(ops, op{'-', al[i], i + 1})
				}
				if i < len(bl) {
					ops = append(ops, op{'+', bl[i], i + 1})
				}
			}
		}
	} else {
		n, m := len(al), len(bl)
		lcs := make([][]int32, n+1)
		for i := range lcs {
			lcs[i] = make([]int32, m+1)
		}
		for i := n - 1; i >= 0; i-- {
			for j := m - 1; j >= 0; j-- {
				if al[i] == bl[j] {
					lcs[i][j] = lcs[i+1][j+1] + 1
				} else if lcs[i+1][j] >= lcs[i][j+1] {
					lcs[i][j] = lcs[i+1][j]
				} else {
					lcs[i][j] = lcs[i][j+1]
				}
			}
		}
		i, j := 0, 0
		for i < n || j < m {
			switch {
			case i < n && j < m && al[i] == bl[j]:
				ops = append(ops, op{' ', al[i], i + 1})
				i++
				j++
			case i < n && (j == m || lcs[i+1][j] >= lcs[i][j+1]):
				ops = append(ops, op{'-', al[i], i + 1})
				i++
			default:
				ops = append(ops, op{'+', bl[j], j + 1})
				j++
			}
		}
	}
	keep := make([]bool, len(ops))
	for k, o := range ops {
		if o.kind != ' ' {
			for d := -context; d <= context; d++ {
				if k+d >= 0 && k+d < len(ops) {
					keep[k+d] = true
				}
			}
		}
	}
	var out strings.Builder
	prev := -1
	for k, o := range ops {
		if !keep[k] {
			continue
		}
		if prev >= 0 && k != prev+1 {
			out.WriteString("    ┆\n")
		}
		prev = k
		line := o.text
		if len(line) > 160 {
			line = line[:157] + "..."
		}
		fmt.Fprintf(&out, "    %c %s\n", o.kind, line)
	}
	return out.String()
}

// walkText calls fn for every inspected text file under root.
func walkText(root string, exts map[string]bool, fn func(rel string, data []byte) error) error {
	return filepath.WalkDir(root, func(path string, d fs.DirEntry, err error) error {
		if err != nil {
			return nil
		}
		if d.IsDir() {
			if path != root && (scan.SkipDirs[d.Name()] || d.Name() == ".git") {
				return fs.SkipDir
			}
			return nil
		}
		if !d.Type().IsRegular() || !scan.IsTextFile(d.Name()) {
			return nil
		}
		if exts != nil && !exts[strings.ToLower(filepath.Ext(d.Name()))] {
			return nil
		}
		info, err := d.Info()
		if err != nil || info.Size() > 2<<20 {
			return nil
		}
		data, err := os.ReadFile(path)
		if err != nil || bytes.IndexByte(data, 0) >= 0 {
			return nil
		}
		rel, _ := filepath.Rel(root, path)
		return fn(filepath.ToSlash(rel), data)
	})
}

func shellJoin(args []string) string {
	q := make([]string, len(args))
	for i, a := range args {
		if a == "" || strings.ContainsAny(a, " \t\"'$`\\|&;<>()*?") {
			q[i] = "'" + strings.ReplaceAll(a, "'", `'\''`) + "'"
		} else {
			q[i] = a
		}
	}
	return strings.Join(q, " ")
}

// outDir is where generated artefacts for an automation go (relative path).
func outDir(id string) string { return ".exodus/" + id }

var webExts = map[string]bool{
	".html": true, ".htm": true, ".css": true, ".scss": true, ".sass": true, ".less": true,
	".js": true, ".mjs": true, ".cjs": true, ".ts": true, ".tsx": true, ".jsx": true, ".vue": true,
	".svelte": true, ".astro": true, ".php": true, ".twig": true, ".erb": true, ".ejs": true,
	".hbs": true, ".njk": true, ".liquid": true,
}
