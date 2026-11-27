//! Project-tree scanning: dependency manifests, IaC, images, paths and content.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::sync::LazyLock;

use anyhow::Result;
use regex::Regex;

use super::{Collector, Evidence, Kind, Matcher};

/// Directory names never descended into.
pub const SKIP_DIRS: &[&str] = &[
    "node_modules",
    "vendor",
    ".venv",
    "venv",
    "__pycache__",
    "dist",
    "build",
    "target",
    ".next",
    ".nuxt",
    ".svelte-kit",
    ".terraform",
    ".idea",
    "coverage",
    ".cache",
    "bower_components",
    "Pods",
    ".gradle",
    ".tox",
    ".mypy_cache",
    ".pytest_cache",
    ".exodus",
    ".turbo",
    ".parcel-cache",
    "site-packages",
    ".direnv",
];

const TEXT_EXT: &[&str] = &[
    "html",
    "htm",
    "js",
    "mjs",
    "cjs",
    "ts",
    "tsx",
    "jsx",
    "vue",
    "svelte",
    "astro",
    "css",
    "scss",
    "sass",
    "less",
    "py",
    "go",
    "rb",
    "php",
    "java",
    "kt",
    "cs",
    "rs",
    "ex",
    "exs",
    "yml",
    "yaml",
    "json",
    "toml",
    "tf",
    "tfvars",
    "hcl",
    "env",
    "ini",
    "cfg",
    "conf",
    "properties",
    "sh",
    "xml",
    "twig",
    "erb",
    "ejs",
    "hbs",
    "njk",
    "liquid",
    "swift",
    "dart",
    "scala",
    "sql",
];
const TEXT_NAMES: &[&str] = &[
    "Dockerfile",
    "Containerfile",
    "Procfile",
    "Makefile",
    "Jenkinsfile",
    ".npmrc",
    ".env",
    "Gemfile",
    "Pipfile",
];
const SKIP_FILES: &[&str] = &[
    "package-lock.json",
    "yarn.lock",
    "pnpm-lock.yaml",
    "poetry.lock",
    "Cargo.lock",
    "go.sum",
    "Gemfile.lock",
    "composer.lock",
    "uv.lock",
    "bun.lockb",
    "Pipfile.lock",
    ".terraform.lock.hcl",
];

/// Whether exodus inspects the content of a file with this name.
pub fn is_text_file(name: &str) -> bool {
    if SKIP_FILES.contains(&name)
        || name.ends_with(".min.js")
        || name.ends_with(".min.css")
        || name.ends_with(".map")
    {
        return false;
    }
    if TEXT_NAMES.contains(&name)
        || name.starts_with("Dockerfile")
        || name.starts_with(".env")
        || (name.starts_with("requirements") && name.ends_with(".txt"))
    {
        return true;
    }
    Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| TEXT_EXT.contains(&e.to_ascii_lowercase().as_str()))
}

/// An entry visited by [`walk`].
pub enum Entry<'a> {
    Dir {
        rel: &'a str,
        path: &'a Path,
        name: &'a str,
    },
    File {
        rel: &'a str,
        path: &'a Path,
        name: &'a str,
        size: u64,
    },
}

/// Walk `root` depth-first in sorted order without following symlinks.
/// The callback returns `false` for a directory to skip it. `.git` and
/// [`SKIP_DIRS`] are offered to the callback like any other directory.
pub fn walk(root: &Path, f: &mut dyn FnMut(Entry) -> bool) {
    fn rec(root: &Path, dir: &Path, f: &mut dyn FnMut(Entry) -> bool) {
        let Ok(rd) = fs::read_dir(dir) else { return };
        let mut entries: Vec<_> = rd.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let Ok(ft) = e.file_type() else { continue };
            let path = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            if ft.is_dir() {
                if f(Entry::Dir {
                    rel: &rel,
                    path: &path,
                    name: &name,
                }) {
                    rec(root, &path, f);
                }
            } else if ft.is_file() {
                let size = e.metadata().map(|m| m.len()).unwrap_or(0);
                f(Entry::File {
                    rel: &rel,
                    path: &path,
                    name: &name,
                    size,
                });
            }
        }
    }
    rec(root, root, f)
}

/// Read a file as text, `None` for binary or unreadable files.
pub(crate) fn read_text(path: &Path) -> Option<String> {
    let data = fs::read(path).ok()?;
    if data.contains(&0) {
        return None;
    }
    Some(String::from_utf8_lossy(&data).into_owned())
}

pub(crate) fn line_of(data: &str, idx: usize) -> usize {
    data[..idx].bytes().filter(|&b| b == b'\n').count() + 1
}

