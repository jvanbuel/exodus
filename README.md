# exodus 🇪🇺

**Plan and automate your exodus from US vendors to European alternatives.**

`exodus` is a CLI and TUI that analyses your local software stack, finds the US
services you depend on, proposes European (or community open-source)
alternatives, lays out a phased migration path, and automates as much of the move
as it safely can.

```
 ★ exodus  ~/code/shop                                         sovereignty ████░░░░░░░░░░░░░░░░ 22%
╭────────────────────────────────────╮╭─────────────────────────────────────────────────────────╮
│Phase 1 Quick wins — web asse…      ││Amazon Web Services  US · Hyperscale cloud               │
│● Google Analytics / Tag Manager  • ││difficulty high · status ◐ in-progress                   │
│● Google Fonts                    • ││                                                         │
│Phase 2 SaaS, collaboration & d…    ││European alternatives                                    │
│○ OpenAI                          • ││★ Scaleway FR/EU                                         │
│◐ GitHub                          • ││  OVHcloud FR/EU                                         │
│○ Stripe                          • ││  Hetzner DE/EU                                          │
│Phase 3 Infrastructure, data & …    ││  …                                                      │
│› Amazon Web Services             • ││Automations                                              │
│○ Firebase                        • ││  [1] Map Terraform resources to an EU cloud             │
│                                    ││  [2] Copy object storage to an EU provider              │
╰────────────────────────────────────╯╰─────────────────────────────────────────────────────────╯
```

## Install

Exodus is a single static Rust binary (~4 MB).

```sh
cargo install --git https://github.com/jvanbuel/exodus
# or from a checkout
cargo build --release   # → target/release/exodus
```

## Quick start

```sh
cd my-project
exodus                       # interactive TUI: scan, choose, automate, track progress
exodus scan                  # what US vendors does this project use?
exodus scan --system         # …plus installed desktop apps and cloud CLI configs
exodus scan --domain acme.eu # …plus who runs your email (MX) and DNS (NS)
exodus plan -o EXODUS_PLAN.md
exodus migrate bunny-fonts            # dry run: shows a diff
exodus migrate bunny-fonts --apply    # do it
exodus status                         # sovereignty progress
```

Try it on the bundled demo project: `exodus testdata/sample-stack`.

## What it detects

| Source | Examples |
|---|---|
| Dependencies | `package.json`, `requirements*.txt`, `pyproject.toml`, `Pipfile`, `go.mod`, `Cargo.toml`, `Gemfile` |
| Infrastructure as code | Terraform providers & resources (`aws`, `google`, `azurerm`, `cloudflare`, `datadog`, …) |
| Containers | `Dockerfile` / Compose / Kubernetes images (Docker Hub, ghcr.io, ECR, GCR, ACR, …) |
| CI & platform config | `.github/workflows`, `.circleci`, `vercel.json`, `netlify.toml`, `firebase.json`, `wrangler.toml`, … |
| Source & config snippets | Google Fonts, gtag/GTM, reCAPTCHA, Stripe.js, `api.openai.com`, `*.mongodb.net`, `.env` keys, … |
| Git remotes | GitHub, GitLab.com, Bitbucket |
| Your machine (`--system`) | Installed apps (macOS `.app`, Linux `.desktop`/Flatpak/Snap, Windows Program Files), `~/.aws`, `~/.config/gcloud`, `~/.azure`, `~/.kube/config`, `~/.docker/config.json` |
| DNS (`--domain`) | MX → Google Workspace / Microsoft 365; NS → Cloudflare / Route 53 / Google Cloud DNS (built-in resolver: your system nameserver, falling back to Quad9) |

The knowledge base ([`src/catalog.yaml`](src/catalog.yaml), embedded in the binary)
covers 70+ vendors across 19 categories and almost 90 alternatives — Scaleway, OVHcloud,
Hetzner, STACKIT, IONOS, Exoscale, UpCloud, Clever Cloud, Scalingo, bunny.net,
deSEC, Codeberg/Forgejo, Mistral, Mollie, Adyen, Brevo, Plausible, Bugsink,
Zitadel, Nextcloud, Proton, Infomaniak, mailbox.org, Penpot, OpenProject,
Vivaldi, … Each alternative is tagged with its country and region (EU, EEA,
other European, or community open source).

## Migration path

Findings are ordered into three phases, easiest first, so you build momentum:

1. **Quick wins** — fonts, captcha, analytics, browser, search, desktop tools.
2. **SaaS & developer services** — office suite, chat, code hosting, payments,
   email APIs, monitoring, identity, AI APIs.
3. **Infrastructure & data** — DNS/CDN, PaaS, databases, data platforms,
   registries, hyperscale cloud.

