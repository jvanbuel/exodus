// Package tui implements the interactive exodus terminal UI.
package tui

import (
	"bufio"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"strings"

	"github.com/charmbracelet/bubbles/spinner"
	"github.com/charmbracelet/bubbles/textinput"
	"github.com/charmbracelet/bubbles/viewport"
	tea "github.com/charmbracelet/bubbletea"
	"github.com/charmbracelet/lipgloss"

	"github.com/jvanbuel/exodus/internal/catalog"
	"github.com/jvanbuel/exodus/internal/migrate"
	"github.com/jvanbuel/exodus/internal/plan"
	"github.com/jvanbuel/exodus/internal/scan"
	"github.com/jvanbuel/exodus/internal/state"
)

// Options configure the TUI.
type Options struct {
	Root    string
	System  bool
	Domains []string
}

// Run starts the TUI.
func Run(opts Options) error {
	m := newModel(opts)
	_, err := tea.NewProgram(m, tea.WithAltScreen()).Run()
	return err
}

// ── styles ──────────────────────────────────────────────────────────────

var (
	euBlue   = lipgloss.Color("#003399")
	euYellow = lipgloss.Color("#FFCC00")
	subtle   = lipgloss.AdaptiveColor{Light: "245", Dark: "241"}
	accent   = lipgloss.AdaptiveColor{Light: "#0055CC", Dark: "#5FAFFF"}

	sTitle    = lipgloss.NewStyle().Bold(true).Foreground(euYellow).Background(euBlue).Padding(0, 1)
	sDim      = lipgloss.NewStyle().Foreground(subtle)
	sBold     = lipgloss.NewStyle().Bold(true)
	sAccent   = lipgloss.NewStyle().Foreground(accent)
	sHeader   = lipgloss.NewStyle().Bold(true).Foreground(euYellow)
	sSelected = lipgloss.NewStyle().Bold(true).Foreground(lipgloss.Color("#FFFFFF")).Background(euBlue)
	sOK       = lipgloss.NewStyle().Foreground(lipgloss.Color("42"))
	sWarn     = lipgloss.NewStyle().Foreground(lipgloss.Color("214"))
	sErr      = lipgloss.NewStyle().Foreground(lipgloss.Color("203"))
	sPanel    = lipgloss.NewStyle().Border(lipgloss.RoundedBorder()).BorderForeground(subtle)
	sFocus    = lipgloss.NewStyle().Border(lipgloss.RoundedBorder()).BorderForeground(euYellow)
)

func statusIcon(s state.Status) string {
	switch s {
	case state.Done:
		return sOK.Render("●")
	case state.InProgress:
		return sWarn.Render("◐")
	case state.Skipped:
		return sDim.Render("⊘")
	default:
		return "○"
	}
}

func difficultyStyle(d catalog.Difficulty) lipgloss.Style {
	switch d {
	case catalog.Low:
		return sOK
	case catalog.Medium:
		return sWarn
	default:
		return sErr
	}
}

// ── model ───────────────────────────────────────────────────────────────

type mode int

const (
	modeScanning mode = iota
	modeBrowse
	modePreview
	modeParams
	modeHelp
)

type focus int

const (
	focusList focus = iota
	focusAlts
)

type scanDoneMsg struct {
	rep *scan.Report
	st  *state.State
	err error
}

type applyDoneMsg struct{ err error }

type model struct {
	opts   Options
	cat    *catalog.Catalog
	rep    *scan.Report
	st     *state.State
	plan   *plan.Plan
	items  []*plan.Item
	cursor int
	altCur map[string]int
	focus  focus
	mode   mode
	err    error
	status string

	spin   spinner.Model
	detail viewport.Model
	prev   viewport.Model
	input  textinput.Model

	width, height int

	// automation preview state
	auto    *migrate.Automation
	autoCtx *migrate.Context
	autoRes *migrate.Result
	autoErr error
	params  map[string]string
	listOff int
}

func newModel(opts Options) *model {
	sp := spinner.New()
	sp.Spinner = spinner.Dot
	sp.Style = lipgloss.NewStyle().Foreground(euYellow)
	ti := textinput.New()
	ti.Placeholder = "domain=example.com code=abc"
	ti.Prompt = "params › "
	return &model{
		opts: opts, cat: catalog.Default(), altCur: map[string]int{}, spin: sp,
		detail: viewport.New(0, 0), prev: viewport.New(0, 0), input: ti,
		params: map[string]string{},
	}
}