fn find_line(data: &str, needle: &str) -> usize {
    data.find(needle).map(|i| line_of(data, i)).unwrap_or(0)
}

pub(crate) fn scan_project(
    root: &Path,
    max: u64,
    m: &Matcher,
    col: &mut Collector,
) -> Result<(usize, Vec<String>)> {
    if !root.is_dir() {
        anyhow::bail!("{} is not a directory", root.display());
    }
    let mut files = 0;
    walk(root, &mut |e| match e {
        Entry::Dir { rel, path, name } => {
            if name == ".git" {
                scan_git_config(&path.join("config"), rel, m, col);
                return false;
            }
            if SKIP_DIRS.contains(&name) {
                return false;
            }
            match_path(rel, m, col);
            true
        }
        Entry::File {
            rel,
            path,
            name,
            size,
        } => {
            match_path(rel, m, col);
            if !is_text_file(name) || size > max {
                return true;
            }
            if let Some(data) = read_text(path) {
                files += 1;
                scan_file(rel, name, &data, m, col);
            }
            true
        }
    });
    Ok((files, vec![]))
}

fn match_path(rel: &str, m: &Matcher, col: &mut Collector) {
    for (p, v) in &m.paths {
        if rel == p || rel.ends_with(&format!("/{p}")) {
            col.add(
                v,
                Evidence::new(Kind::Path, format!("found {p}")).in_file(rel),
            );
        }
    }
}

pub(crate) fn scan_file(rel: &str, name: &str, data: &str, m: &Matcher, col: &mut Collector) {
    match name {
        "package.json" => scan_package_json(rel, data, m, col),
        "pyproject.toml" | "Pipfile" => scan_pyproject(rel, data, m, col),
        "go.mod" => scan_go_mod(rel, data, m, col),
        "Cargo.toml" => scan_cargo(rel, data, m, col),
        "Gemfile" => scan_gemfile(rel, data, m, col),
        _ if name.starts_with("requirements") && name.ends_with(".txt") => {
            scan_requirements(rel, data, m, col)
        }
        _ => {}
    }
    let ext = Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if ext == "tf" {
        scan_terraform(rel, data, m, col);
    }
    if name.starts_with("Dockerfile") || name.starts_with("Containerfile") || ext == "dockerfile" {
        scan_dockerfile(rel, data, m, col);
    }
    if ext == "yml" || ext == "yaml" {
        static IMAGE: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r#"(?m)^\s*-?\s*image:\s*["']?([^\s"'#]+)"#).unwrap());
        for c in IMAGE.captures_iter(data) {
            let g = c.get(1).unwrap();
            match_image(g.as_str(), rel, line_of(data, g.start()), m, col);
        }
    }
    for (needle, v) in &m.content {
        if let Some(i) = data.find(needle.as_str()) {
            col.add(
                v,
                Evidence::new(Kind::Content, format!("references {needle}"))
                    .at(rel, line_of(data, i)),
            );
        }
    }
}

fn add_package(eco: &str, pkg: &str, rel: &str, line: usize, m: &Matcher, col: &mut Collector) {
    for v in m.package_vendors(eco, pkg) {
        col.add(
            &v,
            Evidence::new(Kind::Package, format!("{eco} {pkg}")).at(rel, line),
        );
    }
}

fn scan_package_json(rel: &str, data: &str, m: &Matcher, col: &mut Collector) {
    let Ok(serde_json::Value::Object(pj)) = serde_json::from_str::<serde_json::Value>(data) else {
        return;
    };
    for k in [
        "dependencies",
        "devDependencies",
        "peerDependencies",
        "optionalDependencies",
    ] {
        if let Some(serde_json::Value::Object(deps)) = pj.get(k) {
            for name in deps.keys() {
                add_package(
                    "npm",
                    name,
                    rel,
                    find_line(data, &format!("\"{name}\"")),
                    m,
                    col,
                );
            }
        }
    }
}

static REQ_NAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*([A-Za-z0-9][A-Za-z0-9._-]*)").unwrap());

fn pep508_name(s: &str) -> Option<&str> {
    REQ_NAME.captures(s).map(|c| c.get(1).unwrap().as_str())
}

fn scan_requirements(rel: &str, data: &str, m: &Matcher, col: &mut Collector) {
    for (i, line) in data.lines().enumerate() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') || t.starts_with('-') {
            continue;
        }
        if let Some(n) = pep508_name(line) {
            add_package("pypi", n, rel, i + 1, m, col);
        }
    }
}

