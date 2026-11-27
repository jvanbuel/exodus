package scan

import (
	"bufio"
	"bytes"
	"net"
	"os"
	"path/filepath"
	"runtime"
	"strings"
)

// InstalledApps returns a set of lowercase application identifiers found on
// this machine (app bundle names, .desktop names/ids, Windows program dirs).
func InstalledApps() map[string]string {
	apps := map[string]string{} // lowercase id -> where
	home, _ := os.UserHomeDir()
	add := func(name, where string) {
		name = strings.TrimSpace(name)
		if name != "" {
			apps[strings.ToLower(name)] = where
		}
	}
	switch runtime.GOOS {
	case "darwin":
		for _, dir := range []string{"/Applications", filepath.Join(home, "Applications"), "/Applications/Utilities"} {
			entries, _ := os.ReadDir(dir)
			for _, e := range entries {
				if strings.HasSuffix(e.Name(), ".app") {
					add(strings.TrimSuffix(e.Name(), ".app"), filepath.Join(dir, e.Name()))
				}
			}
		}
	case "windows":
		for _, env := range []string{"ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"} {
			base := os.Getenv(env)
			if base == "" {
				continue
			}
			dirs := []string{base}
			if env == "LOCALAPPDATA" {
				dirs = []string{base, filepath.Join(base, "Programs")}
			}
			for _, dir := range dirs {
				entries, _ := os.ReadDir(dir)
				for _, e := range entries {
					if e.IsDir() {
						add(e.Name(), filepath.Join(dir, e.Name()))
					}
				}
			}
		}
	default:
		dirs := []string{
			"/usr/share/applications", "/usr/local/share/applications",
			filepath.Join(home, ".local/share/applications"),
			"/var/lib/flatpak/exports/share/applications",
			filepath.Join(home, ".local/share/flatpak/exports/share/applications"),
			"/var/lib/snapd/desktop/applications",
		}
		for _, dir := range dirs {
			entries, _ := os.ReadDir(dir)
			for _, e := range entries {
				if !strings.HasSuffix(e.Name(), ".desktop") {
					continue
				}
				p := filepath.Join(dir, e.Name())
				add(strings.TrimSuffix(e.Name(), ".desktop"), p)
				if n := desktopName(p); n != "" {
					add(n, p)
				}
			}
		}
	}
	return apps
}

func desktopName(path string) string {
	f, err := os.Open(path)
	if err != nil {
		return ""
	}
	defer f.Close()
	sc := bufio.NewScanner(f)
	for sc.Scan() {
		if l := sc.Text(); strings.HasPrefix(l, "Name=") {
			return strings.TrimPrefix(l, "Name=")
		}
	}
	return ""
}

// homeContentFiles are configuration files whose content is inspected.
var homeContentFiles = []string{".kube/config", ".docker/config.json", ".npmrc", ".gitconfig", ".config/rclone/rclone.conf"}

func scanSystem(m *matcher, col *collector) []string {
	var warns []string
	for id, where := range InstalledApps() {
		for _, vid := range m.apps[id] {
			col.add(vid, Evidence{Kind: KindApp, Detail: "installed app " + id, File: where})
		}
	}
	home, err := os.UserHomeDir()
	if err != nil {
		return append(warns, "cannot determine home directory: "+err.Error())
	}
	for _, n := range m.home {
		p := filepath.Join(home, n.s)
		if _, err := os.Stat(p); err == nil {
			col.add(n.vendor, Evidence{Kind: KindHome, Detail: "config ~/" + n.s, File: p})
		}
	}
	for _, f := range homeContentFiles {
		p := filepath.Join(home, f)
		data, err := os.ReadFile(p)
		if err != nil || bytes.IndexByte(data, 0) >= 0 {
			continue
		}
		for _, n := range m.content {
			if idx := bytes.Index(data, []byte(n.s)); idx >= 0 {
				col.add(n.vendor, Evidence{Kind: KindHome, Detail: "~/" + f + " references " + n.s, File: p, Line: bytes.Count(data[:idx], []byte("\n")) + 1})
			}
		}
	}
	return warns
}

// Resolver is overridable for tests.
var (
	lookupMX = net.LookupMX
	lookupNS = net.LookupNS
)

func scanDomain(domain string, m *matcher, col *collector) []string {
	var warns []string
	domain = strings.TrimSuffix(strings.ToLower(strings.TrimSpace(domain)), ".")
	if mxs, err := lookupMX(domain); err != nil {
		warns = append(warns, "MX lookup for "+domain+": "+err.Error())
	} else {
		for _, mx := range mxs {
			host := strings.TrimSuffix(strings.ToLower(mx.Host), ".")
			for _, n := range m.mx {
				if host == n.s || strings.HasSuffix(host, "."+n.s) {
					col.add(n.vendor, Evidence{Kind: KindDNS, Detail: domain + " MX " + host})
				}
			}
		}
	}
	if nss, err := lookupNS(domain); err != nil {
		warns = append(warns, "NS lookup for "+domain+": "+err.Error())
	} else {
		for _, ns := range nss {
			host := strings.TrimSuffix(strings.ToLower(ns.Host), ".")
			for _, n := range m.ns {
				if strings.Contains(host, n.s) {
					col.add(n.vendor, Evidence{Kind: KindDNS, Detail: domain + " NS " + host})
				}
			}
		}
	}
	return warns
}
