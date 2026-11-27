// Package scan detects usage of catalogued vendors in a local software stack.
package scan

import (
	"sort"
	"strconv"
	"strings"
	"time"

	"github.com/jvanbuel/exodus/internal/catalog"
)

// Kind of evidence.
type Kind string

const (
	KindPackage   Kind = "package"
	KindTerraform Kind = "terraform"
	KindImage     Kind = "image"
	KindContent   Kind = "content"
	KindPath      Kind = "path"
	KindHome      Kind = "home"
	KindApp       Kind = "app"
	KindGit       Kind = "git"
	KindDNS       Kind = "dns"
)

// Evidence is a single observation that a vendor is in use.
type Evidence struct {
	Kind   Kind   `json:"kind"`
	Detail string `json:"detail"`
	File   string `json:"file,omitempty"`
	Line   int    `json:"line,omitempty"`
}

// Location renders file:line when available.
func (e Evidence) Location() string {
	if e.File == "" {
		return ""
	}
	if e.Line > 0 {
		return e.File + ":" + strconv.Itoa(e.Line)
	}
	return e.File
}

// Hit groups all evidence found for one vendor.
type Hit struct {
	VendorID string     `json:"vendor"`
	Evidence []Evidence `json:"evidence"`
	// Total evidence count (Evidence may be truncated).
	Count int `json:"count"`
}

// Report is the result of a scan.
type Report struct {
	Root         string    `json:"root"`
	ScannedAt    time.Time `json:"scanned_at"`
	FilesScanned int       `json:"files_scanned"`
	System       bool      `json:"system"`
	Domains      []string  `json:"domains,omitempty"`
	Hits         []Hit     `json:"hits"`
	Warnings     []string  `json:"warnings,omitempty"`
}

// Hit returns the hit for a vendor if present.
func (r *Report) Hit(vendorID string) (*Hit, bool) {
	for i := range r.Hits {
		if r.Hits[i].VendorID == vendorID {
			return &r.Hits[i], true
		}
	}
	return nil, false
}

// Options configure a scan.
type Options struct {
	Root        string
	System      bool     // scan installed apps and home-directory configs
	Domains     []string // DNS domains to check MX/NS records for
	MaxFileSize int64
	Catalog     *catalog.Catalog
	// Progress, if set, receives the path of each scanned file.
	Progress func(path string)
}

const maxEvidencePerVendor = 200

type collector struct {
	cat  *catalog.Catalog
	hits map[string]*Hit
	seen map[string]bool
}

func newCollector(c *catalog.Catalog) *collector {
	return &collector{cat: c, hits: map[string]*Hit{}, seen: map[string]bool{}}
}

func (c *collector) add(vendorID string, e Evidence) {
	key := vendorID + "|" + string(e.Kind) + "|" + e.Detail + "|" + e.File
	if c.seen[key] {
		return
	}
	c.seen[key] = true
	h, ok := c.hits[vendorID]
	if !ok {
		h = &Hit{VendorID: vendorID}
		c.hits[vendorID] = h
	}
	h.Count++
	if len(h.Evidence) < maxEvidencePerVendor {
		h.Evidence = append(h.Evidence, e)
	}
}

func (c *collector) report(base Report) *Report {
	r := base
	for _, h := range c.hits {
		sort.SliceStable(h.Evidence, func(i, j int) bool {
			if h.Evidence[i].Kind != h.Evidence[j].Kind {
				return kindRank(h.Evidence[i].Kind) < kindRank(h.Evidence[j].Kind)
			}
			return h.Evidence[i].Location() < h.Evidence[j].Location()
		})
		r.Hits = append(r.Hits, *h)
	}
	SortHits(c.cat, r.Hits)
	return &r
}

// SortHits orders hits by migration phase, then difficulty, then name.
func SortHits(cat *catalog.Catalog, hits []Hit) {
	sort.SliceStable(hits, func(i, j int) bool {
		vi, _ := cat.Vendor(hits[i].VendorID)
		vj, _ := cat.Vendor(hits[j].VendorID)
		if vi == nil || vj == nil {
			return hits[i].VendorID < hits[j].VendorID
		}
		pi, pj := cat.Category(vi.Category).Phase, cat.Category(vj.Category).Phase
		if pi != pj {
			return pi < pj
		}
		if vi.Difficulty.Rank() != vj.Difficulty.Rank() {
			return vi.Difficulty.Rank() < vj.Difficulty.Rank()
		}
		return vi.Name < vj.Name
	})
}

