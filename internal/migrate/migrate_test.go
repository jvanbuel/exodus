package migrate

import (
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"

	"github.com/jvanbuel/exodus/internal/catalog"
	"github.com/jvanbuel/exodus/internal/scan"
	"github.com/jvanbuel/exodus/internal/state"
)

// copySample copies testdata/sample-stack into a temp dir.
func copySample(t *testing.T) string {
	t.Helper()
	src, _ := filepath.Abs("../../testdata/sample-stack")
	dst := t.TempDir()
	err := filepath.Walk(src, func(p string, info os.FileInfo, err error) error {
		if err != nil {
			return err
		}
		rel, _ := filepath.Rel(src, p)
		target := filepath.Join(dst, rel)
		if info.IsDir() {
			return os.MkdirAll(target, 0o755)
		}
		data, err := os.ReadFile(p)
		if err != nil {
			return err
		}
		return os.WriteFile(target, data, 0o644)
	})
	if err != nil {
		t.Fatal(err)
	}
	return dst
}

func newCtx(t *testing.T, root, vendor, alt string, params map[string]string) *Context {
	t.Helper()
	cat := catalog.Default()
	rep, err := scan.Run(scan.Options{Root: root, Catalog: cat})
	if err != nil {
		t.Fatal(err)
	}
	st, _ := state.Load(root)
	ctx := &Context{Root: root, Catalog: cat, Report: rep, State: st, Params: params}
	if vendor != "" {
		ctx.Vendor, _ = cat.Vendor(vendor)
	}
	if alt != "" {
		ctx.Alt, _ = cat.Alternative(alt)
	}
	return ctx
}

func run(t *testing.T, id string, ctx *Context) *Result {
	t.Helper()
	a, ok := Get(id)
	if !ok {
		t.Fatalf("automation %s not registered", id)
	}
	res, err := a.Plan(ctx)
	if err != nil {
		t.Fatalf("%s: %v", id, err)
	}
	return res
}

func TestBunnyFontsAndAnalytics(t *testing.T) {
	root := copySample(t)
	res := run(t, "bunny-fonts", newCtx(t, root, "google-fonts", "bunny-fonts", nil))
	if len(res.Changes) != 1 {
		t.Fatalf("want 1 change, got %d", len(res.Changes))
	}
	if err := Apply(root, res.Changes, io.Discard); err != nil {
		t.Fatal(err)
	}
	if _, err := Get("analytics-swap"); !err {
		t.Fatal("analytics-swap missing")
	}
	a, _ := Get("analytics-swap")
	if _, err := a.Plan(newCtx(t, root, "google-analytics", "plausible", nil)); err == nil {
		t.Fatal("expected error when plausible domain is missing")
	}
	res = run(t, "analytics-swap", newCtx(t, root, "google-analytics", "plausible", map[string]string{"domain": "shop.example"}))
	if err := Apply(root, res.Changes, io.Discard); err != nil {
		t.Fatal(err)
	}
	html, _ := os.ReadFile(filepath.Join(root, "web/index.html"))
	s := string(html)
	for _, bad := range []string{"googleapis", "gstatic", "googletagmanager", "gtag("} {
		if strings.Contains(s, bad) {
			t.Errorf("index.html still contains %q:\n%s", bad, s)
		}
	}
	if !strings.Contains(s, `data-domain="shop.example"`) || !strings.Contains(s, "fonts.bunny.net/css2") {
		t.Errorf("replacement missing:\n%s", s)
	}
	// Rescan: both vendors gone.
	rep, _ := scan.Run(scan.Options{Root: root})
	for _, id := range []string{"google-fonts", "google-analytics"} {
		if _, ok := rep.Hit(id); ok {
			t.Errorf("%s still detected after migration", id)
		}
	}
}

func TestTerraformScaffold(t *testing.T) {
	root := copySample(t)
	res := run(t, "terraform-scaffold", newCtx(t, root, "aws", "hetzner", nil))
	var mapping string
	for _, c := range res.Changes {
		if strings.HasSuffix(c.Path, "MAPPING.md") {
			mapping = string(c.Content)
		}
	}
	for _, want := range []string{"hcloud_server", "aws_glue_job.etl", "no native equivalent"} {
		if !strings.Contains(mapping, want) {
			t.Errorf("mapping missing %q:\n%s", want, mapping)
		}
	}
	if c, tt, _, _ := MapResource("azurerm_dns_cname_record", "scaleway"); c != "DNS record" || tt != "scaleway_domain_record" {
		t.Errorf("azurerm_dns_cname_record mapped to %q/%q", c, tt)
	}
}