func (m *model) Init() tea.Cmd { return tea.Batch(m.spin.Tick, m.scanCmd()) }

func (m *model) scanCmd() tea.Cmd {
	opts := m.opts
	return func() tea.Msg {
		rep, err := scan.Run(scan.Options{Root: opts.Root, System: opts.System, Domains: opts.Domains})
		if err != nil {
			return scanDoneMsg{err: err}
		}
		st, err := state.Load(opts.Root)
		return scanDoneMsg{rep: rep, st: st, err: err}
	}
}

func (m *model) rebuild() {
	m.plan = plan.Build(m.cat, m.rep, m.st)
	m.items = m.plan.Items()
	if m.cursor >= len(m.items) {
		m.cursor = max(0, len(m.items)-1)
	}
	for _, it := range m.items {
		if _, ok := m.altCur[it.VendorID]; !ok {
			m.altCur[it.VendorID] = 0
			for i, o := range it.Options {
				if it.Alternative != nil && o.ID == it.Alternative.ID {
					m.altCur[it.VendorID] = i
				}
			}
		}
	}
	m.refreshDetail(false)
}

func (m *model) current() *plan.Item {
	if len(m.items) == 0 {
		return nil
	}
	return m.items[m.cursor]
}

const listWidth = 36

func (m *model) layout() {
	bodyH := max(3, m.height-4) // header + footer
	m.detail.Width = max(10, m.width-listWidth-6)
	m.detail.Height = max(1, bodyH-2)
	m.prev.Width = max(10, m.width-4)
	m.prev.Height = max(1, bodyH-2)
	m.refreshDetail(true)
}

func (m *model) save() {
	if err := m.st.Save(); err != nil {
		m.status = sErr.Render("save failed: " + err.Error())
	}
}

// ── update ──────────────────────────────────────────────────────────────

func (m *model) Update(msg tea.Msg) (tea.Model, tea.Cmd) {
	switch msg := msg.(type) {
	case tea.WindowSizeMsg:
		m.width, m.height = msg.Width, msg.Height
		m.layout()
		return m, nil
	case spinner.TickMsg:
		if m.mode == modeScanning {
			var cmd tea.Cmd
			m.spin, cmd = m.spin.Update(msg)
			return m, cmd
		}
		return m, nil
	case scanDoneMsg:
		if msg.err != nil {
			m.err = msg.err
			m.mode = modeBrowse
			return m, nil
		}
		m.rep, m.st = msg.rep, msg.st
		m.mode = modeBrowse
		m.rebuild()
		m.status = fmt.Sprintf("Scanned %d files · %d US vendor(s) found", m.rep.FilesScanned, len(m.items))
		return m, nil
	case applyDoneMsg:
		m.mode = modeBrowse
		if msg.err != nil {
			m.status = sErr.Render("✗ " + msg.err.Error())
		} else {
			m.status = sOK.Render("✓ Applied " + m.auto.ID)
			if it := m.current(); it != nil && m.st.Get(it.VendorID).Status == state.Todo {
				m.st.SetStatus(it.VendorID, state.InProgress)
				m.save()
			}
		}
		m.mode = modeScanning
		return m, tea.Batch(m.spin.Tick, m.scanCmd())
	case tea.KeyMsg:
		return m.handleKey(msg)
	}
	return m, nil
}