Each vendor comes with concrete migration steps. Your chosen alternatives and
progress (`todo → in-progress → done / skipped`) are stored in
`.exodus/state.yaml`, so you can commit them and track the exodus as a team.
Vendors you have worked on that are no longer detected count as migrated.

## Automations

All automations are **dry-run by default** and show exactly which files they
write or modify (with diffs) and which commands they run. Add `--apply` to
execute (or press `y` in the TUI preview).

| Automation | What it does |
|---|---|
| `bunny-fonts` | Rewrites Google Fonts URLs to the API-compatible `fonts.bunny.net`. |
| `analytics-swap` | Replaces gtag.js / Google Tag Manager / analytics.js snippets with Plausible, Pirsch or Simple Analytics. |
| `forge-migrate` | Adds a Codeberg/Forgejo remote (derived from `origin`), pushes branches and tags, ports `.github/workflows` to `.forgejo/workflows`. |
| `env-endpoints` | Writes `.env.exodus` that re-points OpenAI-compatible SDKs to Mistral / Scaleway / OVHcloud, Sentry SDKs to Bugsink, or S3 SDKs to EU object storage. |
| `terraform-scaffold` | Inventories AWS/GCP/Azure Terraform resources and generates provider config, resource stubs and a `MAPPING.md` for Scaleway, OVHcloud, Hetzner, STACKIT, IONOS, Exoscale or UpCloud. |
| `dns-zone` | Reads your Cloudflare / Route 53 / Google Cloud DNS records from Terraform (or an exported zone file) and generates a clean BIND zone, an export script for the live zone, an import script for deSEC, bunny.net or Hetzner, and a `verify.sh` that compares every record on the old and new nameservers. Flags ALIAS records, Cloudflare-proxied records and computed values. |
| `rclone-s3` | Generates an rclone config and resumable `sync.sh` that copies S3/GCS/Azure Blob buckets (found in your Terraform) to EU S3-compatible storage. |
| `imapsync-email` | Generates an imapsync batch script to move every mailbox from Gmail / Microsoft 365 to Infomaniak, mailbox.org or Proton (via Bridge). |
| `install-apps` | Installs the European replacements for detected desktop apps with Homebrew, Flatpak or winget. |

```sh
exodus migrate list
exodus migrate analytics-swap --to plausible --set domain=shop.example
exodus migrate forge-migrate --to codeberg --set runs-on=codeberg-small --apply
exodus migrate env-endpoints --vendor openai --to mistral --apply
exodus migrate terraform-scaffold --vendor aws --to scaleway --apply
exodus migrate dns-zone --vendor route53 --to desec             # from Terraform
exodus migrate dns-zone --vendor cloudflare --to bunny --set domain=acme.eu --set zone-file=acme.eu.zone
exodus migrate rclone-s3 --vendor aws --to hetzner
exodus migrate install-apps --apply      # every detected desktop app
```

Generated artefacts go to `.exodus/<automation>/`.

## Other commands

```sh
exodus alternatives              # browse the whole catalogue
exodus alternatives slack        # details, steps and automations for one vendor
exodus alternatives analytics    # search by category or name
exodus choose aws hetzner        # record your choice
exodus mark aws done             # record progress
exodus plan --format json        # machine-readable plan (e.g. for tickets)
exodus scan --json
```

## TUI keys

| Key | Action |
|---|---|
| `↑/↓`, `j/k` | move between vendors |
| `tab`, `→` | focus alternatives; `enter` to choose |
| `space` / `s` | cycle status |
| `a`, `1`–`9` | preview an automation; `e` set parameters; `y` apply (exodus leaves the TUI while commands run so they can prompt) |
| `p` | write `EXODUS_PLAN.md` |
| `S` | toggle installed-apps / home-config scan |
| `r` | rescan |
| `?` | help |

## Contributing to the catalogue

Vendors, detection signals and alternatives live in a single YAML file. Keep
entries factual (country = where the company is headquartered and
controlled), and run `cargo test` — the catalogue is validated strictly
(unknown fields, dangling references and non-European alternatives fail).

## Development

```
src/
  catalog.rs, catalog.yaml   knowledge base
  scan/                      project, system and DNS scanners
  plan.rs, state.rs          phased plan, persisted choices/progress
  migrate/                   dry-run-first automations
  cli.rs, tui.rs             clap CLI and ratatui TUI
testdata/sample-stack        demo project used by the tests
```

```sh
cargo test && cargo clippy --all-targets -- -D warnings
```

## Disclaimer

Exodus gives technical guidance, not legal advice. Jurisdiction is only one
part of data sovereignty; also check where data is stored, sub-processors and
contractual terms for each provider.
