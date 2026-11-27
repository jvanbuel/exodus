//! Web-asset automations: Google Fonts and Google Analytics.

use std::sync::LazyLock;

use anyhow::{bail, Result};
use regex::Regex;

use super::{walk_text, Automation, Change, Context, Outcome, ParamSpec, WEB_EXTS};

pub static FONTS: Automation = Automation {
    id: "bunny-fonts",
    title: "Google Fonts → Bunny Fonts",
    description: "Rewrites fonts.googleapis.com / fonts.gstatic.com references in web files to the API-compatible fonts.bunny.net.",
    params: &[],
    needs_vendor: false,
    plan: plan_fonts,
};

pub static ANALYTICS: Automation = Automation {
    id: "analytics-swap",
    title: "Google Analytics → EU analytics",
    description: "Replaces gtag.js / Google Tag Manager snippets in HTML templates with the snippet of the chosen analytics tool.",
    params: &[
        ParamSpec { name: "domain", description: "site domain (Plausible data-domain)", default: "" },
        ParamSpec { name: "code", description: "site identification code (Pirsch)", default: "" },
    ],
    needs_vendor: false,
    plan: plan_analytics,
};

fn plan_fonts(ctx: &Context) -> Result<Outcome> {
    let mut o = Outcome::default();
    walk_text(ctx.root, Some(WEB_EXTS), &mut |rel, data| {
        if !data.contains("fonts.googleapis.com") && !data.contains("fonts.gstatic.com") {
            return;
        }
        let out = data
            .replace("fonts.googleapis.com", "fonts.bunny.net")
            .replace("fonts.gstatic.com", "fonts.bunny.net");
        if out != data {
            o.changes
                .push(Change::modify(rel, data, out, "use fonts.bunny.net"));
        }
    });
    if !o.changes.is_empty() {
        o.notes.push("Update your Content-Security-Policy: allow https://fonts.bunny.net in style-src and font-src.".into());
        o.notes.push("Bunny Fonts mirrors the Google Fonts catalogue; verify that every family you use renders correctly.".into());
    }
    Ok(o)
}

static GTAG: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?s)(?:<!--[^>]*?(?:Google|gtag|Analytics)[^>]*?-->\s*)?<script[^>]*src=["'](?:https:)?//www\.googletagmanager\.com/gtag/js\?id=[^"']+["'][^>]*>\s*</script>\s*<script[^>]*>[^<]*?gtag\([^<]*?</script>"#).unwrap()
});
static GTM: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?s)<!--\s*Google Tag Manager\s*-->.*?<!--\s*End Google Tag Manager\s*-->")
        .unwrap()
});
static GTM_NOSCRIPT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?s)<!--\s*Google Tag Manager \(noscript\)\s*-->.*?<!--\s*End Google Tag Manager \(noscript\)\s*-->\s*").unwrap()
});
static UA: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?s)<script[^>]*>[^<]*?google-analytics\.com/(?:analytics|ga)\.js[^<]*?</script>")
        .unwrap()
});

fn plan_analytics(ctx: &Context) -> Result<Outcome> {
    let alt = ctx.target();
    let Some(alt) = alt.filter(|a| !a.analytics_snippet.is_empty()) else {
        let name = alt.map(|a| a.name.as_str()).unwrap_or("this alternative");
        bail!("{name} has no drop-in snippet; choose one of: plausible, pirsch, simple-analytics");
    };
    let mut snippet = alt.analytics_snippet.clone();
    for p in ["domain", "code"] {
        let ph = format!("{{{{{p}}}}}");
        if snippet.contains(&ph) {
            let v = ctx.param(p, "");
            if v.is_empty() {
                bail!("{} needs a {p:?} parameter: --set {p}=<value>", alt.name);
            }
            snippet = snippet.replace(&ph, &v);
        }
    }
    let mut o = Outcome::default();
    let mut manual = vec![];
    walk_text(ctx.root, Some(WEB_EXTS), &mut |rel, data| {
        if !data.contains("googletagmanager.com") && !data.contains("google-analytics.com") {
            return;
        }
        let out = GTAG.replace_all(&data, regex::NoExpand(&snippet));
        let out = GTM_NOSCRIPT.replace_all(&out, "");
        let out = GTM.replace_all(&out, regex::NoExpand(&snippet));
        let out = UA.replace_all(&out, regex::NoExpand(&snippet)).into_owned();
        if ["googletagmanager.com", "google-analytics.com", "gtag("]
            .iter()
            .any(|n| out.contains(n))
        {
            manual.push(rel.to_string());
        }
        if out != data {
            o.changes
                .push(Change::modify(rel, data, out, format!("→ {}", alt.name)));
        }
    });
    for m in manual {
        o.notes.push(format!("Remaining Google Analytics references in {m} (custom events / gtag() calls) need manual porting."));
    }
    if !o.changes.is_empty() {
        o.notes.push(format!(
            "Add the site in your {} dashboard ({}).",
            alt.name, alt.url
        ));
        o.notes.push(
            "If you removed Google Tag Manager, re-add any other tags it was loading.".into(),
        );
        o.notes.push("Review your cookie banner and privacy policy — cookieless analytics may not need consent.".into());
    }
    Ok(o)
}

#[cfg(test)]
mod tests {
    use super::super::testutil::*;
    use crate::scan;

    #[test]
    fn fonts_and_analytics_end_to_end() {
        let dir = copy_sample();
        let root = dir.path();
        let o = run("bunny-fonts", root, "google-fonts", "bunny-fonts", &[]).unwrap();
        assert_eq!(o.changes.len(), 1);
        apply_quiet(root, &o);
        assert!(
            run("analytics-swap", root, "google-analytics", "plausible", &[]).is_err(),
            "domain is required"
        );
        let o = run(
            "analytics-swap",
            root,
            "google-analytics",
            "plausible",
            &[("domain", "shop.example")],
        )
        .unwrap();
        apply_quiet(root, &o);
        let html = std::fs::read_to_string(root.join("web/index.html")).unwrap();
        for bad in ["googleapis", "gstatic", "googletagmanager", "gtag("] {
            assert!(!html.contains(bad), "still contains {bad}:\n{html}");
        }
        assert!(
            html.contains(r#"data-domain="shop.example""#) && html.contains("fonts.bunny.net/css2")
        );
        let rep = scan::run(&scan::Options::project(root)).unwrap();
        assert!(rep.hit("google-fonts").is_none() && rep.hit("google-analytics").is_none());
    }
}
