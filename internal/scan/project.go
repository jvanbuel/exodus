package scan

import (
	"bufio"
	"bytes"
	"encoding/json"
	"io/fs"
	"os"
	"path/filepath"
	"regexp"
	"strings"

	toml "github.com/pelletier/go-toml/v2"
)

// SkipDirs are directory names never descended into.
var SkipDirs = map[string]bool{
	"node_modules": true, "vendor": true, ".venv": true, "venv": true, "__pycache__": true,
	"dist": true, "build": true, "target": true, ".next": true, ".nuxt": true, ".svelte-kit": true,
	".terraform": true, ".idea": true, "coverage": true, ".cache": true, "bower_components": true,
	"Pods": true, ".gradle": true, ".tox": true, ".mypy_cache": true, ".pytest_cache": true,
	".exodus": true, ".turbo": true, ".parcel-cache": true, "site-packages": true, ".direnv": true,
}

var textExt = map[string]bool{
	".html": true, ".htm": true, ".js": true, ".mjs": true, ".cjs": true, ".ts": true, ".tsx": true,
	".jsx": true, ".vue": true, ".svelte": true, ".astro": true, ".css": true, ".scss": true,
	".sass": true, ".less": true, ".py": true, ".go": true, ".rb": true, ".php": true, ".java": true,
	".kt": true, ".cs": true, ".rs": true, ".ex": true, ".exs": true, ".yml": true, ".yaml": true,
	".json": true, ".toml": true, ".tf": true, ".tfvars": true, ".hcl": true, ".env": true,
	".ini": true, ".cfg": true, ".conf": true, ".properties": true, ".sh": true, ".xml": true,
	".twig": true, ".erb": true, ".ejs": true, ".hbs": true, ".njk": true, ".liquid": true,
	".swift": true, ".dart": true, ".scala": true, ".sql": true,
}

var textNames = map[string]bool{
	"Dockerfile": true, "Containerfile": true, "Procfile": true, "Makefile": true,
	"Jenkinsfile": true, ".npmrc": true, ".env": true, "Gemfile": true, "Pipfile": true,
}

var skipFiles = map[string]bool{
	"package-lock.json": true, "yarn.lock": true, "pnpm-lock.yaml": true, "poetry.lock": true,
	"Cargo.lock": true, "go.sum": true, "Gemfile.lock": true, "composer.lock": true,
	"uv.lock": true, "bun.lockb": true, "Pipfile.lock": true, ".terraform.lock.hcl": true,
}

// IsTextFile reports whether exodus inspects the content of the named file.
func IsTextFile(name string) bool {
	if skipFiles[name] || strings.HasSuffix(name, ".min.js") || strings.HasSuffix(name, ".min.css") || strings.HasSuffix(name, ".map") {
		return false
	}
	if textNames[name] || strings.HasPrefix(name, "Dockerfile") || strings.HasPrefix(name, ".env") ||
		(strings.HasPrefix(name, "requirements") && strings.HasSuffix(name, ".txt")) {
		return true
	}
	return textExt[strings.ToLower(filepath.Ext(name))]
}

func scanProject(opts Options, m *matcher, col *collector) (int, []string, error) {
	root := opts.Root
	var warns []string
	files := 0
	err := filepath.WalkDir(root, func(path string, d fs.DirEntry, err error) error {
		if err != nil {
			warns = append(warns, err.Error())
			if d != nil && d.IsDir() {
				return fs.SkipDir
			}
			return nil
		}
		rel, _ := filepath.Rel(root, path)
		rel = filepath.ToSlash(rel)
		name := d.Name()
		if d.IsDir() {
			if name == ".git" {
				scanGitConfig(filepath.Join(path, "config"), rel, m, col)
				return fs.SkipDir
			}
			if path != root && SkipDirs[name] {
				return fs.SkipDir
			}
			matchProjectPath(rel, m, col)
			return nil
		}
		if !d.Type().IsRegular() {
			return nil
		}
		matchProjectPath(rel, m, col)
		if !IsTextFile(name) {
			return nil
		}
		info, err := d.Info()
		if err != nil || info.Size() > opts.MaxFileSize {
			return nil
		}
		data, err := os.ReadFile(path)
		if err != nil {
			warns = append(warns, err.Error())
			return nil
		}
		if bytes.IndexByte(data, 0) >= 0 {
			return nil // binary
		}
		files++
		if opts.Progress != nil {
			opts.Progress(rel)
		}
		scanFile(rel, name, data, m, col)
		return nil
	})
	return files, warns, err
}