func kindRank(k Kind) int {
	for i, kk := range []Kind{KindDNS, KindApp, KindHome, KindGit, KindTerraform, KindPackage, KindImage, KindPath, KindContent} {
		if k == kk {
			return i
		}
	}
	return 99
}

// Run performs a scan.
func Run(opts Options) (*Report, error) {
	if opts.Catalog == nil {
		opts.Catalog = catalog.Default()
	}
	if opts.MaxFileSize == 0 {
		opts.MaxFileSize = 1 << 20
	}
	col := newCollector(opts.Catalog)
	m := newMatcher(opts.Catalog)
	base := Report{Root: opts.Root, ScannedAt: time.Now().UTC(), System: opts.System, Domains: opts.Domains}

	if opts.Root != "" {
		n, warns, err := scanProject(opts, m, col)
		if err != nil {
			return nil, err
		}
		base.FilesScanned = n
		base.Warnings = append(base.Warnings, warns...)
	}
	if opts.System {
		base.Warnings = append(base.Warnings, scanSystem(m, col)...)
	}
	for _, d := range opts.Domains {
		base.Warnings = append(base.Warnings, scanDomain(d, m, col)...)
	}
	return col.report(base), nil
}

// matcher holds lookup tables derived from the catalog.
type matcher struct {
	pkgExact  map[string]map[string][]string // ecosystem -> name -> vendor ids
	pkgPrefix map[string][]prefixRule        // ecosystem -> prefix rules
	tf        map[string][]string
	images    []needle
	content   []needle
	paths     []needle
	home      []needle
	apps      map[string][]string
	git       []needle
	mx, ns    []needle
}

type prefixRule struct{ prefix, vendor string }
type needle struct{ s, vendor string }

func normPkg(eco, name string) string {
	name = strings.TrimSpace(name)
	switch eco {
	case "pypi":
		name = strings.ToLower(name)
		name = strings.NewReplacer("_", "-", ".", "-").Replace(name)
	case "gem", "cargo", "npm":
		name = strings.ToLower(name)
	}
	return name
}

func newMatcher(c *catalog.Catalog) *matcher {
	m := &matcher{
		pkgExact:  map[string]map[string][]string{},
		pkgPrefix: map[string][]prefixRule{},
		tf:        map[string][]string{},
		apps:      map[string][]string{},
	}
	addPkgs := func(eco string, names []string, vid string) {
		if m.pkgExact[eco] == nil {
			m.pkgExact[eco] = map[string][]string{}
		}
		for _, n := range names {
			if strings.HasSuffix(n, "*") {
				m.pkgPrefix[eco] = append(m.pkgPrefix[eco], prefixRule{normPkg(eco, strings.TrimSuffix(n, "*")), vid})
			} else {
				k := normPkg(eco, n)
				m.pkgExact[eco][k] = append(m.pkgExact[eco][k], vid)
			}
		}
	}
	for _, v := range c.Vendors {
		d := v.Detect
		addPkgs("npm", d.Npm, v.ID)
		addPkgs("pypi", d.PyPI, v.ID)
		addPkgs("go", d.Go, v.ID)
		addPkgs("cargo", d.Cargo, v.ID)
		addPkgs("gem", d.Gem, v.ID)
		for _, t := range d.Terraform {
			m.tf[t] = append(m.tf[t], v.ID)
		}
		for _, s := range d.Images {
			m.images = append(m.images, needle{s, v.ID})
		}
		for _, s := range d.Content {
			m.content = append(m.content, needle{s, v.ID})
		}
		for _, s := range d.ProjectPaths {
			m.paths = append(m.paths, needle{s, v.ID})
		}
		for _, s := range d.HomePaths {
			m.home = append(m.home, needle{s, v.ID})
		}
		for _, s := range d.Apps {
			k := strings.ToLower(s)
			m.apps[k] = append(m.apps[k], v.ID)
		}
		for _, s := range d.GitHosts {
			m.git = append(m.git, needle{s, v.ID})
		}
		for _, s := range d.MX {
			m.mx = append(m.mx, needle{strings.ToLower(s), v.ID})
		}
		for _, s := range d.NS {
			m.ns = append(m.ns, needle{strings.ToLower(s), v.ID})
		}
	}
	return m
}

// packageVendors returns vendors matching a package in an ecosystem.
func (m *matcher) packageVendors(eco, name string) []string {
	n := normPkg(eco, name)
	out := append([]string(nil), m.pkgExact[eco][n]...)
	for _, r := range m.pkgPrefix[eco] {
		if strings.HasPrefix(n, r.prefix) {
			out = append(out, r.vendor)
		}
	}
	return out
}