func TestRcloneUsesTerraformBuckets(t *testing.T) {
	root := copySample(t)
	res := run(t, "rclone-s3", newCtx(t, root, "aws", "scaleway", nil))
	var script string
	for _, c := range res.Changes {
		if strings.HasSuffix(c.Path, "sync.sh") {
			script = string(c.Content)
		}
	}
	if !strings.Contains(script, "acme-shop-assets") {
		t.Errorf("bucket from terraform missing from sync.sh:\n%s", script)
	}
}

func TestEnvEndpointsIdempotent(t *testing.T) {
	root := copySample(t)
	res := run(t, "env-endpoints", newCtx(t, root, "openai", "mistral", nil))
	if err := Apply(root, res.Changes, io.Discard); err != nil {
		t.Fatal(err)
	}
	res = run(t, "env-endpoints", newCtx(t, root, "openai", "mistral", nil))
	if len(res.Changes) != 0 {
		t.Errorf("second run should be a no-op, got %d changes", len(res.Changes))
	}
	res = run(t, "env-endpoints", newCtx(t, root, "openai", "scaleway", nil))
	if err := Apply(root, res.Changes, io.Discard); err != nil {
		t.Fatal(err)
	}
	data, _ := os.ReadFile(filepath.Join(root, ".env.exodus"))
	if strings.Count(string(data), ">>> exodus: openai") != 1 || !strings.Contains(string(data), "api.scaleway.ai") {
		t.Errorf("block not replaced:\n%s", data)
	}
}

func TestForgeMigrate(t *testing.T) {
	if _, err := exec.LookPath("git"); err != nil {
		t.Skip("git not installed")
	}
	root := copySample(t)
	for _, args := range [][]string{{"init", "-q"}, {"remote", "add", "origin", "git@github.com:acme/shop.git"}} {
		cmd := exec.Command("git", args...)
		cmd.Dir = root
		cmd.Env = append(os.Environ(), "GIT_CONFIG_GLOBAL=/dev/null")
		if out, err := cmd.CombinedOutput(); err != nil {
			t.Fatalf("git %v: %v %s", args, err, out)
		}
	}
	res := run(t, "forge-migrate", newCtx(t, root, "github", "codeberg", map[string]string{"push": "false"}))
	var sawRemote, sawWorkflow bool
	for _, c := range res.Changes {
		if c.Kind == Command && strings.Join(c.Cmd, " ") == "git remote add codeberg git@codeberg.org:acme/shop.git" {
			sawRemote = true
		}
		if c.Path == ".forgejo/workflows/ci.yml" {
			sawWorkflow = true
		}
	}
	if !sawRemote || !sawWorkflow {
		t.Errorf("unexpected changes: %+v", res.Changes)
	}
}

func TestDeriveRemote(t *testing.T) {
	cases := map[string]string{
		"git@github.com:acme/shop.git":     "git@codeberg.org:acme/shop.git",
		"https://github.com/acme/shop":     "https://codeberg.org/acme/shop.git",
		"https://github.com/acme/shop.git": "https://codeberg.org/acme/shop.git",
	}
	for in, want := range cases {
		if got, _ := DeriveRemote(in, "codeberg.org"); got != want {
			t.Errorf("DeriveRemote(%q) = %q, want %q", in, got, want)
		}
	}
}

func TestDiff(t *testing.T) {
	d := Diff("a\nb\nc\nd\ne\nf\ng", "a\nb\nc\nX\ne\nf\ng", 1)
	if !strings.Contains(d, "- d") || !strings.Contains(d, "+ X") || strings.Contains(d, "  a") {
		t.Errorf("unexpected diff:\n%s", d)
	}
}

func TestEveryCatalogAutomationExists(t *testing.T) {
	for _, v := range catalog.Default().Vendors {
		for _, a := range v.Automations {
			if _, ok := Get(a); !ok {
				t.Errorf("vendor %s references unknown automation %s", v.ID, a)
			}
		}
	}
}
