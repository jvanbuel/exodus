// Package catalog holds the knowledge base of US vendors, how to detect them,
// and their European alternatives.
package catalog

import (
	"bytes"
	_ "embed"
	"fmt"
	"sort"
	"strings"
	"sync"

	"gopkg.in/yaml.v3"
)

//go:embed catalog.yaml
var rawCatalog []byte

// Difficulty of a migration away from a vendor.
type Difficulty string

const (
	Low    Difficulty = "low"
	Medium Difficulty = "medium"
	High   Difficulty = "high"
)

// Rank returns a sortable rank for the difficulty (lower is easier).
func (d Difficulty) Rank() int {
	switch d {
	case Low:
		return 0
	case Medium:
		return 1
	default:
		return 2
	}
}

// Signals describe how a vendor can be detected.
type Signals struct {
	// Package names per ecosystem. A trailing "*" means prefix match.
	Npm   []string `yaml:"npm"`
	PyPI  []string `yaml:"pypi"`
	Go    []string `yaml:"go"`
	Cargo []string `yaml:"cargo"`
	Gem   []string `yaml:"gem"`
	// Terraform provider names (e.g. "aws", "google").
	Terraform []string `yaml:"terraform"`
	// Substrings of container image references.
	Images []string `yaml:"images"`
	// Literal substrings searched for in source/config files.
	Content []string `yaml:"content"`
	// Paths relative to a project root whose existence indicates usage.
	ProjectPaths []string `yaml:"project_paths"`
	// Paths relative to the user's home directory.
	HomePaths []string `yaml:"home_paths"`
	// Installed desktop application names (case-insensitive).
	Apps []string `yaml:"apps"`
	// Hostnames found in git remotes.
	GitHosts []string `yaml:"git_hosts"`
	// Suffixes of MX / NS records for domain scans.
	MX []string `yaml:"mx"`
	NS []string `yaml:"ns"`
}

// Vendor is a (typically US-based) service or product.
type Vendor struct {
	ID           string     `yaml:"id"`
	Name         string     `yaml:"name"`
	Country      string     `yaml:"country"`
	Category     string     `yaml:"category"`
	Difficulty   Difficulty `yaml:"difficulty"`
	Detect       Signals    `yaml:"detect"`
	Alternatives []string   `yaml:"alternatives"`
	Steps        []string   `yaml:"steps"`
	Automations  []string   `yaml:"automations"`
	Notes        string     `yaml:"notes"`
	// Env holds, per alternative id, environment variables that repoint an
	// application from this vendor to that alternative.
	Env map[string]map[string]string `yaml:"env"`
}

// Alternative is a European product or service.
type Alternative struct {
	ID          string `yaml:"id"`
	Name        string `yaml:"name"`
	Country     string `yaml:"country"`
	URL         string `yaml:"url"`
	Description string `yaml:"description"`
	OpenSource  bool   `yaml:"open_source"`
	SelfHosted  bool   `yaml:"self_hostable"`
	// Install identifiers per package manager (brew, flatpak, winget, snap).
	Install map[string]string `yaml:"install"`
	// Provider-specific data used by automations.
	S3Endpoint        string `yaml:"s3_endpoint"`
	S3Region          string `yaml:"s3_region"`
	RcloneProvider    string `yaml:"rclone_provider"`
	IMAPHost          string `yaml:"imap_host"`
	TerraformProvider string `yaml:"terraform_provider"`
	TerraformSource   string `yaml:"terraform_source"`
	AnalyticsSnippet  string `yaml:"analytics_snippet"`
	GitHost           string `yaml:"git_host"`
}

// Region classifies the alternative's home jurisdiction.
func (a Alternative) Region() string { return Region(a.Country) }

var euCountries = map[string]bool{
	"AT": true, "BE": true, "BG": true, "HR": true, "CY": true, "CZ": true, "DK": true,
	"EE": true, "FI": true, "FR": true, "DE": true, "GR": true, "HU": true, "IE": true,
	"IT": true, "LV": true, "LT": true, "LU": true, "MT": true, "NL": true, "PL": true,
	"PT": true, "RO": true, "SK": true, "SI": true, "ES": true, "SE": true,
}

// Region returns "EU", "EEA", "Europe" (non-EU European) or "OSS" / "Other".
func Region(country string) string {
	c := strings.ToUpper(country)
	switch {
	case euCountries[c]:
		return "EU"
	case c == "NO" || c == "IS" || c == "LI":
		return "EEA"
	case c == "CH" || c == "UK" || c == "GB":
		return "Europe"
	case c == "OSS":
		return "OSS"
	default:
		return "Other"
	}
}

