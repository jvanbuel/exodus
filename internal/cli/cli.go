// Package cli wires up the exodus command line.
package cli

import (
	"bufio"
	"encoding/json"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"sort"
	"strings"

	"github.com/charmbracelet/lipgloss"
	"github.com/spf13/cobra"

	"github.com/jvanbuel/exodus/internal/catalog"
	"github.com/jvanbuel/exodus/internal/migrate"
	"github.com/jvanbuel/exodus/internal/plan"
	"github.com/jvanbuel/exodus/internal/scan"
	"github.com/jvanbuel/exodus/internal/state"
	"github.com/jvanbuel/exodus/internal/tui"
)

// Version is set at build time.
var Version = "dev"

var (
	styTitle  = lipgloss.NewStyle().Bold(true).Foreground(lipgloss.Color("#FFCC00"))
	styVendor = lipgloss.NewStyle().Bold(true)
	styDim    = lipgloss.NewStyle().Foreground(lipgloss.Color("244"))
	styAlt    = lipgloss.NewStyle().Foreground(lipgloss.Color("#5FAFFF"))
	styOK     = lipgloss.NewStyle().Foreground(lipgloss.Color("42"))
	styWarn   = lipgloss.NewStyle().Foreground(lipgloss.Color("214"))
	styPhase  = lipgloss.NewStyle().Bold(true).Underline(true)
)

type scanFlags struct {
	system  bool
	domains []string
}

func (f *scanFlags) bind(cmd *cobra.Command) {
	cmd.Flags().BoolVar(&f.system, "system", false, "also scan installed desktop apps and cloud CLI configs in your home directory")
	cmd.Flags().StringSliceVar(&f.domains, "domain", nil, "check MX/NS records of a domain (repeatable)")
}

func rootArg(args []string) (string, error) {
	p := "."
	if len(args) > 0 {
		p = args[0]
	}
	abs, err := filepath.Abs(p)
	if err != nil {
		return "", err
	}
	info, err := os.Stat(abs)
	if err != nil {
		return "", err
	}
	if !info.IsDir() {
		return "", fmt.Errorf("%s is not a directory", abs)
	}
	return abs, nil
}

func doScan(root string, f scanFlags) (*scan.Report, error) {
	return scan.Run(scan.Options{Root: root, System: f.system, Domains: f.domains, Catalog: catalog.Default()})
}

// New returns the root command.
func New() *cobra.Command {
	var sf scanFlags
	root := &cobra.Command{
		Use:   "exodus [path]",
		Short: "Plan and automate your exodus from US vendors to European alternatives",
		Long: styTitle.Render("exodus") + ` analyses your local software stack — dependencies, infrastructure
code, containers, CI, web snippets, installed apps and DNS — finds US vendors,
proposes European alternatives and a phased migration path, and automates as
much of the move as it can.

Run without a subcommand to open the interactive TUI.`,
		Args:          cobra.MaximumNArgs(1),
		SilenceUsage:  true,
		SilenceErrors: true,
		Version:       Version,
		RunE: func(cmd *cobra.Command, args []string) error {
			dir, err := rootArg(args)
			if err != nil {
				return err
			}
			return tui.Run(tui.Options{Root: dir, System: sf.system, Domains: sf.domains})
		},
	}
	sf.bind(root)
	root.AddCommand(scanCmd(), planCmd(), alternativesCmd(), migrateCmd(), chooseCmd(), markCmd(), statusCmd(), tuiCmd())
	return root
}

func tuiCmd() *cobra.Command {
	var sf scanFlags
	c := &cobra.Command{
		Use:   "tui [path]",
		Short: "Open the interactive terminal UI",
		Args:  cobra.MaximumNArgs(1),
		RunE: func(cmd *cobra.Command, args []string) error {
			dir, err := rootArg(args)
			if err != nil {
				return err
			}
			return tui.Run(tui.Options{Root: dir, System: sf.system, Domains: sf.domains})
		},
	}
	sf.bind(c)
	return c
}

func scanCmd() *cobra.Command {
	var sf scanFlags
	var asJSON, verbose bool
	c := &cobra.Command{
		Use:   "scan [path]",
		Short: "Detect US vendors in a project (and optionally your machine and domains)",
		Args:  cobra.MaximumNArgs(1),
		RunE: func(cmd *cobra.Command, args []string) error {
			dir, err := rootArg(args)
			if err != nil {
				return err
			}
			rep, err := doScan(dir, sf)
			if err != nil {
				return err
			}
			out := cmd.OutOrStdout()
			if asJSON {
				enc := json.NewEncoder(out)
				enc.SetIndent("", "  ")
				return enc.Encode(rep)
			}
			printReport(out, rep, verbose)
			return nil
		},
	}
	sf.bind(c)
	c.Flags().BoolVar(&asJSON, "json", false, "output JSON")
	c.Flags().BoolVarP(&verbose, "verbose", "v", false, "show all evidence")
	return c
}