func (m *model) handleKey(k tea.KeyMsg) (tea.Model, tea.Cmd) {
	if k.String() == "ctrl+c" {
		return m, tea.Quit
	}
	switch m.mode {
	case modeScanning:
		if k.String() == "q" {
			return m, tea.Quit
		}
		return m, nil
	case modeHelp:
		m.mode = modeBrowse
		return m, nil
	case modeParams:
		switch k.String() {
		case "enter":
			for _, f := range strings.Fields(m.input.Value()) {
				if kk, v, ok := strings.Cut(f, "="); ok {
					m.params[kk] = v
				}
			}
			m.input.Blur()
			m.runPreview(m.auto)
			return m, nil
		case "esc":
			m.input.Blur()
			m.mode = modePreview
			return m, nil
		}
		var cmd tea.Cmd
		m.input, cmd = m.input.Update(k)
		return m, cmd
	case modePreview:
		switch k.String() {
		case "esc", "q", "n":
			m.mode = modeBrowse
			return m, nil
		case "e":
			m.mode = modeParams
			var parts []string
			for kk, v := range m.params {
				parts = append(parts, kk+"="+v)
			}
			m.input.SetValue(strings.Join(parts, " "))
			m.input.CursorEnd()
			return m, m.input.Focus()
		case "y", "enter":
			if m.autoErr != nil || m.autoRes == nil || len(m.autoRes.Changes) == 0 {
				m.mode = modeBrowse
				return m, nil
			}
			return m, tea.Exec(&applyExec{root: m.opts.Root, changes: m.autoRes.Changes, title: m.auto.Title}, func(err error) tea.Msg { return applyDoneMsg{err} })
		}
		var cmd tea.Cmd
		m.prev, cmd = m.prev.Update(k)
		return m, cmd
	}

	// browse mode
	it := m.current()
	switch k.String() {
	case "q":
		return m, tea.Quit
	case "?":
		m.mode = modeHelp
		return m, nil
	case "r":
		m.mode = modeScanning
		return m, tea.Batch(m.spin.Tick, m.scanCmd())
	case "p":
		if m.plan == nil {
			return m, nil
		}
		path := filepath.Join(m.opts.Root, "EXODUS_PLAN.md")
		if err := os.WriteFile(path, []byte(m.plan.Markdown(m.cat)), 0o644); err != nil {
			m.status = sErr.Render("✗ " + err.Error())
		} else {
			m.status = sOK.Render("✓ Wrote " + path)
		}
		return m, nil
	case "S":
		m.opts.System = !m.opts.System
		m.mode = modeScanning
		m.status = fmt.Sprintf("System scan %s", map[bool]string{true: "enabled", false: "disabled"}[m.opts.System])
		return m, tea.Batch(m.spin.Tick, m.scanCmd())
	}
	if it == nil {
		return m, nil
	}
	switch k.String() {
	case "up", "k":
		if m.focus == focusAlts {
			if m.altCur[it.VendorID] > 0 {
				m.altCur[it.VendorID]--
			}
		} else if m.cursor > 0 {
			m.cursor--
			m.refreshDetail(false)
			return m, nil
		}
	case "down", "j":
		if m.focus == focusAlts {
			if m.altCur[it.VendorID] < len(it.Options)-1 {
				m.altCur[it.VendorID]++
			}
		} else if m.cursor < len(m.items)-1 {
			m.cursor++
			m.refreshDetail(false)
			return m, nil
		}
	case "home", "g":
		m.cursor = 0
		m.refreshDetail(false)
		return m, nil
	case "end", "G":
		m.cursor = len(m.items) - 1
		m.refreshDetail(false)
		return m, nil
	case "tab", "right", "l":
		if m.focus == focusList && len(it.Options) > 0 {
			m.focus = focusAlts
		} else {
			m.focus = focusList
		}
	case "left", "h", "esc", "shift+tab":
		m.focus = focusList
	case "enter":
		if m.focus == focusAlts && len(it.Options) > 0 {
			alt := it.Options[m.altCur[it.VendorID]]
			m.st.SetAlternative(it.VendorID, alt.ID)
			m.save()
			m.status = sOK.Render(fmt.Sprintf("✓ %s → %s", it.VendorName, alt.Name))
			m.focus = focusList
			m.rebuild()
			return m, nil
		}
		m.focus = focusAlts
	case " ", "s":
		next := it.Status.Next()
		m.st.SetStatus(it.VendorID, next)
		m.save()
		m.rebuild()
		m.status = fmt.Sprintf("%s marked %s", it.VendorName, next)
		return m, nil
	case "a", "1", "2", "3", "4", "5", "6", "7", "8", "9":
		idx := 0
		if k.String() != "a" {
			idx = int(k.String()[0] - '1')
		}
		if idx >= len(it.Automations) {
			m.status = sDim.Render("No automation for this vendor — follow the manual steps.")
			return m, nil
		}
		a, ok := migrate.Get(it.Automations[idx])
		if !ok {
			return m, nil
		}
		m.params = map[string]string{}
		m.runPreview(a)
		return m, nil
	case "ctrl+d", "pgdown", "J":
		m.detail.HalfPageDown()
	case "ctrl+u", "pgup", "K":
		m.detail.HalfPageUp()
	}
	m.refreshDetail(true)
	return m, nil
}

