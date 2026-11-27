package migrate

import (
	"bytes"
	"fmt"
	"regexp"
	"strings"
)

func init() {
	register(&Automation{
		ID:          "bunny-fonts",
		Title:       "Google Fonts → Bunny Fonts",
		Description: "Rewrites fonts.googleapis.com / fonts.gstatic.com references in web files to the API-compatible fonts.bunny.net.",
		Plan:        planBunnyFonts,
	})
	register(&Automation{
		ID:          "analytics-swap",
		Title:       "Google Analytics → EU analytics",
		Description: "Replaces gtag.js / Google Tag Manager snippets in HTML templates with the snippet of the chosen analytics tool.",
		Params: []ParamSpec{
			{Name: "domain", Description: "site domain (Plausible data-domain)"},
			{Name: "code", Description: "site identification code (Pirsch)"},
		},
		Plan: planAnalyticsSwap,
	})
}

var fontReplacer = strings.NewReplacer(
	"https://fonts.googleapis.com", "https://fonts.bunny.net",
	"//fonts.googleapis.com", "//fonts.bunny.net",
	"fonts.googleapis.com", "fonts.bunny.net",
	"https://fonts.gstatic.com", "https://fonts.bunny.net",
	"//fonts.gstatic.com", "//fonts.bunny.net",
	"fonts.gstatic.com", "fonts.bunny.net",
)

func planBunnyFonts(ctx *Context) (*Result, error) {
	res := &Result{}
	err := walkText(ctx.Root, webExts, func(rel string, data []byte) error {
		if !bytes.Contains(data, []byte("fonts.googleapis.com")) && !bytes.Contains(data, []byte("fonts.gstatic.com")) {
			return nil
		}
		out := fontReplacer.Replace(string(data))
		if out != string(data) {
			res.Changes = append(res.Changes, Change{Kind: Modify, Path: rel, Original: data, Content: []byte(out), Summary: "use fonts.bunny.net"})
		}
		return nil
	})
	if len(res.Changes) > 0 {
		res.Notes = append(res.Notes,
			"Update your Content-Security-Policy: allow https://fonts.bunny.net in style-src and font-src.",
			"Bunny Fonts mirrors the Google Fonts catalogue; verify that every family you use renders correctly.")
	}
	return res, err
}

var (
	gtagRe        = regexp.MustCompile(`(?s)(?:<!--[^>]*?(?:Google|gtag|Analytics)[^>]*?-->\s*)?<script[^>]*src=["'](?:https:)?//www\.googletagmanager\.com/gtag/js\?id=[^"']+["'][^>]*>\s*</script>\s*<script[^>]*>[^<]*?gtag\([^<]*?</script>`)
	gtmRe         = regexp.MustCompile(`(?s)<!--\s*Google Tag Manager\s*-->.*?<!--\s*End Google Tag Manager\s*-->`)
	gtmNoscriptRe = regexp.MustCompile(`(?s)<!--\s*Google Tag Manager \(noscript\)\s*-->.*?<!--\s*End Google Tag Manager \(noscript\)\s*-->\s*`)
	uaRe          = regexp.MustCompile(`(?s)<script[^>]*>[^<]*?google-analytics\.com/(?:analytics|ga)\.js[^<]*?</script>`)
)

func planAnalyticsSwap(ctx *Context) (*Result, error) {
	alt := ctx.Alt
	if alt == nil && ctx.Vendor != nil {
		alt = ctx.AltFor(ctx.Vendor)
	}
	if alt == nil || alt.AnalyticsSnippet == "" {
		name := "this alternative"
		if alt != nil {
			name = alt.Name
		}
		return nil, fmt.Errorf("%s has no drop-in snippet; choose one of: plausible, pirsch, simple-analytics", name)
	}
	snippet := alt.AnalyticsSnippet
	for _, p := range []string{"domain", "code"} {
		if strings.Contains(snippet, "{{"+p+"}}") {
			v := ctx.Param(p, "")
			if v == "" {
				return nil, fmt.Errorf("%s needs a %q parameter: --set %s=<value>", alt.Name, p, p)
			}
			snippet = strings.ReplaceAll(snippet, "{{"+p+"}}", v)
		}
	}
	res := &Result{}
	var manual []string
	err := walkText(ctx.Root, webExts, func(rel string, data []byte) error {
		s := string(data)
		if !strings.Contains(s, "googletagmanager.com") && !strings.Contains(s, "google-analytics.com") {
			return nil
		}
		out := gtagRe.ReplaceAllLiteralString(s, snippet)
		out = gtmNoscriptRe.ReplaceAllLiteralString(out, "")
		out = gtmRe.ReplaceAllLiteralString(out, snippet)
		out = uaRe.ReplaceAllLiteralString(out, snippet)
		if out != s {
			res.Changes = append(res.Changes, Change{Kind: Modify, Path: rel, Original: data, Content: []byte(out), Summary: "→ " + alt.Name})
		}
		if strings.Contains(out, "googletagmanager.com") || strings.Contains(out, "google-analytics.com") || strings.Contains(out, "gtag(") {
			manual = append(manual, rel)
		}
		return nil
	})
	for _, m := range manual {
		res.Notes = append(res.Notes, "Remaining Google Analytics references in "+m+" (custom events / gtag() calls) need manual porting.")
	}
	if len(res.Changes) > 0 {
		res.Notes = append(res.Notes,
			"Add the site in your "+alt.Name+" dashboard ("+alt.URL+").",
			"If you removed Google Tag Manager, re-add any other tags it was loading.",
			"Review your cookie banner and privacy policy — cookieless analytics may not need consent.")
	}
	return res, err
}
