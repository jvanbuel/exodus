package scan

import (
	"net"
	"path/filepath"
	"runtime"
	"testing"

	"github.com/jvanbuel/exodus/internal/catalog"
)

func sampleRoot(t *testing.T) string {
	_, file, _, _ := runtime.Caller(0)
	return filepath.Join(filepath.Dir(file), "..", "..", "testdata", "sample-stack")
}

func TestScanSampleStack(t *testing.T) {
	rep, err := Run(Options{Root: sampleRoot(t)})
	if err != nil {
		t.Fatal(err)
	}
	want := []string{
		"google-fonts", "google-analytics", "aws", "openai", "anthropic", "sentry", "stripe",
		"firebase", "algolia", "vercel", "sendgrid", "datadog", "slack", "github", "docker-hub",
		"mongodb-atlas", "route53",
	}
	for _, id := range want {
		if _, ok := rep.Hit(id); !ok {
			t.Errorf("expected vendor %q to be detected", id)
		}
	}
	if _, ok := rep.Hit("gcp"); ok {
		t.Errorf("gcp must not be detected (fonts.googleapis.com is not GCP)")
	}
	// The Dockerfile's second stage "FROM base" must not count as a Docker Hub image.
	h, _ := rep.Hit("docker-hub")
	for _, e := range h.Evidence {
		if e.Detail == "image base (Docker Hub)" {
			t.Errorf("build stage alias reported as image: %+v", e)
		}
	}
}

func TestIsDockerHub(t *testing.T) {
	cases := map[string]bool{
		"node:20": true, "library/node": true, "datadog/agent:7": true, "docker.io/foo/bar": true,
		"ghcr.io/a/b": false, "quay.io/x/y": false, "localhost/x": false, "registry:5000/x": false,
		"${IMAGE}": false, "scratch": false,
	}
	for in, want := range cases {
		if got := IsDockerHub(in); got != want {
			t.Errorf("IsDockerHub(%q) = %v, want %v", in, got, want)
		}
	}
}

func TestGitHost(t *testing.T) {
	cases := map[string]string{
		"git@github.com:acme/shop.git":           "github.com",
		"https://github.com/acme/shop":           "github.com",
		"ssh://git@gitlab.com:2222/a/b.git":      "gitlab.com",
		"https://user:tok@bitbucket.org/a/b.git": "bitbucket.org",
	}
	for in, want := range cases {
		if got := GitHost(in); got != want {
			t.Errorf("GitHost(%q) = %q, want %q", in, got, want)
		}
	}
}

func TestDomainScan(t *testing.T) {
	oldMX, oldNS := lookupMX, lookupNS
	defer func() { lookupMX, lookupNS = oldMX, oldNS }()
	lookupMX = func(string) ([]*net.MX, error) { return []*net.MX{{Host: "aspmx.l.google.com."}}, nil }
	lookupNS = func(string) ([]*net.NS, error) { return []*net.NS{{Host: "ns-1.awsdns-01.org."}}, nil }
	rep, err := Run(Options{Domains: []string{"example.com"}})
	if err != nil {
		t.Fatal(err)
	}
	for _, id := range []string{"google-workspace", "route53"} {
		if _, ok := rep.Hit(id); !ok {
			t.Errorf("expected %s from DNS", id)
		}
	}
}

func TestPyProjectParsing(t *testing.T) {
	data := []byte(`
[project]
dependencies = ["boto3>=1", "requests"]
[project.optional-dependencies]
llm = ["openai[datalib]>=1"]
[tool.poetry.dependencies]
python = "^3.12"
stripe = "^9"
[dependency-groups]
dev = ["sentry-sdk"]
`)
	col := newCollector(nil)
	m := newMatcher(catalog.Default())
	scanPyProject("pyproject.toml", data, m, col)
	for _, id := range []string{"aws", "openai", "stripe", "sentry"} {
		if _, ok := col.hits[id]; !ok {
			t.Errorf("expected %s from pyproject", id)
		}
	}
}