func (m *model) runPreview(a *migrate.Automation) {
	it := m.current()
	m.auto = a
	alt := it.Alternative
	if len(it.Options) > 0 {
		alt = it.Options[m.altCur[it.VendorID]]
	}
	m.autoCtx = &migrate.Context{
		Root: m.opts.Root, Catalog: m.cat, Report: m.rep, State: m.st,
		Vendor: it.Vendor, Alt: alt, Params: m.params,
	}
	m.autoRes, m.autoErr = a.Plan(m.autoCtx)
	var b strings.Builder
	fmt.Fprintf(&b, "%s\n%s\n\n", sHeader.Render(fmt.Sprintf("%s  (%s → %s)", a.Title, it.VendorName, alt.Name)), sDim.Render(a.Description))
	if m.autoErr != nil {
		fmt.Fprintf(&b, "%s\n\n", sErr.Render("✗ "+m.autoErr.Error()))
		if len(a.Params) > 0 {
			b.WriteString("Press " + sBold.Render("e") + " to set parameters:\n")
			for _, p := range a.Params {
				fmt.Fprintf(&b, "  %s  %s\n", sAccent.Render(p.Name), sDim.Render(p.Description))
			}
		}
	} else {
		b.WriteString(colorizePreview(migrate.Preview(m.autoRes)))
	}
	m.prev.SetContent(b.String())
	m.prev.GotoTop()
	m.status = ""
	m.mode = modePreview
}

func colorizePreview(s string) string {
	lines := strings.Split(s, "\n")
	for i, l := range lines {
		t := strings.TrimLeft(l, " ")
		switch {
		case strings.HasPrefix(t, "+ ") && strings.HasPrefix(l, "    "):
			lines[i] = sOK.Render(l)
		case strings.HasPrefix(t, "- ") && strings.HasPrefix(l, "    "):
			lines[i] = sErr.Render(l)
		case strings.HasPrefix(l, "run ") || strings.HasPrefix(l, "write ") || strings.HasPrefix(l, "modify "):
			lines[i] = sBold.Render(l)
		case strings.HasPrefix(t, "│") || strings.HasPrefix(t, "┆"):
			lines[i] = sDim.Render(l)
		case strings.HasPrefix(l, "Manual follow-up"):
			lines[i] = sHeader.Render(l)
		}
	}
	return strings.Join(lines, "\n")
}

// applyExec runs changes outside the alt screen so commands can prompt.
type applyExec struct {
	root    string
	changes []migrate.Change
	title   string
	stdin   io.Reader
	stdout  io.Writer
}

func (a *applyExec) SetStdin(r io.Reader)  { a.stdin = r }
func (a *applyExec) SetStdout(w io.Writer) { a.stdout = w }
func (a *applyExec) SetStderr(io.Writer)   {}
func (a *applyExec) Run() error {
	out := a.stdout
	if out == nil {
		out = os.Stdout
	}
	fmt.Fprintf(out, "\n%s\n\n", sTitle.Render("exodus · "+a.title))
	err := migrate.Apply(a.root, a.changes, out)
	if err != nil {
		fmt.Fprintf(out, "\n%s\n", sErr.Render("✗ "+err.Error()))
	} else {
		fmt.Fprintf(out, "\n%s\n", sOK.Render("✓ Done"))
	}
	fmt.Fprint(out, sDim.Render("Press Enter to return to exodus…"))
	in := a.stdin
	if in == nil {
		in = os.Stdin
	}
	_, _ = bufio.NewReader(in).ReadString('\n')
	return err
}

// ── view ────────────────────────────────────────────────────────────────

func (m *model) View() string {
	if m.width == 0 {
		return ""
	}
	header := m.headerView()
	var body string
	switch {
	case m.err != nil:
		body = sErr.Render("Error: " + m.err.Error())
	case m.mode == modeScanning:
		body = lipgloss.Place(m.width, max(1, m.height-4), lipgloss.Center, lipgloss.Center,
			m.spin.View()+" Scanning "+m.opts.Root+" for US vendors…")
	case m.mode == modeHelp:
		body = m.helpView()
	case m.mode == modePreview || m.mode == modeParams:
		box := sFocus.Width(m.width - 2).Render(m.prev.View())
		body = box
	case len(m.items) == 0:
		msg := sOK.Render("✓ No US vendors detected in this project.") + "\n\n" +
			sDim.Render("Press S to include installed apps & cloud CLI configs, or run\n`exodus --domain example.com` to check your email & DNS providers.\n\nBrowse the catalogue with `exodus alternatives`.")
		body = lipgloss.Place(m.width, max(1, m.height-4), lipgloss.Center, lipgloss.Center, msg)
	default:
		body = lipgloss.JoinHorizontal(lipgloss.Top, m.listView(), m.detailView())
	}
	return lipgloss.JoinVertical(lipgloss.Left, header, body, m.footerView())
}