func printReport(out io.Writer, rep *scan.Report, verbose bool) {
	cat := catalog.Default()
	fmt.Fprintf(out, "%s %s  %s\n\n", styTitle.Render("exodus scan"), rep.Root, styDim.Render(fmt.Sprintf("(%d files)", rep.FilesScanned)))
	if len(rep.Hits) == 0 {
		fmt.Fprintln(out, styOK.Render("✓ No US vendors detected."))
		if !rep.System {
			fmt.Fprintln(out, styDim.Render("  Tip: add --system to inspect installed apps, --domain example.com for email/DNS."))
		}
		return
	}
	phase := 0
	for _, h := range rep.Hits {
		v, _ := cat.Vendor(h.VendorID)
		ph := cat.Category(v.Category).Phase
		if ph != phase {
			phase = ph
			fmt.Fprintf(out, "%s\n", styPhase.Render(fmt.Sprintf("Phase %d — %s", ph, plan.PhaseTitles[ph])))
		}
		var alts []string
		for _, a := range cat.AlternativesFor(v) {
			alts = append(alts, a.Name)
		}
		if len(alts) > 3 {
			alts = append(alts[:3], "…")
		}
		fmt.Fprintf(out, "  %s %s %s\n", styVendor.Render(v.Name), styDim.Render("["+string(v.Difficulty)+"]"), styAlt.Render("→ "+strings.Join(alts, ", ")))
		limit := 3
		if verbose {
			limit = len(h.Evidence)
		}
		for i, e := range h.Evidence {
			if i == limit {
				fmt.Fprintf(out, "      %s\n", styDim.Render(fmt.Sprintf("… %d more (use -v)", h.Count-limit)))
				break
			}
			loc := ""
			if l := e.Location(); l != "" {
				loc = styDim.Render("  " + l)
			}
			fmt.Fprintf(out, "      • %s%s\n", e.Detail, loc)
		}
	}
	fmt.Fprintf(out, "\n%d US vendor(s) found. Next: %s or %s\n", len(rep.Hits), styVendor.Render("exodus plan"), styVendor.Render("exodus"))
	for _, w := range rep.Warnings {
		fmt.Fprintln(out, styWarn.Render("! "+w))
	}
}

func planCmd() *cobra.Command {
	var sf scanFlags
	var output, format string
	c := &cobra.Command{
		Use:   "plan [path]",
		Short: "Generate a phased migration plan (Markdown or JSON)",
		Args:  cobra.MaximumNArgs(1),
		RunE: func(cmd *cobra.Command, args []string) error {
			dir, err := rootArg(args)
			if err != nil {
				return err
			}
			rep, err := doScan(dir, sf)
			if err != nil {
				return err
			}
			st, err := state.Load(dir)
			if err != nil {
				return err
			}
			p := plan.Build(catalog.Default(), rep, st)
			var data []byte
			switch format {
			case "json":
				data, err = json.MarshalIndent(p, "", "  ")
				if err != nil {
					return err
				}
				data = append(data, '\n')
			case "md", "markdown":
				data = []byte(p.Markdown(catalog.Default()))
			default:
				return fmt.Errorf("unknown format %q (md or json)", format)
			}
			if output == "" || output == "-" {
				_, err = cmd.OutOrStdout().Write(data)
				return err
			}
			if err := os.WriteFile(output, data, 0o644); err != nil {
				return err
			}
			fmt.Fprintf(cmd.ErrOrStderr(), "%s wrote %s\n", styOK.Render("✓"), output)
			return nil
		},
	}
	sf.bind(c)
	c.Flags().StringVarP(&output, "output", "o", "", "write to file instead of stdout")
	c.Flags().StringVarP(&format, "format", "f", "md", "md or json")
	return c
}