fn scan_pyproject(rel: &str, data: &str, m: &Matcher, col: &mut Collector) {
    let Ok(doc) = data.parse::<toml::Table>() else {
        return;
    };
    let mut names: Vec<String> = vec![];
    fn is_deps(k: &str) -> bool {
        let k = k.to_lowercase();
        k.contains("dependencies")
            || k == "packages"
            || k == "dev-packages"
            || k == "dependency-groups"
    }
    fn add_list(items: &[toml::Value], out: &mut Vec<String>) {
        out.extend(
            items
                .iter()
                .filter_map(|i| i.as_str())
                .filter_map(pep508_name)
                .map(String::from),
        );
    }
    fn rec(t: &toml::Table, out: &mut Vec<String>) {
        for (k, v) in t {
            if !is_deps(k) {
                if let Some(sub) = v.as_table() {
                    rec(sub, out);
                }
                continue;
            }
            match v {
                toml::Value::Array(a) => add_list(a, out), // PEP 621
                toml::Value::Table(dt) => {
                    for (name, spec) in dt {
                        match spec.as_array() {
                            Some(a) => add_list(a, out), // optional-dependencies / dependency-groups
                            None => out.push(name.clone()), // poetry / Pipfile: name = "^1"
                        }
                    }
                }
                _ => {}
            }
        }
    }
    rec(&doc, &mut names);
    let mut seen = HashSet::new();
    for n in names {
        if !n.eq_ignore_ascii_case("python") && seen.insert(n.clone()) {
            add_package("pypi", &n, rel, find_line(data, &n), m, col);
        }
    }
}

fn scan_go_mod(rel: &str, data: &str, m: &Matcher, col: &mut Collector) {
    let mut in_block = false;
    for (i, line) in data.lines().enumerate() {
        let mut l = line.trim();
        if l.starts_with("require (") {
            in_block = true;
            continue;
        }
        if in_block && l == ")" {
            in_block = false;
            continue;
        }
        if let Some(rest) = l.strip_prefix("require ") {
            l = rest;
        } else if !in_block {
            continue;
        }
        if let Some(f) = l.split_whitespace().next().filter(|f| !f.starts_with("//")) {
            add_package("go", f, rel, i + 1, m, col);
        }
    }
}

fn scan_cargo(rel: &str, data: &str, m: &Matcher, col: &mut Collector) {
    let Ok(doc) = data.parse::<toml::Table>() else {
        return;
    };
    fn rec(t: &toml::Table, out: &mut Vec<String>) {
        for (k, v) in t {
            if let Some(sub) = v.as_table() {
                if k.ends_with("dependencies") {
                    out.extend(sub.keys().cloned());
                } else {
                    rec(sub, out);
                }
            }
        }
    }
    let mut names = vec![];
    rec(&doc, &mut names);
    for n in names {
        add_package("cargo", &n, rel, find_line(data, &n), m, col);
    }
}

fn scan_gemfile(rel: &str, data: &str, m: &Matcher, col: &mut Collector) {
    static GEM: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?m)^\s*gem\s+['"]([^'"]+)['"]"#).unwrap());
    for c in GEM.captures_iter(data) {
        let g = c.get(1).unwrap();
        add_package("gem", g.as_str(), rel, line_of(data, g.start()), m, col);
    }
}

fn scan_terraform(rel: &str, data: &str, m: &Matcher, col: &mut Collector) {
    static RES: LazyLock<[Regex; 3]> = LazyLock::new(|| {
        [
            Regex::new(r#"(?m)^\s*provider\s+"([a-z0-9_-]+)""#).unwrap(),
            Regex::new(r#"(?m)source\s*=\s*"(?:[a-z0-9.-]+/)?[A-Za-z0-9_-]+/([a-z0-9_-]+)""#)
                .unwrap(),
            Regex::new(r#"(?m)^\s*(?:resource|data)\s+"([a-z0-9]+)_[a-z0-9_]+"\s+""#).unwrap(),
        ]
    });
    let mut found: HashMap<String, usize> = HashMap::new();
    for re in RES.iter() {
        for c in re.captures_iter(data) {
            let g = c.get(1).unwrap();
            found
                .entry(g.as_str().to_string())
                .or_insert_with(|| line_of(data, g.start()));
        }
    }
    for (p, line) in found {
        for v in m.tf.get(&p).into_iter().flatten() {
            col.add(
                v,
                Evidence::new(Kind::Terraform, format!("terraform provider {p}")).at(rel, line),
            );
        }
    }
}

fn scan_dockerfile(rel: &str, data: &str, m: &Matcher, col: &mut Collector) {
    static FROM: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?mi)^\s*FROM\s+(?:--platform=\S+\s+)?(\S+)(?:\s+AS\s+(\S+))?").unwrap()
    });
    let mut stages = HashSet::new();
    for c in FROM.captures_iter(data) {
        let img = c.get(1).unwrap();
        if !stages.contains(&img.as_str().to_lowercase()) {
            match_image(img.as_str(), rel, line_of(data, img.start()), m, col);
        }
        if let Some(alias) = c.get(2) {
            stages.insert(alias.as_str().to_lowercase());
        }
    }
}