func (m *model) headerView() string {
	title := sTitle.Render("★ exodus")
	info := sDim.Render(" " + m.opts.Root)
	if m.opts.System {
		info += sDim.Render(" · +system")
	}
	right := ""
	if m.plan != nil {
		done, total := m.plan.Progress()
		right = progressBar(done, total, 20)
	}
	gap := max(1, m.width-lipgloss.Width(title)-lipgloss.Width(info)-lipgloss.Width(right))
	return title + info + strings.Repeat(" ", gap) + right + "\n"
}

func progressBar(done, total, width int) string {
	if total == 0 {
		return ""
	}
	filled := done * width / total
	return "sovereignty " + sOK.Render(strings.Repeat("█", filled)) + sDim.Render(strings.Repeat("░", width-filled)) + fmt.Sprintf(" %d%%", done*100/total)
}

func (m *model) footerView() string {
	var keys string
	switch m.mode {
	case modePreview:
		keys = "y apply · e params · ↑↓ scroll · esc cancel"
	case modeParams:
		return m.input.View()
	case modeHelp:
		keys = "any key to close"
	default:
		if m.focus == focusAlts {
			keys = "↑↓ pick alternative · enter choose · esc back"
		} else {
			keys = "↑↓ move · tab alternatives · space status · a automate · p plan · S system · ? help · q quit"
		}
	}
	st := m.status
	if st != "" {
		st += "  "
	}
	return st + sDim.Render(keys)
}

type row struct {
	header string
	item   int
}

func (m *model) listView() string {
	h := max(1, m.height-6)
	var rows []row
	phase := 0
	curRow := 0
	for i, it := range m.items {
		if it.Phase != phase {
			phase = it.Phase
			rows = append(rows, row{header: fmt.Sprintf("Phase %d", phase), item: -1})
		}
		if i == m.cursor {
			curRow = len(rows)
		}
		rows = append(rows, row{item: i})
	}
	if curRow < m.listOff {
		m.listOff = curRow
	}
	if curRow >= m.listOff+h {
		m.listOff = curRow - h + 1
	}
	if m.listOff > 0 && curRow <= 1 {
		m.listOff = 0
	}
	var b strings.Builder
	for i := m.listOff; i < len(rows) && i < m.listOff+h; i++ {
		r := rows[i]
		if r.item < 0 {
			title := plan.PhaseTitles[phaseNum(r.header)]
			if len(title) > listWidth-12 {
				title = title[:listWidth-13] + "…"
			}
			b.WriteString(sHeader.Render(r.header) + sDim.Render(" "+title) + "\n")
			continue
		}
		it := m.items[r.item]
		nameW := listWidth - 5 // prefix(2) + name + space + dot + space
		name := it.VendorName
		if lipgloss.Width(name) > nameW {
			name = name[:nameW-1] + "…"
		}
		padded := name + strings.Repeat(" ", max(0, nameW-lipgloss.Width(name)))
		dot := difficultyStyle(it.Difficulty).Render("•")
		var line string
		switch {
		case r.item == m.cursor && m.focus == focusList:
			line = sSelected.Render("› "+padded) + " " + dot
		case r.item == m.cursor:
			line = sBold.Render("› "+padded) + " " + dot
		case it.Gone:
			line = sOK.Render("● ") + sDim.Render(padded) + " " + dot
		default:
			line = statusIcon(it.Status) + " " + padded + " " + dot
		}
		b.WriteString(line + "\n")
	}
	style := sPanel
	if m.focus == focusList {
		style = sFocus
	}
	return style.Width(listWidth).Height(h).Render(strings.TrimRight(b.String(), "\n"))
}

func phaseNum(h string) int {
	var n int
	fmt.Sscanf(h, "Phase %d", &n)
	return n
}

func (m *model) detailView() string {
	style := sPanel
	if m.focus == focusAlts {
		style = sFocus
	}
	return style.Width(max(10, m.width-listWidth-4)).Height(max(1, m.height-6)).Render(m.detail.View())
}

