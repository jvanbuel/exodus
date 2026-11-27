//! Interactive terminal UI (ratatui).

use std::collections::HashMap;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

use anyhow::Result;
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Style, Stylize};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph, Wrap};
use ratatui::{DefaultTerminal, Frame};

use crate::catalog::{catalog, Catalog, Difficulty};
use crate::migrate::{self, Automation, Context, Outcome};
use crate::plan::{phase_title, Item, Plan};
use crate::scan::{self, Report};
use crate::state::{State, Status};

pub struct Options {
    pub root: PathBuf,
    pub system: bool,
    pub domains: Vec<String>,
}

const EU_BLUE: Color = Color::Rgb(0, 51, 153);
const EU_YELLOW: Color = Color::Rgb(255, 204, 0);
const ACCENT: Color = Color::Rgb(95, 175, 255);
const LIST_WIDTH: u16 = 38;

fn dim() -> Style {
    Style::new().fg(Color::DarkGray)
}

fn difficulty_style(d: Difficulty) -> Style {
    Style::new().fg(match d {
        Difficulty::Low => Color::Green,
        Difficulty::Medium => Color::Yellow,
        Difficulty::High => Color::Red,
    })
}

fn status_icon(s: Status) -> Span<'static> {
    match s {
        Status::Done => "●".green(),
        Status::InProgress => "◐".yellow(),
        Status::Skipped => Span::styled("⊘", dim()),
        Status::Todo => "○".into(),
    }
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum Mode {
    Scanning,
    Browse,
    Preview,
    Params,
    Help,
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum Focus {
    List,
    Alts,
}

struct App {
    opts: Options,
    cat: &'static Catalog,
    rep: Option<Report>,
    st: Option<State>,
    plan: Option<Plan>,
    items: Vec<Item>,
    cursor: usize,
    alt_cur: HashMap<String, usize>,
    focus: Focus,
    mode: Mode,
    status: Line<'static>,
    error: Option<String>,
    detail_scroll: u16,
    list_offset: usize,
    spinner: usize,
    scan_rx: Option<mpsc::Receiver<Result<(Report, State)>>>,
    // automation preview
    auto: Option<&'static Automation>,
    outcome: Option<Result<Outcome>>,
    preview_scroll: u16,
    params: HashMap<String, String>,
    input: String,
    quit: bool,
    pending_apply: bool,
}

pub fn run(opts: Options) -> Result<()> {
    let mut app = App::new(opts);
    app.start_scan();
    let mut terminal = ratatui::init();
    let res = app.event_loop(&mut terminal);
    ratatui::restore();
    res
}

impl App {
    fn new(opts: Options) -> App {
        App {
            opts,
            cat: catalog(),
            rep: None,
            st: None,
            plan: None,
            items: vec![],
            cursor: 0,
            alt_cur: HashMap::new(),
            focus: Focus::List,
            mode: Mode::Scanning,
            status: Line::default(),
            error: None,
            detail_scroll: 0,
            list_offset: 0,
            spinner: 0,
            scan_rx: None,
            auto: None,
            outcome: None,
            preview_scroll: 0,
            params: HashMap::new(),
            input: String::new(),
            quit: false,
            pending_apply: false,
        }
    }

    fn start_scan(&mut self) {
        let (tx, rx) = mpsc::channel();
        let (root, system, domains) = (
            self.opts.root.clone(),
            self.opts.system,
            self.opts.domains.clone(),
        );
        std::thread::spawn(move || {
            let res = scan::run(&scan::Options {
                root: Some(root.clone()),
                system,
                domains,
                ..Default::default()
            })
            .and_then(|rep| State::load(&root).map(|st| (rep, st)));
            let _ = tx.send(res);
        });
        self.scan_rx = Some(rx);
        self.mode = Mode::Scanning;
    }

    fn event_loop(&mut self, terminal: &mut DefaultTerminal) -> Result<()> {
        while !self.quit {
            if let Some(rx) = &self.scan_rx {
                if let Ok(res) = rx.try_recv() {
                    self.scan_rx = None;
                    match res {
                        Ok((rep, st)) => {
                            self.status = Line::from(format!(
                                "Scanned {} files · {} US vendor(s) found",
                                rep.files_scanned,
                                rep.hits.len()
                            ));
                            self.rep = Some(rep);
                            self.st = Some(st);
                            self.rebuild();
                        }
                        Err(e) => self.error = Some(format!("{e:#}")),
                    }
                    self.mode = Mode::Browse;
                }
            }
            terminal.draw(|f| self.draw(f))?;
            if event::poll(Duration::from_millis(80))? {
                if let Event::Key(k) = event::read()? {
                    if k.kind == KeyEventKind::Press {
                        self.on_key(k);
                    }
                }
            } else {
                self.spinner = self.spinner.wrapping_add(1);
            }
            if self.pending_apply {
                self.pending_apply = false;
                self.apply_outside(terminal)?;
            }
        }
        Ok(())
    }

    fn rebuild(&mut self) {
        let (Some(rep), Some(st)) = (&self.rep, &self.st) else {
            return;
        };
        let plan = Plan::build(self.cat, rep, st);
        self.items = plan.items().cloned().collect();
        self.plan = Some(plan);
        if self.cursor >= self.items.len() {
            self.cursor = self.items.len().saturating_sub(1);
        }
        for it in &self.items {
            self.alt_cur.entry(it.vendor_id.clone()).or_insert_with(|| {
                it.alternative
                    .and_then(|a| it.options.iter().position(|o| o.id == a.id))
                    .unwrap_or(0)
            });
        }
    }

    fn current(&self) -> Option<&Item> {
        self.items.get(self.cursor)
    }

    fn save(&mut self) {
        if let Some(st) = &self.st {
            if let Err(e) = st.save() {
                self.status = Line::from(format!("save failed: {e}")).red();
            }
        }
    }

    // ── input ───────────────────────────────────────────────────────────

    fn on_key(&mut self, k: KeyEvent) {
        if k.code == KeyCode::Char('c') && k.modifiers.contains(KeyModifiers::CONTROL) {
            self.quit = true;
            return;
        }
        match self.mode {
            Mode::Scanning => {
                if k.code == KeyCode::Char('q') {
                    self.quit = true;
                }
            }
            Mode::Help => self.mode = Mode::Browse,
            Mode::Params => match k.code {
                KeyCode::Enter => {
                    for f in self.input.split_whitespace() {
                        if let Some((key, v)) = f.split_once('=') {
                            self.params.insert(key.into(), v.into());
                        }
                    }
                    if let Some(a) = self.auto {
                        self.preview(a);
                    }
                }
                KeyCode::Esc => self.mode = Mode::Preview,
                KeyCode::Backspace => {
                    self.input.pop();
                }
                KeyCode::Char(c) => self.input.push(c),
                _ => {}
            },
            Mode::Preview => match k.code {
                KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('n') => self.mode = Mode::Browse,
                KeyCode::Char('e') => {
                    let mut parts: Vec<String> = self
                        .params
                        .iter()
                        .map(|(k, v)| format!("{k}={v}"))
                        .collect();
                    parts.sort();
                    self.input = parts.join(" ");
                    self.mode = Mode::Params;
                }
                KeyCode::Char('y') | KeyCode::Enter => {
                    if matches!(&self.outcome, Some(Ok(o)) if !o.changes.is_empty()) {
                        self.pending_apply = true;
                    } else {
                        self.mode = Mode::Browse;
                    }
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    self.preview_scroll = self.preview_scroll.saturating_add(1)
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    self.preview_scroll = self.preview_scroll.saturating_sub(1)
                }
                KeyCode::PageDown | KeyCode::Char(' ') => {
                    self.preview_scroll = self.preview_scroll.saturating_add(15)
                }
                KeyCode::PageUp => self.preview_scroll = self.preview_scroll.saturating_sub(15),
                _ => {}
            },
            Mode::Browse => self.on_browse_key(k),
        }
    }

    fn on_browse_key(&mut self, k: KeyEvent) {
        match k.code {
            KeyCode::Char('q') => return self.quit = true,
            KeyCode::Char('?') => return self.mode = Mode::Help,
            KeyCode::Char('r') => return self.start_scan(),
            KeyCode::Char('S') => {
                self.opts.system = !self.opts.system;
                self.status = Line::from(format!(
                    "System scan {}",
                    if self.opts.system {
                        "enabled"
                    } else {
                        "disabled"
                    }
                ));
                return self.start_scan();
            }
            KeyCode::Char('p') => {
                if let Some(plan) = &self.plan {
                    let path = self.opts.root.join("EXODUS_PLAN.md");
                    self.status = match std::fs::write(&path, plan.markdown(self.cat)) {
                        Ok(()) => Line::from(format!("✓ Wrote {}", path.display())).green(),
                        Err(e) => Line::from(format!("✗ {e}")).red(),
                    };
                }
                return;
            }
            _ => {}
        }
        let Some(it) = self.current() else { return };
        let vid = it.vendor_id.clone();
        let n_opts = it.options.len();
        let ac = self.alt_cur.get(&vid).copied().unwrap_or(0);
        match k.code {
            KeyCode::Up | KeyCode::Char('k') => {
                if self.focus == Focus::Alts {
                    self.alt_cur.insert(vid, ac.saturating_sub(1));
                } else if self.cursor > 0 {
                    self.cursor -= 1;
                    self.detail_scroll = 0;
                }
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if self.focus == Focus::Alts {
                    self.alt_cur
                        .insert(vid, (ac + 1).min(n_opts.saturating_sub(1)));
                } else if self.cursor + 1 < self.items.len() {
                    self.cursor += 1;
                    self.detail_scroll = 0;
                }
            }
            KeyCode::Home | KeyCode::Char('g') => (self.cursor, self.detail_scroll) = (0, 0),
            KeyCode::End | KeyCode::Char('G') => {
                (self.cursor, self.detail_scroll) = (self.items.len() - 1, 0)
            }
            KeyCode::Tab | KeyCode::Right | KeyCode::Char('l') => {
                self.focus = if self.focus == Focus::List && n_opts > 0 {
                    Focus::Alts
                } else {
                    Focus::List
                };
            }
            KeyCode::Left | KeyCode::Char('h') | KeyCode::Esc | KeyCode::BackTab => {
                self.focus = Focus::List
            }
            KeyCode::Enter => {
                if self.focus == Focus::Alts && n_opts > 0 {
                    let alt = self.items[self.cursor].options[ac];
                    let name = self.items[self.cursor].vendor_name.clone();
                    if let Some(st) = &mut self.st {
                        st.set_alternative(&vid, &alt.id);
                    }
                    self.save();
                    self.status = Line::from(format!("✓ {name} → {}", alt.name)).green();
                    self.focus = Focus::List;
                    self.rebuild();
                } else if n_opts > 0 {
                    self.focus = Focus::Alts;
                }
            }
            KeyCode::Char(' ') | KeyCode::Char('s') => {
                let next = it.status.next();
                let name = it.vendor_name.clone();
                if let Some(st) = &mut self.st {
                    st.set_status(&vid, next);
                }
                self.save();
                self.rebuild();
                self.status = Line::from(format!("{name} marked {next}"));
            }
            KeyCode::Char(c @ ('a' | '1'..='9')) => {
                let idx = if c == 'a' {
                    0
                } else {
                    c as usize - '1' as usize
                };
                match it.automations.get(idx).and_then(|id| migrate::get(id)) {
                    Some(a) => {
                        self.params.clear();
                        self.preview(a);
                    }
                    None => {
                        self.status = Line::styled(
                            "No automation for this vendor — follow the manual steps.",
                            dim(),
                        )
                    }
                }
            }
            KeyCode::PageDown | KeyCode::Char('J') => {
                self.detail_scroll = self.detail_scroll.saturating_add(10)
            }
            KeyCode::PageUp | KeyCode::Char('K') => {
                self.detail_scroll = self.detail_scroll.saturating_sub(10)
            }
            _ => {}
        }
    }

    fn preview(&mut self, a: &'static Automation) {
        let Some(it) = self.current() else { return };
        let alt = it
            .options
            .get(self.alt_cur.get(&it.vendor_id).copied().unwrap_or(0))
            .copied()
            .or(it.alternative);
        let ctx = Context {
            root: &self.opts.root,
            cat: self.cat,
            report: self.rep.as_ref(),
            state: self.st.as_ref(),
            vendor: Some(it.vendor),
            alt,
            params: self.params.clone(),
        };
        self.outcome = Some((a.plan)(&ctx));
        self.auto = Some(a);
        self.preview_scroll = 0;
        self.status = Line::default();
        self.mode = Mode::Preview;
    }

    /// Leave the alternate screen so commands (git push, brew…) can prompt.
    fn apply_outside(&mut self, terminal: &mut DefaultTerminal) -> Result<()> {
        let (Some(a), Some(Ok(o))) = (self.auto, &self.outcome) else {
            return Ok(());
        };
        ratatui::restore();
        let mut out = io::stdout();
        println!(
            "\n{}\n",
            console::style(format!(" exodus · {} ", a.title))
                .black()
                .on_yellow()
                .bold()
        );
        let res = migrate::apply(&self.opts.root, &o.changes, &mut out);
        match &res {
            Ok(()) => println!("\n{}", console::style("✓ Done").green()),
            Err(e) => println!("\n{}", console::style(format!("✗ {e:#}")).red()),
        }
        print!(
            "{}",
            console::style("Press any key to return to exodus…").dim()
        );
        out.flush()?;
        // Wait for a key via crossterm (works regardless of the tty's line mode).
        crossterm::terminal::enable_raw_mode()?;
        loop {
            if let Event::Key(k) = event::read()? {
                if k.kind == KeyEventKind::Press {
                    break;
                }
            }
        }
        crossterm::terminal::disable_raw_mode()?;
        // Re-enter the TUI on the existing terminal (a fresh ratatui::init()
        // would query the cursor position, which some terminals never answer).
        crossterm::terminal::enable_raw_mode()?;
        crossterm::execute!(
            io::stdout(),
            crossterm::terminal::EnterAlternateScreen,
            crossterm::cursor::Hide,
            crossterm::terminal::Clear(crossterm::terminal::ClearType::All)
        )?;
        // Sync ratatui's buffer with the now-blank screen so the next frame repaints fully.
        terminal.draw(|f| f.render_widget(Clear, f.area()))?;
        self.status = match res {
            Ok(()) => {
                if let (Some(it), Some(st)) = (self.items.get(self.cursor), &mut self.st) {
                    if let Some(alt) = self
                        .alt_cur
                        .get(&it.vendor_id)
                        .and_then(|&i| it.options.get(i))
                    {
                        st.set_alternative(&it.vendor_id, &alt.id);
                    }
                    if st.get(&it.vendor_id).status == Status::Todo {
                        st.set_status(&it.vendor_id, Status::InProgress);
                    }
                }
                self.save();
                Line::from(format!("✓ Applied {}", a.id)).green()
            }
            Err(e) => Line::from(format!("✗ {e:#}")).red(),
        };
        self.start_scan();
        Ok(())
    }

    // ── drawing ─────────────────────────────────────────────────────────

    fn draw(&mut self, f: &mut Frame) {
        let [header, body, footer] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(3),
            Constraint::Length(1),
        ])
        .areas(f.area());
        self.draw_header(f, header);
        self.draw_footer(f, footer);
        if let Some(e) = &self.error {
            f.render_widget(
                Paragraph::new(format!("Error: {e}"))
                    .red()
                    .wrap(Wrap { trim: false }),
                body,
            );
            return;
        }
        match self.mode {
            Mode::Scanning => {
                const FRAMES: [&str; 8] = ["⣾", "⣽", "⣻", "⢿", "⡿", "⣟", "⣯", "⣷"];
                let msg = Line::from(vec![
                    Span::styled(
                        FRAMES[self.spinner % FRAMES.len()],
                        Style::new().fg(EU_YELLOW),
                    ),
                    format!(" Scanning {} for US vendors…", self.opts.root.display()).into(),
                ]);
                f.render_widget(
                    Paragraph::new(msg).alignment(Alignment::Center),
                    centered(body, body.width, 1),
                );
            }
            Mode::Preview | Mode::Params => self.draw_preview(f, body),
            _ if self.items.is_empty() => {
                let t = Text::from(vec![
                    Line::from("✓ No US vendors detected in this project.").green(),
                    Line::default(),
                    Line::styled(
                        "Press S to include installed apps & cloud CLI configs, or run",
                        dim(),
                    ),
                    Line::styled(
                        "`exodus --domain example.com` to check your email & DNS providers.",
                        dim(),
                    ),
                    Line::default(),
                    Line::styled("Browse the catalogue with `exodus alternatives`.", dim()),
                ]);
                f.render_widget(
                    Paragraph::new(t).alignment(Alignment::Center),
                    centered(body, body.width, 6),
                );
            }
            _ => {
                let [list, detail] =
                    Layout::horizontal([Constraint::Length(LIST_WIDTH), Constraint::Min(20)])
                        .areas(body);
                self.draw_list(f, list);
                self.draw_detail(f, detail);
            }
        }
        if self.mode == Mode::Help {
            self.draw_help(f, body);
        }
    }

    fn draw_header(&self, f: &mut Frame, area: Rect) {
        let mut root = self.opts.root.display().to_string();
        let room = (area.width as usize).saturating_sub(12 + 38 + 12);
        if root.chars().count() > room {
            let tail: String = root
                .chars()
                .rev()
                .take(room.saturating_sub(1))
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            root = format!("…{tail}");
        }
        let mut spans = vec![
            Span::styled(" ★ exodus ", Style::new().fg(EU_YELLOW).bg(EU_BLUE).bold()),
            Span::styled(format!(" {root}"), dim()),
        ];
        if self.opts.system {
            spans.push(Span::styled(" · +system", dim()));
        }
        f.render_widget(Line::from(spans), area);
        if let Some(plan) = &self.plan {
            let (done, total) = plan.progress();
            let w = 20;
            if let Some(filled) = (done * w).checked_div(total) {
                let bar = Line::from(vec![
                    "sovereignty ".into(),
                    "█".repeat(filled).green(),
                    Span::styled("░".repeat(w - filled), dim()),
                    format!(" {}% ", done * 100 / total).into(),
                ]);
                f.render_widget(bar.alignment(Alignment::Right), area);
            }
        }
    }

    fn draw_footer(&self, f: &mut Frame, area: Rect) {
        if self.mode == Mode::Params {
            let l = Line::from(vec![
                "params › ".fg(EU_YELLOW),
                self.input.clone().into(),
                "█".slow_blink(),
                Span::styled(
                    "   e.g. domain=example.com · enter apply · esc cancel",
                    dim(),
                ),
            ]);
            f.render_widget(l, area);
            return;
        }
        let keys = match self.mode {
            Mode::Preview => "y apply · e params · ↑↓ scroll · esc cancel",
            Mode::Help => "any key to close",
            _ if self.focus == Focus::Alts => "↑↓ pick alternative · enter choose · esc back",
            _ => "↑↓ move · tab alternatives · space status · a automate · p plan · S system · ? help · q quit",
        };
        let mut spans = self.status.spans.clone();
        if !spans.is_empty() {
            spans.push("  ".into());
        }
        spans.push(Span::styled(keys, dim()));
        f.render_widget(Line::from(spans), area);
    }

    fn panel(&self, focused: bool) -> Block<'static> {
        Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(if focused {
                Style::new().fg(EU_YELLOW)
            } else {
                dim()
            })
    }

    fn draw_list(&mut self, f: &mut Frame, area: Rect) {
        let block = self.panel(self.focus == Focus::List);
        let inner = block.inner(area);
        f.render_widget(block, area);
        let h = inner.height as usize;
        let w = inner.width as usize;
        // rows: (phase header) or item index
        let mut rows: Vec<Result<usize, u8>> = vec![];
        let mut cur_row = 0;
        let mut phase = 0;
        for (i, it) in self.items.iter().enumerate() {
            if it.phase != phase {
                phase = it.phase;
                rows.push(Err(phase));
            }
            if i == self.cursor {
                cur_row = rows.len();
            }
            rows.push(Ok(i));
        }
        if cur_row <= 1 {
            self.list_offset = 0;
        } else if cur_row < self.list_offset {
            self.list_offset = cur_row;
        } else if cur_row >= self.list_offset + h {
            self.list_offset = cur_row + 1 - h;
        }
        let name_w = w.saturating_sub(5);
        let mut lines = vec![];
        for row in rows.iter().skip(self.list_offset).take(h) {
            match *row {
                Err(ph) => {
                    let title: String = phase_title(ph).chars().take(w.saturating_sub(9)).collect();
                    lines.push(Line::from(vec![
                        Span::styled(format!("Phase {ph} "), Style::new().fg(EU_YELLOW).bold()),
                        Span::styled(title, dim()),
                    ]));
                }
                Ok(i) => {
                    let it = &self.items[i];
                    let mut name: String = it.vendor_name.chars().take(name_w).collect();
                    if it.vendor_name.chars().count() > name_w {
                        name.pop();
                        name.push('…');
                    }
                    let padded = format!("{name:<name_w$}");
                    let dot = Span::styled("•", difficulty_style(it.difficulty));
                    let line = if i == self.cursor {
                        let st = if self.focus == Focus::List {
                            Style::new().fg(Color::White).bg(EU_BLUE).bold()
                        } else {
                            Style::new().bold()
                        };
                        Line::from(vec![
                            Span::styled(format!("› {padded}"), st),
                            " ".into(),
                            dot,
                        ])
                    } else if it.gone {
                        Line::from(vec![
                            "● ".green(),
                            Span::styled(padded, dim()),
                            " ".into(),
                            dot,
                        ])
                    } else {
                        Line::from(vec![
                            status_icon(it.status),
                            " ".into(),
                            padded.into(),
                            " ".into(),
                            dot,
                        ])
                    };
                    lines.push(line);
                }
            }
        }
        f.render_widget(Paragraph::new(lines), inner);
    }

    fn detail_text(&self, width: usize) -> Text<'static> {
        let Some(it) = self.current() else {
            return Text::default();
        };
        let bold = Style::new().bold();
        let mut l: Vec<Line> = vec![];
        l.push(Line::from(vec![
            Span::styled(it.vendor_name.clone(), Style::new().fg(EU_YELLOW).bold()),
            Span::styled(
                format!(
                    "  {} · {}",
                    it.vendor.country,
                    self.cat.category(&it.category).name
                ),
                dim(),
            ),
        ]));
        l.push(Line::from(vec![
            "difficulty ".into(),
            Span::styled(it.difficulty.to_string(), difficulty_style(it.difficulty)),
            " · status ".into(),
            status_icon(it.status),
            format!(" {}", it.status).into(),
        ]));
        if it.gone {
            l.push(Line::from("✓ No longer detected in this project — migrated!").green());
        }
        if !it.notes.is_empty() {
            l.push(Line::default());
            l.extend(hang("", &it.notes, width, dim()));
        }
        l.push(Line::default());
        l.push(Line::styled("European alternatives", bold));
        let cur = self.alt_cur.get(&it.vendor_id).copied().unwrap_or(0);
        for (i, a) in it.options.iter().enumerate() {
            let mut tags = a.tag();
            if a.open_source {
                tags += " · open source";
            }
            let chosen = it.alternative.is_some_and(|c| c.id == a.id);
            let line = if self.focus == Focus::Alts && i == cur {
                Line::from(vec![
                    Span::styled(
                        format!("› {}", a.name),
                        Style::new().fg(Color::White).bg(EU_BLUE).bold(),
                    ),
                    Span::styled(format!(" {tags}"), dim()),
                ])
            } else {
                Line::from(vec![
                    if chosen { "★ ".green() } else { "  ".into() },
                    a.name.clone().into(),
                    Span::styled(format!(" {tags}"), dim()),
                ])
            };
            l.push(line);
        }
        if let Some(a) = it.options.get(cur) {
            l.extend(hang(
                "  ",
                &format!("{} {}", a.description, a.url),
                width,
                dim(),
            ));
        }
        let autos: Vec<&Automation> = it
            .automations
            .iter()
            .filter_map(|a| migrate::get(a))
            .collect();
        if !autos.is_empty() {
            l.push(Line::default());
            l.push(Line::styled("Automations", bold));
            for (i, a) in autos.iter().enumerate() {
                l.push(Line::from(vec![
                    Span::styled(format!("  [{}] ", i + 1), Style::new().fg(ACCENT)),
                    a.title.into(),
                    Span::styled(format!(" {}", a.id), dim()),
                ]));
            }
        }
        if !it.steps.is_empty() {
            l.push(Line::default());
            l.push(Line::styled("Migration path", bold));
            for (i, s) in it.steps.iter().enumerate() {
                l.extend(hang(&format!("  {}. ", i + 1), s, width, Style::new()));
            }
        }
        if !it.gone {
            l.push(Line::default());
            l.push(Line::from(vec![
                Span::styled("Evidence", bold),
                Span::styled(format!(" ({})", it.evidence_count), dim()),
            ]));
            for (i, e) in it.evidence.iter().enumerate() {
                if i == 15 {
                    l.push(Line::styled(
                        format!("  … {} more (exodus scan -v)", it.evidence_count - 15),
                        dim(),
                    ));
                    break;
                }
                let loc = e.location();
                l.push(Line::from(vec![
                    format!("  • {}", e.detail).into(),
                    Span::styled(format!("  {loc}"), dim()),
                ]));
            }
        }
        Text::from(l)
    }

    fn draw_detail(&mut self, f: &mut Frame, area: Rect) {
        let block = self.panel(self.focus == Focus::Alts);
        let width = block.inner(area).width as usize;
        let p = Paragraph::new(self.detail_text(width))
            .block(block)
            .wrap(Wrap { trim: false })
            .scroll((self.detail_scroll, 0));
        f.render_widget(p, area);
    }

    fn draw_preview(&self, f: &mut Frame, area: Rect) {
        let (Some(a), Some(outcome)) = (self.auto, &self.outcome) else {
            return;
        };
        let it = self.current();
        let alt = it.and_then(|it| {
            it.options
                .get(self.alt_cur.get(&it.vendor_id).copied().unwrap_or(0))
                .copied()
        });
        let mut l: Vec<Line> = vec![
            Line::styled(
                format!(
                    "{}  ({} → {})",
                    a.title,
                    it.map(|i| i.vendor_name.as_str()).unwrap_or("?"),
                    alt.map(|a| a.name.as_str()).unwrap_or("?")
                ),
                Style::new().fg(EU_YELLOW).bold(),
            ),
            Line::styled(a.description, dim()),
            Line::default(),
        ];
        match outcome {
            Err(e) => {
                l.push(Line::from(format!("✗ {e:#}")).red());
                if !a.params.is_empty() {
                    l.push(Line::default());
                    l.push(Line::from(vec![
                        "Press ".into(),
                        "e".bold(),
                        " to set parameters:".into(),
                    ]));
                    for p in a.params {
                        l.push(Line::from(vec![
                            Span::styled(format!("  {}", p.name), Style::new().fg(ACCENT)),
                            Span::styled(format!("  {}", p.description), dim()),
                        ]));
                    }
                }
            }
            Ok(o) => {
                for line in migrate::preview(o).lines() {
                    let t = line.trim_start();
                    let styled = if line.starts_with("    ") && t.starts_with("+ ") {
                        Line::from(line.to_string()).green()
                    } else if line.starts_with("    ") && t.starts_with("- ") {
                        Line::from(line.to_string()).red()
                    } else if line.starts_with("run ")
                        || line.starts_with("write ")
                        || line.starts_with("modify ")
                    {
                        Line::from(line.to_string()).bold()
                    } else if t.starts_with('│') || t.starts_with('┆') {
                        Line::styled(line.to_string(), dim())
                    } else if line.starts_with("Manual follow-up") {
                        Line::styled(line.to_string(), Style::new().fg(EU_YELLOW).bold())
                    } else {
                        Line::from(line.to_string())
                    };
                    l.push(styled);
                }
            }
        }
        let p = Paragraph::new(l)
            .block(self.panel(true))
            .wrap(Wrap { trim: false })
            .scroll((self.preview_scroll, 0));
        f.render_widget(p, area);
    }

    fn draw_help(&self, f: &mut Frame, area: Rect) {
        let help = "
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
";
        let r = centered(area, 82.min(area.width), 20.min(area.height));
        f.render_widget(Clear, r);
        f.render_widget(
            Paragraph::new(help).block(self.panel(true).title(" help ")),
            r,
        );
    }
}

