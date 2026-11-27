package migrate

import (
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"strings"

	"github.com/jvanbuel/exodus/internal/scan"
)

func init() {
	register(&Automation{
		ID:          "forge-migrate",
		Title:       "Move git hosting to Codeberg / Forgejo",
		Description: "Adds the new forge as a git remote, pushes all branches and tags, and ports GitHub Actions workflows to .forgejo/workflows.",
		Params: []ParamSpec{
			{Name: "remote", Description: "URL of the new repository (derived from origin for Codeberg)"},
			{Name: "remote-name", Description: "name of the new git remote", Default: "<alternative id>"},
			{Name: "push", Description: "push branches and tags", Default: "true"},
			{Name: "workflows", Description: "port .github/workflows", Default: "true"},
			{Name: "runs-on", Description: "replace runs-on labels with this runner label (e.g. codeberg-small)"},
		},
		Plan: planForge,
	})
}

var repoPathRe = regexp.MustCompile(`^(?:[a-z+]+://)?(?:[^@/]+@)?([^/:]+)[:/](.+?)(?:\.git)?/?$`)

// DeriveRemote maps a remote URL on one host to the same owner/repo on newHost,
// preserving SSH vs HTTPS style.
func DeriveRemote(origin, newHost string) (string, bool) {
	m := repoPathRe.FindStringSubmatch(strings.TrimSpace(origin))
	if m == nil {
		return "", false
	}
	path := m[2]
	if strings.HasPrefix(origin, "git@") || strings.HasPrefix(origin, "ssh://") {
		return fmt.Sprintf("git@%s:%s.git", newHost, path), true
	}
	return fmt.Sprintf("https://%s/%s.git", newHost, path), true
}

// gitRemotes returns remote name -> configured URL (without insteadOf rewrites).
func gitRemotes(root string) map[string]string {
	remotes := map[string]string{}
	out, err := exec.Command("git", "-C", root, "config", "--get-regexp", `^remote\..*\.url$`).Output()
	if err != nil {
		return remotes
	}
	for _, l := range strings.Split(string(out), "\n") {
		key, url, ok := strings.Cut(strings.TrimSpace(l), " ")
		if !ok {
			continue
		}
		name := strings.TrimSuffix(strings.TrimPrefix(key, "remote."), ".url")
		remotes[name] = url
	}
	return remotes
}

var runsOnRe = regexp.MustCompile(`(?m)^(\s*runs-on:\s*).+$`)

func planForge(ctx *Context) (*Result, error) {
	if _, err := os.Stat(filepath.Join(ctx.Root, ".git")); err != nil {
		return nil, fmt.Errorf("%s is not the root of a git repository", ctx.Root)
	}
	alt := ctx.Alt
	if alt == nil && ctx.Vendor != nil {
		alt = ctx.AltFor(ctx.Vendor)
	}
	if alt == nil {
		return nil, fmt.Errorf("choose a target with --to codeberg|forgejo")
	}
	res := &Result{}
	remotes := gitRemotes(ctx.Root)
	name := ctx.Param("remote-name", alt.ID)
	url := ctx.Param("remote", "")
	if url == "" && alt.GitHost != "" {
		for _, rn := range []string{"origin", "upstream"} {
			if u, ok := remotes[rn]; ok {
				url, _ = DeriveRemote(u, alt.GitHost)
				break
			}
		}
	}
	if url == "" {
		return nil, fmt.Errorf("cannot derive the new remote URL; pass --set remote=<url of the %s repository>", alt.Name)
	}
	if existing, ok := remotes[name]; ok {
		if existing != url {
			res.Notes = append(res.Notes, fmt.Sprintf("Remote %q already exists (%s); leaving it unchanged.", name, existing))
		}
	} else {
		res.Changes = append(res.Changes, Change{Kind: Command, Cmd: []string{"git", "remote", "add", name, url}, Summary: "add " + alt.Name + " remote"})
	}
	if ctx.Param("push", "true") == "true" {
		res.Changes = append(res.Changes,
			Change{Kind: Command, Cmd: []string{"git", "push", name, "--all"}, Summary: "push all branches"},
			Change{Kind: Command, Cmd: []string{"git", "push", name, "--tags"}, Summary: "push tags"},
		)
		if alt.GitHost != "" {
			res.Notes = append(res.Notes, fmt.Sprintf("Create the empty repository on %s first (or use its \"New migration\" importer to also bring issues, PRs, wiki and releases): https://%s/repo/migrate", alt.Name, alt.GitHost))
		}
	}
	if ctx.Param("workflows", "true") == "true" {
		wfDir := filepath.Join(ctx.Root, ".github", "workflows")
		entries, _ := os.ReadDir(wfDir)
		runsOn := ctx.Param("runs-on", "")
		ported := 0
		for _, e := range entries {
			if e.IsDir() || !(strings.HasSuffix(e.Name(), ".yml") || strings.HasSuffix(e.Name(), ".yaml")) {
				continue
			}
			target := filepath.ToSlash(filepath.Join(".forgejo", "workflows", e.Name()))
			if _, err := os.Stat(filepath.Join(ctx.Root, target)); err == nil {
				continue
			}
			data, err := os.ReadFile(filepath.Join(wfDir, e.Name()))
			if err != nil {
				continue
			}
			body := string(data)
			if runsOn != "" {
				body = runsOnRe.ReplaceAllString(body, "${1}"+runsOn)
			}
			header := "# Ported from .github/workflows/" + e.Name() + " by exodus.\n" +
				"# Forgejo Actions is largely GitHub Actions compatible; review runner labels,\n" +
				"# secrets and any GitHub-specific actions before relying on this workflow.\n"
			res.Changes = append(res.Changes, Change{Kind: Write, Path: target, Content: []byte(header + body), Summary: "port workflow"})
			ported++
			if strings.Contains(body, "github.event.pull_request") || strings.Contains(body, "actions/github-script") {
				res.Notes = append(res.Notes, target+": uses GitHub-specific APIs (github-script / pull_request payload) — verify on Forgejo.")
			}
		}
		if ported > 0 {
			res.Notes = append(res.Notes, "Enable Actions for the repository in its settings and recreate the repository secrets.")
			if runsOn == "" {
				res.Notes = append(res.Notes, "Runner labels such as ubuntu-latest may not exist on your forge; re-run with --set runs-on=<label> to rewrite them.")
			}
		}
	}
	for _, cfg := range []string{".gitlab-ci.yml", "bitbucket-pipelines.yml", ".circleci/config.yml"} {
		if _, err := os.Stat(filepath.Join(ctx.Root, cfg)); err == nil {
			res.Notes = append(res.Notes, cfg+" must be translated to .forgejo/workflows by hand.")
		}
	}
	if ctx.Report != nil {
		if h, ok := ctx.Report.Hit("github"); ok {
			for _, e := range h.Evidence {
				if e.Kind == scan.KindImage {
					res.Notes = append(res.Notes, "Container image on ghcr.io ("+e.Location()+") — push it to the forge's package registry.")
				}
			}
		}
	}
	res.Notes = append(res.Notes, "Once everything works, archive the old repository and point its README to the new home.")
	return res, nil
}