func matchProjectPath(rel string, m *matcher, col *collector) {
	if rel == "." {
		return
	}
	for _, n := range m.paths {
		if rel == n.s || strings.HasSuffix(rel, "/"+n.s) {
			col.add(n.vendor, Evidence{Kind: KindPath, Detail: "found " + n.s, File: rel})
		}
	}
}

func scanFile(rel, name string, data []byte, m *matcher, col *collector) {
	switch {
	case name == "package.json":
		scanPackageJSON(rel, data, m, col)
	case strings.HasPrefix(name, "requirements") && strings.HasSuffix(name, ".txt"):
		scanRequirements(rel, data, m, col)
	case name == "pyproject.toml" || name == "Pipfile":
		scanPyProject(rel, data, m, col)
	case name == "go.mod":
		scanGoMod(rel, data, m, col)
	case name == "Cargo.toml":
		scanCargo(rel, data, m, col)
	case name == "Gemfile":
		scanGemfile(rel, data, m, col)
	}
	ext := strings.ToLower(filepath.Ext(name))
	if ext == ".tf" {
		scanTerraform(rel, data, m, col)
	}
	if strings.HasPrefix(name, "Dockerfile") || strings.HasPrefix(name, "Containerfile") || strings.HasSuffix(name, ".dockerfile") {
		scanDockerfile(rel, data, m, col)
	}
	if ext == ".yml" || ext == ".yaml" {
		scanYAMLImages(rel, data, m, col)
	}
	scanContent(rel, data, m, col)
}

func addPackage(eco, pkg, rel string, line int, m *matcher, col *collector) {
	for _, vid := range m.packageVendors(eco, pkg) {
		col.add(vid, Evidence{Kind: KindPackage, Detail: eco + " " + pkg, File: rel, Line: line})
	}
}

func lineOf(data []byte, needle string) int {
	i := bytes.Index(data, []byte(needle))
	if i < 0 {
		return 0
	}
	return bytes.Count(data[:i], []byte("\n")) + 1
}

func scanPackageJSON(rel string, data []byte, m *matcher, col *collector) {
	var pj map[string]json.RawMessage
	if json.Unmarshal(data, &pj) != nil {
		return
	}
	for _, k := range []string{"dependencies", "devDependencies", "peerDependencies", "optionalDependencies"} {
		raw, ok := pj[k]
		if !ok {
			continue
		}
		var deps map[string]any
		if json.Unmarshal(raw, &deps) != nil {
			continue
		}
		for name := range deps {
			addPackage("npm", name, rel, lineOf(data, `"`+name+`"`), m, col)
		}
	}
}

var reqName = regexp.MustCompile(`^\s*([A-Za-z0-9][A-Za-z0-9._-]*)`)

func scanRequirements(rel string, data []byte, m *matcher, col *collector) {
	sc := bufio.NewScanner(bytes.NewReader(data))
	ln := 0
	for sc.Scan() {
		ln++
		line := sc.Text()
		if t := strings.TrimSpace(line); t == "" || strings.HasPrefix(t, "#") || strings.HasPrefix(t, "-") {
			continue
		}
		if mm := reqName.FindStringSubmatch(line); mm != nil {
			addPackage("pypi", mm[1], rel, ln, m, col)
		}
	}
}

// pep508Name extracts the distribution name from a PEP 508 requirement.
func pep508Name(s string) string {
	if mm := reqName.FindStringSubmatch(s); mm != nil {
		return mm[1]
	}
	return ""
}