/// Word-wrap `text` to `width`, prefixing the first line with `prefix` and
/// indenting continuation lines to match it.
fn hang(prefix: &str, text: &str, width: usize, style: Style) -> Vec<Line<'static>> {
    let indent = prefix.chars().count();
    let avail = width.saturating_sub(indent).max(10);
    let mut lines: Vec<String> = vec![];
    let mut cur = String::new();
    for word in text.split_whitespace() {
        let need = if cur.is_empty() {
            word.chars().count()
        } else {
            cur.chars().count() + 1 + word.chars().count()
        };
        if need > avail && !cur.is_empty() {
            lines.push(std::mem::take(&mut cur));
        }
        if !cur.is_empty() {
            cur.push(' ');
        }
        cur.push_str(word);
    }
    lines.push(cur);
    lines
        .into_iter()
        .enumerate()
        .map(|(i, t)| {
            let lead = if i == 0 {
                prefix.to_string()
            } else {
                " ".repeat(indent)
            };
            Line::styled(format!("{lead}{t}"), style)
        })
        .collect()
}

fn centered(area: Rect, w: u16, h: u16) -> Rect {
    let x = area.x + area.width.saturating_sub(w) / 2;
    let y = area.y + area.height.saturating_sub(h) / 2;
    Rect::new(x, y, w.min(area.width), h.min(area.height))
}