func (m *model) refreshDetail(keepOffset bool) {
	it := m.current()
	if it == nil {
		m.detail.SetContent("")
		return
	}
	w := max(20, m.detail.Width)
	wrap := lipgloss.NewStyle().Width(w)
	hang := func(prefix string, text string, indent int) string {
		body := lipgloss.NewStyle().Width(w - indent).Render(text)
		lines := strings.Split(body, "\n")
		for i := range lines {
			if i == 0 {
				lines[i] = prefix + lines[i]
			} else {
				lines[i] = strings.Repeat(" ", indent) + lines[i]
			}
		}
		return strings.Join(lines, "\n")
	}
	var b strings.Builder
	fmt.Fprintf(&b, "%s  %s\n", sHeader.Render(it.VendorName), sDim.Render(fmt.Sprintf("%s · %s", it.Vendor.Country, m.cat.Category(it.Category).Name)))
	fmt.Fprintf(&b, "difficulty %s · status %s %s\n", difficultyStyle(it.Difficulty).Render(string(it.Difficulty)), statusIcon(it.Status), it.Status)
	if it.Gone {
		b.WriteString(sOK.Render("✓ No longer detected in this project — migrated!") + "\n")
	}
	if it.Notes != "" {
		b.WriteString("\n" + wrap.Render(sDim.Render(it.Notes)) + "\n")
	}

	b.WriteString("\n" + sBold.Render("European alternatives") + "\n")
	cur := m.altCur[it.VendorID]
	for i, a := range it.Options {
		chosen := "  "
		if it.Alternative != nil && a.ID == it.Alternative.ID {
			chosen = sOK.Render("★ ")
		}
		tags := a.Country + "/" + a.Region()
		if a.Country == "OSS" {
			tags = "community"
		}
		if a.OpenSource {
			tags += " · open source"
		}
		line := fmt.Sprintf("%s%s %s", chosen, a.Name, sDim.Render(tags))
		if m.focus == focusAlts && i == cur {
			line = sSelected.Render("› "+a.Name) + " " + sDim.Render(tags)
		}
		b.WriteString(line + "\n")
	}
	if len(it.Options) > 0 {
		a := it.Options[cur]
		b.WriteString(sDim.Render(hang("  ", a.Description+" "+a.URL, 2)) + "\n")
	}

	if len(it.Automations) > 0 {
		b.WriteString("\n" + sBold.Render("Automations") + "\n")
		for i, id := range it.Automations {
			if a, ok := migrate.Get(id); ok {
				fmt.Fprintf(&b, "  %s %s %s\n", sAccent.Render(fmt.Sprintf("[%d]", i+1)), a.Title, sDim.Render(id))
			}
		}
	}

	if len(it.Steps) > 0 {
		b.WriteString("\n" + sBold.Render("Migration path") + "\n")
		for i, s := range it.Steps {
			b.WriteString(hang(fmt.Sprintf("  %d. ", i+1), s, 5) + "\n")
		}
	}

	fmt.Fprintf(&b, "\n%s %s\n", sBold.Render("Evidence"), sDim.Render(fmt.Sprintf("(%d)", it.EvidenceN)))
	for i, e := range it.Evidence {
		if i == 15 {
			b.WriteString(sDim.Render(fmt.Sprintf("  … %d more (exodus scan -v)", it.EvidenceN-15)) + "\n")
			break
		}
		loc := ""
		if l := e.Location(); l != "" {
			loc = sDim.Render("  " + l)
		}
		b.WriteString(hang("  • ", e.Detail+loc, 4) + "\n")
	}
	off := m.detail.YOffset
	m.detail.SetContent(b.String())
	if keepOffset {
		m.detail.SetYOffset(off)
	} else {
		m.detail.GotoTop()
	}
}

func (m *model) helpView() string {
	help := `
  Navigation
    ↑/k ↓/j      move between vendors (or alternatives when focused)
    tab / → / l  focus the alternatives list      esc / ← / h  back
    enter        choose the highlighted alternative
    J/K, PgDn    scroll the detail panel

  Migration
    space / s    cycle status: todo → in-progress → done → skipped
    a, 1-9       preview an automation (dry run), then y to apply
    e            (in preview) set automation parameters, e.g. domain=example.com
    p            write EXODUS_PLAN.md to the project root

  Scanning
    r            rescan          S   toggle installed-apps & home config scan

  Choices and progress are saved in .exodus/state.yaml.
`
	return lipgloss.Place(m.width, max(1, m.height-4), lipgloss.Center, lipgloss.Center, sFocus.Render(help))
}