func alternativesCmd() *cobra.Command {
	return &cobra.Command{
		Use:     "alternatives [vendor|category|query]",
		Aliases: []string{"alts", "catalog"},
		Short:   "Browse the catalogue of US vendors and their European alternatives",
		Args:    cobra.MaximumNArgs(1),
		RunE: func(cmd *cobra.Command, args []string) error {
			cat := catalog.Default()
			out := cmd.OutOrStdout()
			q := ""
			if len(args) > 0 {
				q = args[0]
			}
			if v, ok := cat.Vendor(q); ok {
				printVendor(out, cat, v)
				return nil
			}
			vs := cat.Search(q)
			if len(vs) == 0 {
				return fmt.Errorf("nothing matches %q", q)
			}
			if len(vs) == 1 {
				printVendor(out, cat, vs[0])
				return nil
			}
			cur := ""
			for _, v := range vs {
				if v.Category != cur {
					cur = v.Category
					fmt.Fprintf(out, "\n%s\n", styPhase.Render(cat.Category(cur).Name))
				}
				var alts []string
				for _, a := range cat.AlternativesFor(v) {
					alts = append(alts, fmt.Sprintf("%s (%s)", a.Name, a.Country))
				}
				fmt.Fprintf(out, "  %-22s %s %s\n", styVendor.Render(v.ID), styDim.Render(v.Name), styAlt.Render("→ "+strings.Join(alts, ", ")))
			}
			fmt.Fprintf(out, "\n%d vendors, %d alternatives. Details: exodus alternatives <vendor>\n", len(vs), len(cat.Alternatives))
			return nil
		},
	}
}

func printVendor(out io.Writer, cat *catalog.Catalog, v *catalog.Vendor) {
	fmt.Fprintf(out, "%s %s\n", styTitle.Render(v.Name), styDim.Render(fmt.Sprintf("(%s · %s · difficulty %s)", v.Country, cat.Category(v.Category).Name, v.Difficulty)))
	if v.Notes != "" {
		fmt.Fprintf(out, "%s\n", styDim.Render(v.Notes))
	}
	fmt.Fprintln(out, "\nEuropean alternatives:")
	for _, a := range cat.AlternativesFor(v) {
		tags := []string{a.Country + "/" + a.Region()}
		if a.OpenSource {
			tags = append(tags, "open source")
		}
		if a.SelfHosted {
			tags = append(tags, "self-hostable")
		}
		fmt.Fprintf(out, "  %s %s %s\n    %s\n    %s\n", styAlt.Render(a.Name), styDim.Render("["+a.ID+"]"), styDim.Render(strings.Join(tags, ", ")), a.Description, styDim.Render(a.URL))
	}
	if len(v.Steps) > 0 {
		fmt.Fprintln(out, "\nMigration steps:")
		for i, s := range v.Steps {
			fmt.Fprintf(out, "  %d. %s\n", i+1, s)
		}
	}
	if len(v.Automations) > 0 {
		fmt.Fprintln(out, "\nAutomations:")
		for _, id := range v.Automations {
			if a, ok := migrate.Get(id); ok {
				fmt.Fprintf(out, "  %s — %s\n    exodus migrate %s --vendor %s --to <alternative>\n", styVendor.Render(a.ID), a.Title, a.ID, v.ID)
			}
		}
	}
}