func scanPyProject(rel string, data []byte, m *matcher, col *collector) {
	var doc map[string]any
	if toml.Unmarshal(data, &doc) != nil {
		return
	}
	seen := map[string]bool{}
	add := func(name string) {
		if name == "" || seen[name] || strings.EqualFold(name, "python") {
			return
		}
		seen[name] = true
		addPackage("pypi", name, rel, lineOf(data, name), m, col)
	}
	isDepsKey := func(k string) bool {
		k = strings.ToLower(k)
		return strings.Contains(k, "dependencies") || k == "packages" || k == "dev-packages" || k == "dependency-groups"
	}
	addList := func(items []any) {
		for _, item := range items {
			if s, ok := item.(string); ok {
				add(pep508Name(s))
			}
		}
	}
	var walk func(v any)
	walk = func(v any) {
		t, ok := v.(map[string]any)
		if !ok {
			return
		}
		for k, vv := range t {
			if !isDepsKey(k) {
				walk(vv)
				continue
			}
			switch dv := vv.(type) {
			case []any: // PEP 621: dependencies = ["boto3>=1"]
				addList(dv)
			case map[string]any:
				for name, spec := range dv {
					if list, isList := spec.([]any); isList {
						addList(list) // optional-dependencies / dependency-groups
					} else {
						add(name) // poetry / Pipfile: name = "^1.0"
					}
				}
			}
		}
	}
	walk(doc)
}

func scanGoMod(rel string, data []byte, m *matcher, col *collector) {
	sc := bufio.NewScanner(bytes.NewReader(data))
	inBlock := false
	ln := 0
	for sc.Scan() {
		ln++
		line := strings.TrimSpace(sc.Text())
		switch {
		case strings.HasPrefix(line, "require ("):
			inBlock = true
			continue
		case inBlock && line == ")":
			inBlock = false
			continue
		case strings.HasPrefix(line, "require "):
			line = strings.TrimPrefix(line, "require ")
		case !inBlock:
			continue
		}
		if f := strings.Fields(line); len(f) >= 1 && !strings.HasPrefix(f[0], "//") {
			addPackage("go", f[0], rel, ln, m, col)
		}
	}
}

func scanCargo(rel string, data []byte, m *matcher, col *collector) {
	var doc map[string]any
	if toml.Unmarshal(data, &doc) != nil {
		return
	}
	var walk func(key string, v any)
	walk = func(key string, v any) {
		t, ok := v.(map[string]any)
		if !ok {
			return
		}
		for k, vv := range t {
			if strings.HasSuffix(key, "dependencies") {
				addPackage("cargo", k, rel, lineOf(data, k), m, col)
				continue
			}
			walk(k, vv)
		}
	}
	walk("", doc)
}

var gemRe = regexp.MustCompile(`(?m)^\s*gem\s+['"]([^'"]+)['"]`)

func scanGemfile(rel string, data []byte, m *matcher, col *collector) {
	for _, mm := range gemRe.FindAllSubmatchIndex(data, -1) {
		name := string(data[mm[2]:mm[3]])
		addPackage("gem", name, rel, bytes.Count(data[:mm[0]], []byte("\n"))+1, m, col)
	}
}

var (
	tfProviderRe = regexp.MustCompile(`(?m)^\s*provider\s+"([a-z0-9_-]+)"`)
	tfSourceRe   = regexp.MustCompile(`(?m)source\s*=\s*"(?:[a-z0-9.-]+/)?[A-Za-z0-9_-]+/([a-z0-9_-]+)"`)
	tfResourceRe = regexp.MustCompile(`(?m)^\s*(?:resource|data)\s+"([a-z0-9]+)_[a-z0-9_]+"\s+"`)
)

func scanTerraform(rel string, data []byte, m *matcher, col *collector) {
	found := map[string]int{}
	for _, re := range []*regexp.Regexp{tfProviderRe, tfSourceRe, tfResourceRe} {
		for _, mm := range re.FindAllSubmatchIndex(data, -1) {
			p := string(data[mm[2]:mm[3]])
			if _, ok := found[p]; !ok {
				found[p] = bytes.Count(data[:mm[0]], []byte("\n")) + 1
			}
		}
	}
	for p, line := range found {
		for _, vid := range m.tf[p] {
			col.add(vid, Evidence{Kind: KindTerraform, Detail: "terraform provider " + p, File: rel, Line: line})
		}
	}
}

