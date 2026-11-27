package migrate

import (
	"fmt"
	"os/exec"
	"runtime"
	"strings"

	"github.com/jvanbuel/exodus/internal/catalog"
	"github.com/jvanbuel/exodus/internal/scan"
)

func init() {
	register(&Automation{
		ID:          "install-apps",
		Title:       "Install European desktop apps",
		Description: "Installs the chosen alternatives for detected desktop apps with Homebrew (macOS), Flatpak (Linux) or winget (Windows). Without --vendor it covers every detected app.",
		Params:      []ParamSpec{{Name: "manager", Description: "force a package manager: brew, flatpak or winget"}},
		Plan:        planInstallApps,
	})
}

// DetectPackageManager returns the preferred package manager on this OS.
func DetectPackageManager() string {
	order := map[string][]string{"darwin": {"brew"}, "windows": {"winget"}, "linux": {"flatpak", "brew"}}[runtime.GOOS]
	for _, m := range order {
		if _, err := exec.LookPath(m); err == nil {
			return m
		}
	}
	if len(order) > 0 {
		return order[0]
	}
	return "brew"
}

// InstallCommand builds the install command for an alternative.
func InstallCommand(manager string, a *catalog.Alternative) []string {
	id, ok := a.Install[manager]
	if !ok {
		return nil
	}
	switch manager {
	case "brew":
		return append([]string{"brew", "install"}, strings.Fields(id)...)
	case "flatpak":
		return []string{"flatpak", "install", "-y", "flathub", id}
	case "winget":
		return []string{"winget", "install", "-e", "--id", id}
	}
	return nil
}

func planInstallApps(ctx *Context) (*Result, error) {
	mgr := ctx.Param("manager", DetectPackageManager())
	var vendors []*catalog.Vendor
	if ctx.Vendor != nil {
		vendors = []*catalog.Vendor{ctx.Vendor}
	} else if ctx.Report != nil {
		for _, h := range ctx.Report.Hits {
			v, ok := ctx.Catalog.Vendor(h.VendorID)
			if !ok || !hasAutomation(v, "install-apps") {
				continue
			}
			for _, e := range h.Evidence {
				if e.Kind == scan.KindApp {
					vendors = append(vendors, v)
					break
				}
			}
		}
	}
	res := &Result{}
	if len(vendors) == 0 {
		res.Notes = append(res.Notes, "No installed US desktop apps detected (run `exodus scan --system`) and no --vendor given.")
		return res, nil
	}
	seen := map[string]bool{}
	installed := scan.InstalledApps()
	for _, v := range vendors {
		alt := ctx.AltFor(v)
		if alt == nil {
			continue
		}
		cmd := InstallCommand(mgr, alt)
		// Fall back to another installable alternative of this vendor.
		if cmd == nil {
			for _, o := range ctx.Catalog.AlternativesFor(v) {
				if c := InstallCommand(mgr, o); c != nil && (ctx.Alt == nil || ctx.Vendor == nil) {
					res.Notes = append(res.Notes, fmt.Sprintf("%s: %s is not installable via %s; using %s instead.", v.Name, alt.Name, mgr, o.Name))
					alt, cmd = o, c
					break
				}
			}
		}
		if cmd == nil {
			res.Notes = append(res.Notes, fmt.Sprintf("%s: install %s manually from %s", v.Name, alt.Name, alt.URL))
			continue
		}
		if seen[alt.ID] {
			continue
		}
		seen[alt.ID] = true
		if _, ok := installed[strings.ToLower(alt.Name)]; ok {
			res.Notes = append(res.Notes, alt.Name+" already appears to be installed.")
			continue
		}
		res.Changes = append(res.Changes, Change{Kind: Command, Cmd: cmd, Summary: fmt.Sprintf("replace %s with %s", v.Name, alt.Name)})
		if len(v.Steps) > 1 {
			res.Notes = append(res.Notes, fmt.Sprintf("%s → %s: %s", v.Name, alt.Name, strings.Join(v.Steps[1:], " ")))
		}
	}
	if _, err := exec.LookPath(mgr); err != nil && len(res.Changes) > 0 {
		res.Notes = append(res.Notes, mgr+" was not found on PATH — install it first or pass --set manager=<brew|flatpak|winget>.")
	}
	res.Notes = append(res.Notes, "Uninstall the US apps once you have moved your data over.")
	return res, nil
}

func hasAutomation(v *catalog.Vendor, id string) bool {
	for _, a := range v.Automations {
		if a == id {
			return true
		}
	}
	return false
}