func migrateCmd() *cobra.Command {
	var vendorID, to string
	var sets []string
	var apply, yes bool
	c := &cobra.Command{
		Use:   "migrate <automation|list> [path]",
		Short: "Run a migration automation (dry run unless --apply)",
		Long: `Run a migration automation. By default exodus only shows what it would do
(files written or modified, with diffs, and commands run). Add --apply to
execute it.

  exodus migrate list
  exodus migrate bunny-fonts
  exodus migrate forge-migrate --to codeberg --apply
  exodus migrate env-endpoints --vendor openai --to mistral
  exodus migrate terraform-scaffold --vendor aws --to scaleway
  exodus migrate rclone-s3 --vendor aws --to hetzner --set buckets=a,b
  exodus migrate install-apps --system`,
		Args: cobra.RangeArgs(1, 2),
		RunE: func(cmd *cobra.Command, args []string) error {
			out := cmd.OutOrStdout()
			if args[0] == "list" {
				for _, a := range migrate.All() {
					fmt.Fprintf(out, "%s\n  %s\n", styVendor.Render(a.ID)+" — "+a.Title, a.Description)
					for _, p := range a.Params {
						def := ""
						if p.Default != "" {
							def = " (default " + p.Default + ")"
						}
						fmt.Fprintf(out, "  %s\n", styDim.Render("--set "+p.Name+"=…  "+p.Description+def))
					}
					fmt.Fprintln(out)
				}
				return nil
			}
			auto, ok := migrate.Get(args[0])
			if !ok {
				return fmt.Errorf("unknown automation %q (see: exodus migrate list)", args[0])
			}
			dir, err := rootArg(args[1:])
			if err != nil {
				return err
			}
			params := map[string]string{}
			for _, s := range sets {
				k, v, ok := strings.Cut(s, "=")
				if !ok {
					return fmt.Errorf("--set expects key=value, got %q", s)
				}
				params[k] = v
			}
			system, _ := cmd.Flags().GetBool("system")
			ctx, err := buildContext(dir, auto, vendorID, to, params, system)
			if err != nil {
				return err
			}
			res, err := auto.Plan(ctx)
			if err != nil {
				return err
			}
			title := auto.Title
			if ctx.Vendor != nil && ctx.Alt != nil && !strings.Contains(title, ctx.Alt.Name) {
				title += fmt.Sprintf(" (%s → %s)", ctx.Vendor.Name, ctx.Alt.Name)
			}
			fmt.Fprintf(out, "%s\n\n%s", styTitle.Render(title), migrate.Preview(res))
			if !apply {
				if len(res.Changes) > 0 {
					fmt.Fprintf(out, "\n%s\n", styWarn.Render("Dry run — nothing changed. Re-run with --apply to execute."))
				}
				return nil
			}
			if len(res.Changes) == 0 {
				return nil
			}
			if !yes && !confirm(cmd.InOrStdin(), out, fmt.Sprintf("Apply %d change(s)?", len(res.Changes))) {
				fmt.Fprintln(out, "Aborted.")
				return nil
			}
			if err := migrate.Apply(dir, res.Changes, out); err != nil {
				return err
			}
			if ctx.Vendor != nil {
				if ctx.Alt != nil {
					ctx.State.SetAlternative(ctx.Vendor.ID, ctx.Alt.ID)
				}
				if ctx.State.Get(ctx.Vendor.ID).Status == state.Todo {
					ctx.State.SetStatus(ctx.Vendor.ID, state.InProgress)
				}
				if err := ctx.State.Save(); err != nil {
					return err
				}
			}
			fmt.Fprintln(out, styOK.Render("✓ Done."))
			return nil
		},
	}
	c.Flags().StringVar(&vendorID, "vendor", "", "vendor to migrate away from (see exodus alternatives)")
	c.Flags().StringVar(&to, "to", "", "alternative to migrate to (default: your saved choice or the first suggestion)")
	c.Flags().StringArrayVar(&sets, "set", nil, "automation parameter key=value (repeatable)")
	c.Flags().BoolVar(&apply, "apply", false, "execute the changes")
	c.Flags().BoolVarP(&yes, "yes", "y", false, "do not ask for confirmation")
	c.Flags().Bool("system", false, "include installed apps (for install-apps)")
	return c
}

// buildContext resolves vendor and alternative for an automation.
func buildContext(dir string, auto *migrate.Automation, vendorID, to string, params map[string]string, system bool) (*migrate.Context, error) {
	cat := catalog.Default()
	st, err := state.Load(dir)
	if err != nil {
		return nil, err
	}
	rep, err := scan.Run(scan.Options{Root: dir, System: system || auto.ID == "install-apps", Catalog: cat})
	if err != nil {
		return nil, err
	}
	ctx := &migrate.Context{Root: dir, Catalog: cat, Report: rep, State: st, Params: params}
	if vendorID == "" {
		// Infer the vendor: the only detected vendor offering this automation.
		var cands []string
		for _, h := range rep.Hits {
			if v, ok := cat.Vendor(h.VendorID); ok {
				for _, a := range v.Automations {
					if a == auto.ID {
						cands = append(cands, v.ID)
					}
				}
			}
		}
		switch {
		case len(cands) == 1 && auto.ID != "install-apps":
			vendorID = cands[0]
		case auto.NeedsVendor && len(cands) == 0:
			return nil, fmt.Errorf("--vendor is required: no detected vendor uses %s", auto.ID)
		case auto.NeedsVendor:
			sort.Strings(cands)
			return nil, fmt.Errorf("--vendor is required; detected candidates: %s", strings.Join(cands, ", "))
		}
	}
	if vendorID != "" {
		v, ok := cat.Vendor(vendorID)
		if !ok {
			return nil, fmt.Errorf("unknown vendor %q (see: exodus alternatives)", vendorID)
		}
		ctx.Vendor = v
	}
	if to != "" {
		a, ok := cat.Alternative(to)
		if !ok {
			return nil, fmt.Errorf("unknown alternative %q", to)
		}
		ctx.Alt = a
	} else if ctx.Vendor != nil {
		ctx.Alt = ctx.AltFor(ctx.Vendor)
	}
	return ctx, nil
}