/// Whether an image reference resolves to Docker Hub.
pub fn is_docker_hub(img: &str) -> bool {
    if img.is_empty() || img == "scratch" || img.contains(['$', '{', '}']) {
        return false;
    }
    let Some((first, _)) = img.split_once('/') else {
        return true;
    }; // "node:20" → library/node
    matches!(
        first,
        "docker.io" | "index.docker.io" | "registry-1.docker.io"
    ) || (!first.contains(['.', ':']) && first != "localhost")
}

fn match_image(img: &str, rel: &str, line: usize, m: &Matcher, col: &mut Collector) {
    if img.contains(['$', '{', '}']) {
        return;
    }
    let hub = is_docker_hub(img);
    for (needle, v) in &m.images {
        if needle == "@dockerhub" {
            if hub {
                col.add(
                    v,
                    Evidence::new(Kind::Image, format!("image {img} (Docker Hub)")).at(rel, line),
                );
            }
        } else if img.contains(needle.as_str()) {
            col.add(
                v,
                Evidence::new(Kind::Image, format!("image {img}")).at(rel, line),
            );
        }
    }
}

/// Host part of a git remote URL.
pub fn git_host(url: &str) -> String {
    let mut u = url;
    if let Some(i) = u.find("://") {
        u = &u[i + 3..];
    }
    if let Some(i) = u.find('@') {
        u = &u[i + 1..];
    }
    let u = u.split('/').next().unwrap_or("");
    u.split(':').next().unwrap_or("").to_lowercase()
}

fn scan_git_config(path: &Path, rel_git: &str, m: &Matcher, col: &mut Collector) {
    static URL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^\s*url\s*=\s*(\S+)").unwrap());
    let Ok(data) = fs::read_to_string(path) else {
        return;
    };
    let rel = format!("{rel_git}/config");
    for c in URL.captures_iter(&data) {
        let url = &c[1];
        let host = git_host(url);
        for (h, v) in &m.git {
            if host == *h || host.ends_with(&format!(".{h}")) {
                col.add(
                    v,
                    Evidence::new(Kind::Git, format!("git remote {url}")).in_file(&rel),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::catalog;

    #[test]
    fn docker_hub() {
        for (img, want) in [
            ("node:20", true),
            ("library/node", true),
            ("datadog/agent:7", true),
            ("docker.io/foo/bar", true),
            ("ghcr.io/a/b", false),
            ("quay.io/x/y", false),
            ("localhost/x", false),
            ("registry:5000/x", false),
            ("${IMAGE}", false),
            ("scratch", false),
        ] {
            assert_eq!(is_docker_hub(img), want, "{img}");
        }
    }

    #[test]
    fn git_hosts() {
        for (url, want) in [
            ("git@github.com:acme/shop.git", "github.com"),
            ("https://github.com/acme/shop", "github.com"),
            ("ssh://git@gitlab.com:2222/a/b.git", "gitlab.com"),
            ("https://user:tok@bitbucket.org/a/b.git", "bitbucket.org"),
        ] {
            assert_eq!(git_host(url), want);
        }
    }

    #[test]
    fn pyproject_variants() {
        let data = r#"
[project]
dependencies = ["boto3>=1", "requests"]
[project.optional-dependencies]
llm = ["openai[datalib]>=1"]
[tool.poetry.dependencies]
python = "^3.12"
stripe = "^9"
[dependency-groups]
dev = ["sentry-sdk"]
"#;
        let m = Matcher::new(catalog());
        let mut col = Collector::default();
        scan_pyproject("pyproject.toml", data, &m, &mut col);
        for v in ["aws", "openai", "stripe", "sentry"] {
            assert!(col.has(v), "{v}");
        }
    }

    #[test]
    fn cargo_and_gomod() {
        let m = Matcher::new(catalog());
        let mut col = Collector::default();
        scan_cargo("Cargo.toml", "[dependencies]\naws-sdk-s3 = \"1\"\n[target.'cfg(unix)'.dev-dependencies]\nasync-openai = \"0.2\"\n", &m, &mut col);
        scan_go_mod("go.mod", "module x\n\nrequire (\n\tgithub.com/stripe/stripe-go/v76 v76.0.0\n)\nrequire github.com/getsentry/sentry-go v0.27.0\n", &m, &mut col);
        for v in ["aws", "openai", "stripe", "sentry"] {
            assert!(col.has(v), "{v}");
        }
    }
}