var (
	fromRe  = regexp.MustCompile(`(?mi)^\s*FROM\s+(?:--platform=\S+\s+)?(\S+)(?:\s+AS\s+(\S+))?`)
	imageRe = regexp.MustCompile(`(?m)^\s*-?\s*image:\s*["']?([^\s"'#]+)`)
)

func scanDockerfile(rel string, data []byte, m *matcher, col *collector) {
	stages := map[string]bool{}
	for _, mm := range fromRe.FindAllSubmatchIndex(data, -1) {
		img := string(data[mm[2]:mm[3]])
		line := bytes.Count(data[:mm[0]], []byte("\n")) + 1
		if !stages[strings.ToLower(img)] {
			matchImage(img, rel, line, m, col)
		}
		if mm[4] >= 0 {
			stages[strings.ToLower(string(data[mm[4]:mm[5]]))] = true
		}
	}
}

func scanYAMLImages(rel string, data []byte, m *matcher, col *collector) {
	for _, mm := range imageRe.FindAllSubmatchIndex(data, -1) {
		matchImage(string(data[mm[2]:mm[3]]), rel, bytes.Count(data[:mm[0]], []byte("\n"))+1, m, col)
	}
}

// IsDockerHub reports whether an image reference resolves to Docker Hub.
func IsDockerHub(img string) bool {
	if img == "" || img == "scratch" || strings.ContainsAny(img, "${}") {
		return false
	}
	first := strings.SplitN(img, "/", 2)[0]
	if !strings.Contains(img, "/") {
		return true // e.g. "node:20" → docker.io/library/node
	}
	if first == "docker.io" || first == "index.docker.io" || first == "registry-1.docker.io" {
		return true
	}
	return !strings.ContainsAny(first, ".:") && first != "localhost"
}

func matchImage(img, rel string, line int, m *matcher, col *collector) {
	if strings.ContainsAny(img, "${}") {
		return
	}
	hub := IsDockerHub(img)
	for _, n := range m.images {
		if (n.s == "@dockerhub" && hub) || (n.s != "@dockerhub" && strings.Contains(img, n.s)) {
			detail := "image " + img
			if n.s == "@dockerhub" {
				detail += " (Docker Hub)"
			}
			col.add(n.vendor, Evidence{Kind: KindImage, Detail: detail, File: rel, Line: line})
		}
	}
}

func scanContent(rel string, data []byte, m *matcher, col *collector) {
	for _, n := range m.content {
		idx := bytes.Index(data, []byte(n.s))
		if idx < 0 {
			continue
		}
		line := bytes.Count(data[:idx], []byte("\n")) + 1
		col.add(n.vendor, Evidence{Kind: KindContent, Detail: "references " + n.s, File: rel, Line: line})
	}
}

var gitURLRe = regexp.MustCompile(`(?m)^\s*url\s*=\s*(\S+)`)

// GitHost extracts the host from a git remote URL.
func GitHost(url string) string {
	u := url
	if i := strings.Index(u, "://"); i >= 0 {
		u = u[i+3:]
	} else if i := strings.Index(u, "@"); i >= 0 {
		u = u[i+1:] // scp-like git@host:path
	}
	if i := strings.Index(u, "@"); i >= 0 {
		u = u[i+1:]
	}
	u = strings.SplitN(u, "/", 2)[0]
	u = strings.SplitN(u, ":", 2)[0]
	return strings.ToLower(u)
}

func scanGitConfig(path, relGitDir string, m *matcher, col *collector) {
	data, err := os.ReadFile(path)
	if err != nil {
		return
	}
	rel := filepath.ToSlash(filepath.Join(relGitDir, "config"))
	for _, mm := range gitURLRe.FindAllSubmatch(data, -1) {
		url := string(mm[1])
		host := GitHost(url)
		for _, n := range m.git {
			if host == n.s || strings.HasSuffix(host, "."+n.s) {
				col.add(n.vendor, Evidence{Kind: KindGit, Detail: "git remote " + url, File: rel})
			}
		}
	}
}