// Category metadata.
type Category struct {
	ID    string `yaml:"id"`
	Name  string `yaml:"name"`
	Phase int    `yaml:"phase"`
}

// Catalog is the full knowledge base.
type Catalog struct {
	Categories   []Category    `yaml:"categories"`
	Vendors      []Vendor      `yaml:"vendors"`
	Alternatives []Alternative `yaml:"alternatives"`

	vendorIdx map[string]*Vendor
	altIdx    map[string]*Alternative
	catIdx    map[string]*Category
}

var (
	once    sync.Once
	def     *Catalog
	loadErr error
)

// Default returns the embedded catalog.
func Default() *Catalog {
	once.Do(func() { def, loadErr = Parse(rawCatalog) })
	if loadErr != nil {
		panic(fmt.Sprintf("exodus: invalid embedded catalog: %v", loadErr))
	}
	return def
}

// Parse decodes and validates a catalog.
func Parse(data []byte) (*Catalog, error) {
	var c Catalog
	dec := yaml.NewDecoder(bytes.NewReader(data))
	dec.KnownFields(true) // catch typos and unquoted commas in flow mappings
	if err := dec.Decode(&c); err != nil {
		return nil, err
	}
	c.vendorIdx = map[string]*Vendor{}
	c.altIdx = map[string]*Alternative{}
	c.catIdx = map[string]*Category{}
	for i := range c.Categories {
		c.catIdx[c.Categories[i].ID] = &c.Categories[i]
	}
	for i := range c.Alternatives {
		a := &c.Alternatives[i]
		if _, dup := c.altIdx[a.ID]; dup {
			return nil, fmt.Errorf("duplicate alternative %q", a.ID)
		}
		c.altIdx[a.ID] = a
	}
	for i := range c.Vendors {
		v := &c.Vendors[i]
		if _, dup := c.vendorIdx[v.ID]; dup {
			return nil, fmt.Errorf("duplicate vendor %q", v.ID)
		}
		if _, ok := c.catIdx[v.Category]; !ok {
			return nil, fmt.Errorf("vendor %q: unknown category %q", v.ID, v.Category)
		}
		if v.Difficulty == "" {
			v.Difficulty = Medium
		}
		for _, a := range v.Alternatives {
			if _, ok := c.altIdx[a]; !ok {
				return nil, fmt.Errorf("vendor %q: unknown alternative %q", v.ID, a)
			}
		}
		c.vendorIdx[v.ID] = v
	}
	return &c, nil
}

// Vendor looks up a vendor by id.
func (c *Catalog) Vendor(id string) (*Vendor, bool) { v, ok := c.vendorIdx[id]; return v, ok }

// Alternative looks up an alternative by id.
func (c *Catalog) Alternative(id string) (*Alternative, bool) { a, ok := c.altIdx[id]; return a, ok }

// Category looks up a category by id.
func (c *Catalog) Category(id string) *Category {
	if cat, ok := c.catIdx[id]; ok {
		return cat
	}
	return &Category{ID: id, Name: id, Phase: 3}
}

// AlternativesFor returns the resolved alternatives of a vendor.
func (c *Catalog) AlternativesFor(v *Vendor) []*Alternative {
	out := make([]*Alternative, 0, len(v.Alternatives))
	for _, id := range v.Alternatives {
		if a, ok := c.altIdx[id]; ok {
			out = append(out, a)
		}
	}
	return out
}

// Search returns vendors whose id, name or category matches q (case-insensitive).
func (c *Catalog) Search(q string) []*Vendor {
	q = strings.ToLower(strings.TrimSpace(q))
	var out []*Vendor
	for i := range c.Vendors {
		v := &c.Vendors[i]
		if q == "" || strings.Contains(strings.ToLower(v.ID), q) ||
			strings.Contains(strings.ToLower(v.Name), q) ||
			strings.Contains(strings.ToLower(v.Category), q) ||
			strings.Contains(strings.ToLower(c.Category(v.Category).Name), q) {
			out = append(out, v)
		}
	}
	sort.SliceStable(out, func(i, j int) bool {
		ci, cj := c.Category(out[i].Category), c.Category(out[j].Category)
		if ci.Phase != cj.Phase {
			return ci.Phase < cj.Phase
		}
		if out[i].Category != out[j].Category {
			return out[i].Category < out[j].Category
		}
		return out[i].Name < out[j].Name
	})
	return out
}