func confirm(in io.Reader, out io.Writer, q string) bool {
	fmt.Fprintf(out, "%s [y/N] ", q)
	line, _ := bufio.NewReader(in).ReadString('\n')
	line = strings.ToLower(strings.TrimSpace(line))
	return line == "y" || line == "yes"
}

func chooseCmd() *cobra.Command {
	return &cobra.Command{
		Use:   "choose <vendor> <alternative> [path]",
		Short: "Record which alternative you will migrate to",
		Args:  cobra.RangeArgs(2, 3),
		RunE: func(cmd *cobra.Command, args []string) error {
			cat := catalog.Default()
			v, ok := cat.Vendor(args[0])
			if !ok {
				return fmt.Errorf("unknown vendor %q", args[0])
			}
			a, ok := cat.Alternative(args[1])
			if !ok {
				return fmt.Errorf("unknown alternative %q", args[1])
			}
			dir, err := rootArg(args[2:])
			if err != nil {
				return err
			}
			st, err := state.Load(dir)
			if err != nil {
				return err
			}
			st.SetAlternative(v.ID, a.ID)
			if err := st.Save(); err != nil {
				return err
			}
			fmt.Fprintf(cmd.OutOrStdout(), "%s %s → %s\n", styOK.Render("✓"), v.Name, a.Name)
			return nil
		},
	}
}

func markCmd() *cobra.Command {
	return &cobra.Command{
		Use:   "mark <vendor> <todo|in-progress|done|skipped> [path]",
		Short: "Update the migration status of a vendor",
		Args:  cobra.RangeArgs(2, 3),
		RunE: func(cmd *cobra.Command, args []string) error {
			if _, ok := catalog.Default().Vendor(args[0]); !ok {
				return fmt.Errorf("unknown vendor %q", args[0])
			}
			s := state.Status(args[1])
			if !s.Valid() {
				return fmt.Errorf("invalid status %q", args[1])
			}
			dir, err := rootArg(args[2:])
			if err != nil {
				return err
			}
			st, err := state.Load(dir)
			if err != nil {
				return err
			}
			st.SetStatus(args[0], s)
			if err := st.Save(); err != nil {
				return err
			}
			fmt.Fprintf(cmd.OutOrStdout(), "%s %s is now %s\n", styOK.Render("✓"), args[0], s)
			return nil
		},
	}
}

func statusCmd() *cobra.Command {
	var sf scanFlags
	c := &cobra.Command{
		Use:   "status [path]",
		Short: "Show migration progress",
		Args:  cobra.MaximumNArgs(1),
		RunE: func(cmd *cobra.Command, args []string) error {
			dir, err := rootArg(args)
			if err != nil {
				return err
			}
			rep, err := doScan(dir, sf)
			if err != nil {
				return err
			}
			st, err := state.Load(dir)
			if err != nil {
				return err
			}
			cat := catalog.Default()
			p := plan.Build(cat, rep, st)
			done, total := p.Progress()
			out := cmd.OutOrStdout()
			fmt.Fprintf(out, "%s %s\n\n", styTitle.Render("Sovereignty progress"), progressBar(done, total, 30))
			for _, it := range p.Items() {
				mark := map[state.Status]string{state.Todo: "○", state.InProgress: styWarn.Render("◐"), state.Done: styOK.Render("●"), state.Skipped: styDim.Render("⊘")}[it.Status]
				extra := ""
				if it.Gone {
					mark = styOK.Render("●")
					if it.Status != state.Done {
						extra = styOK.Render("  no longer detected") + styDim.Render(" — exodus mark "+it.VendorID+" done")
					}
				}
				fmt.Fprintf(out, "  %s %-34s %s%s\n", mark, it.VendorName, styAlt.Render("→ "+it.AltName), extra)
			}
			return nil
		},
	}
	sf.bind(c)
	return c
}

func progressBar(done, total, width int) string {
	if total == 0 {
		return styOK.Render("nothing to migrate")
	}
	filled := done * width / total
	return styOK.Render(strings.Repeat("█", filled)) + styDim.Render(strings.Repeat("░", width-filled)) + fmt.Sprintf(" %d/%d (%d%%)", done, total, done*100/total)
}
