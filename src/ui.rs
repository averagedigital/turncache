mod sidebar;
use anyhow::{Result, bail};
use crossterm::{
    event::{self, Event, KeyCode as K, KeyEventKind, KeyModifiers as M},
    execute,
};
use ratatui::{
    DefaultTerminal,
    layout::{Constraint as C, Layout},
    prelude::*,
    widgets::{Block, Borders, Paragraph},
};
use std::{
    io::{self, IsTerminal},
    time::Duration,
};
use unicode_width::UnicodeWidthChar;

pub const COMMANDS: &[(&str, &str)] = &[
    ("/model", "Switch model"),
    ("/status", "Show provider, model and session"),
    ("/login", "Sign in with ChatGPT"),
    ("/usage", "Show session token usage"),
    ("/metrics", "Show detailed session metrics"),
    ("/new", "Start a new session"),
    ("/resume", "Resume a saved session"),
    ("/sessions", "List saved sessions"),
    ("/save", "Save session by name"),
    ("/exec", "Run a command locally"),
    ("/logs", "Read output · r1:5-12"),
    ("/history", "List command results"),
    ("/memory", "Show pinned context"),
    ("/jobs", "List background jobs"),
    ("/stop", "Stop a job · j1"),
    ("/workflows", "List or inspect workflows"),
    ("/endpoint", "Show or set HTTP endpoint"),
    ("/clear", "Start a new session"),
    ("/help", "Show commands and examples"),
    ("/quit", "Exit Turncache"),
    ("/exit", "Exit Turncache"),
];
const WHITE: Color = Color::Rgb(250, 248, 248);
const FADE: Color = Color::Rgb(169, 164, 168);
const ROSE: Color = Color::Rgb(255, 176, 178);
const RED: Color = Color::Rgb(255, 76, 83);
const PANEL: Color = Color::Rgb(36, 35, 37);
const SELECTED: Color = Color::Rgb(93, 20, 29);

pub fn usage(v: &serde_json::Value) -> String {
    v.as_u64().map_or_else(|| "—".into(), |n| n.to_string())
}
pub fn clean(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect()
}
fn wrapped(text: &str, width: usize) -> Vec<String> {
    let mut out = vec![];
    for line in text.split('\n') {
        let mut row = String::new();
        let mut w = 0;
        for c in line.chars() {
            let n = c.width().unwrap_or(0);
            if w + n > width && !row.is_empty() {
                out.push(row);
                row = String::new();
                w = 0;
            }
            row.push(c);
            w += n;
        }
        out.push(row);
    }
    out
}

fn message_rows(text: &str, width: usize) -> Vec<String> {
    use unicode_width::UnicodeWidthStr;
    let mut rows = Vec::new();
    for line in text.split('\n') {
        let mut row = String::new();
        let mut used = 0;
        for word in line.split_inclusive(char::is_whitespace) {
            let n = word.trim_end().width();
            if used > 0 && used + n > width {
                rows.push(row.trim_end().to_owned());
                row.clear();
                used = 0;
            }
            if n > width {
                let mut chunks = wrapped(word.trim_end(), width);
                row = chunks.pop().unwrap_or_default();
                rows.extend(chunks);
                used = row.width();
                if word.ends_with(char::is_whitespace) {
                    row.push(' ');
                    used += 1;
                }
            } else {
                row.push_str(word);
                used += word.width();
            }
        }
        rows.push(row.trim_end().to_owned());
    }
    rows
}

fn style(line: &str) -> Line<'static> {
    if let Some((id, details)) = line.split_once("  ·  exit ") {
        let status = if details.starts_with("0 ") {
            WHITE
        } else {
            RED
        };
        return Line::from(vec![
            id.to_owned().bold().fg(status),
            "  ·  exit ".fg(FADE),
            details.to_owned().fg(status),
        ]);
    }
    let color = if line.starts_with('+') {
        WHITE
    } else if line.starts_with('-') || line.starts_with("Error") {
        RED
    } else if line.starts_with("›") || line.starts_with("◆") || line.starts_with("@@") {
        ROSE
    } else if line.starts_with("Run ") || line.starts_with("Replace ") || line.starts_with("Read ")
    {
        RED
    } else if line.starts_with('#') {
        return Line::from(line.to_owned().bold().fg(WHITE));
    } else if line.starts_with("  │") || line.starts_with("  ╰") {
        ROSE
    } else if line.contains(" · ") {
        FADE
    } else {
        WHITE
    };
    Line::from(
        line.split_inclusive('`')
            .enumerate()
            .map(|(i, s)| {
                if i % 2 == 1 {
                    s.to_owned().fg(WHITE)
                } else {
                    s.to_owned().fg(color)
                }
            })
            .collect::<Vec<_>>(),
    )
}

fn activity(text: &str, width: usize) -> Line<'static> {
    use unicode_width::UnicodeWidthStr;
    let mut row = text.to_string();
    if row.width() > width {
        let mut left = width.saturating_sub(1);
        row = text
            .chars()
            .take_while(|c| {
                let Some(n) = left.checked_sub(c.width().unwrap_or(0)) else {
                    return false;
                };
                left = n;
                true
            })
            .collect();
        row.push('…');
    }
    let failure = row.starts_with("  ×");
    let (id, detail) = row.split_once("  ·  ").unwrap_or((&row, ""));
    let mut spans = vec![id.to_owned().fg(if failure { RED } else { ROSE }).bold()];
    if !detail.is_empty() {
        spans.push(format!("  ·  {detail}").fg(if failure { WHITE } else { FADE }));
    }
    Line::from(spans)
}

fn markdown(text: &str, width: usize) -> Vec<Line<'static>> {
    let mut lines = vec![];
    let mut fence = false;
    for raw in text.split('\n') {
        if raw.trim_start().starts_with("```") {
            fence = !fence;
            continue;
        }
        let title = raw.trim_start_matches('#');
        let heading = !fence && title.len() != raw.len() && title.starts_with(' ');
        let body = if heading { title.trim_start() } else { raw };
        let rows = if fence {
            wrapped(body, width)
        } else {
            message_rows(body, width)
        };
        let mut bold = false;
        let mut code = false;
        for row in rows {
            let mut line = Line::from(if lines.is_empty() {
                "• ".fg(RED)
            } else {
                "  ".fg(FADE)
            });
            if fence {
                line.spans.push(row.fg(WHITE));
                line.spans
                    .push(" ".repeat((width + 2).saturating_sub(line.width())).into());
                lines.push(line.bg(PANEL));
                continue;
            }
            let mut chars = row.chars().peekable();
            let mut part = String::new();
            while let Some(c) = chars.next() {
                let strong = !code && c == '*' && chars.peek() == Some(&'*');
                if c != '`' && !strong {
                    part.push(c);
                    continue;
                }
                if !part.is_empty() {
                    line.spans.push(if code {
                        part.fg(ROSE).bg(PANEL)
                    } else if bold || heading {
                        part.fg(WHITE).bold()
                    } else {
                        part.fg(WHITE)
                    });
                    part = String::new();
                }
                if strong {
                    chars.next();
                    bold = !bold;
                } else {
                    code = !code;
                }
            }
            if !part.is_empty() {
                line.spans.push(if code {
                    part.fg(ROSE).bg(PANEL)
                } else if bold || heading {
                    part.fg(WHITE).bold()
                } else {
                    part.fg(WHITE)
                });
            }
            lines.push(line);
        }
    }
    lines
}

#[derive(Debug)]
pub struct Declined;
impl std::fmt::Display for Declined {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("command declined")
    }
}
impl std::error::Error for Declined {}

#[derive(Default)]
pub struct Ui {
    term: Option<DefaultTerminal>,
    pub autosave: Option<crate::saved::Autosave>,
    pub interactive: bool,
    pub autonomous: bool,
    pub lines: Vec<String>,
    pub model: String,
    pub meter: String,
    pub usage_line: Line<'static>,
    pub stream: String,
    pub pending: String,
    pub sessions: Vec<String>,
    pub(crate) sidebar: sidebar::Sidebar,
    pub models: Vec<(String, String)>,
    pub subscription: bool,
    choice: usize,
    input: String,
    cursor: usize,
    scroll: usize,
    history: Vec<String>,
    index: usize,
    dirty: bool,
    pub busy: bool,
    selected: bool,
    review_hidden: bool,
    pub queued: std::collections::VecDeque<String>,
    confirm: bool,
    prompt: String,
    decision: Option<bool>,
    page: usize,
}

impl Drop for Ui {
    fn drop(&mut self) {
        if self.term.is_some() {
            let _ = execute!(io::stdout(), event::DisableBracketedPaste);
            ratatui::restore();
        }
    }
}

impl Ui {
    fn set_mode(&mut self, interactive: bool, model: String) {
        self.interactive = interactive;
        self.model = model;
        self.dirty = true;
    }
    pub fn new(interactive: bool, model: String) -> Result<Self> {
        let mut ui = Self::default();
        ui.set_mode(interactive, model);
        if interactive && io::stdin().is_terminal() && io::stdout().is_terminal() {
            ui.term = Some(ratatui::try_init()?);
            execute!(io::stdout(), event::EnableBracketedPaste)?;
        }
        Ok(ui)
    }
    pub fn log(&mut self, line: impl AsRef<str>) {
        let s = clean(line.as_ref());
        if !self.interactive {
            eprintln!("{s}");
            return;
        }
        if self.term.is_none() {
            println!("{s}");
        }
        self.lines.push(s);
        if self.lines.len() > 1500 {
            self.lines.drain(..300);
        }
        self.dirty = true;
    }
    pub fn set_usage(
        &mut self,
        calls: u64,
        input: Option<u64>,
        output: Option<u64>,
        rate: Option<f64>,
    ) {
        fn compact(n: Option<u64>) -> String {
            match n {
                None => "—".into(),
                Some(n) if n >= 1_000_000 => format!("{:.1}M", n as f64 / 1e6),
                Some(n) if n >= 1000 => format!("{:.1}k", n as f64 / 1e3),
                Some(n) => n.to_string(),
            }
        }
        let count = format!("{calls} call{}", if calls == 1 { "" } else { "s" });
        let mut spans = vec![
            "↑ ".fg(RED),
            compact(input).fg(WHITE),
            " in   ".fg(FADE),
            "↓ ".fg(RED),
            compact(output).fg(WHITE),
            " out   ".fg(FADE),
            count.clone().fg(FADE),
        ];
        self.meter = format!(
            "{count}  ·  {} in  ·  {} out",
            input.map_or("—".into(), |n| n.to_string()),
            output.map_or("—".into(), |n| n.to_string())
        );
        if let Some(rate) = rate {
            let pct = format!("{:.0}% cache", rate * 100.);
            spans.push(format!("   {pct}").fg(FADE));
            self.meter.push_str(&format!("  ·  {pct}"));
        }
        self.usage_line = Line::from(spans);
    }
    pub fn preview(&mut self, content: &str) {
        if self.is_terminal() && crate::commands::answer_text(content).is_some() {
            self.stream.clear();
            self.stream.push_str(content);
            self.dirty = true;
        }
    }
    pub fn interrupted(&mut self, content: &str) {
        self.stream.clear();
        if let Some(text) = crate::commands::answer_text(content) {
            self.log(format!("• {text}\n"));
            self.log("Incomplete reply  ·  received text retained");
        }
    }
    pub fn answer(&mut self, text: &str) {
        self.stream.clear();
        if self.interactive {
            self.log(format!("• {text}\n"))
        } else {
            println!("{}", clean(text))
        }
    }
    pub fn is_terminal(&self) -> bool {
        self.term.is_some()
    }
    pub fn redraw(&mut self) -> Result<()> {
        self.dirty = true;
        self.draw()
    }
    fn draw(&mut self) -> Result<()> {
        if !self.dirty {
            return Ok(());
        }
        let Some(mut term) = self.term.take() else {
            return Ok(());
        };
        let result = term.draw(|f| self.render(f)).map(|_| ());
        self.term = Some(term);
        result?;
        self.dirty = false;
        Ok(())
    }
    pub fn reset_editor(&mut self) {
        self.history.clear();
        self.index = 0;
        self.input.clear();
        self.cursor = 0;
        self.scroll = 0;
        self.selected = false;
        self.choice = 0;
        self.queued.clear();
        self.pending.clear();
    }
    pub fn browse(&mut self) -> Result<()> {
        self.sessions = crate::saved::list()?;
        self.sidebar.open(crate::saved::chats(&self.sessions));
        self.dirty = true;
        Ok(())
    }
    pub fn pick_model(&mut self) {
        self.input = "/model ".into();
        self.cursor = self.input.len();
        self.choice = 0;
        self.dirty = true;
    }
    fn choices(&self) -> Vec<(&str, &str)> {
        if self.confirm || !self.input.starts_with('/') {
            return Vec::new();
        }
        if let Some(prefix) = self.input.strip_prefix("/resume ") {
            return self
                .sessions
                .iter()
                .filter(|name| name.starts_with(prefix))
                .map(|name| (name.as_str(), "Resume session"))
                .collect();
        }
        if let Some(prefix) = self.input.strip_prefix("/model ") {
            let mut rows: Vec<_> = self
                .models
                .iter()
                .filter(|(id, _)| id.starts_with(prefix))
                .map(|(id, name)| (id.as_str(), name.as_str()))
                .collect();
            if let Some(i) = rows.iter().position(|(id, _)| *id == prefix) {
                rows.swap(0, i);
            }
            return rows;
        }
        COMMANDS
            .iter()
            .copied()
            .filter(|(cmd, _)| {
                cmd.starts_with(&self.input) && !(self.subscription && *cmd == "/endpoint")
            })
            .collect()
    }
    fn approval_panel(&mut self, f: &mut Frame) -> Rect {
        let area = f.area();
        self.review_hidden = area.width < 26 || area.height < 7;
        if self.review_hidden {
            self.decision = None;
            f.render_widget(
                Paragraph::new("Resize to review\nEsc to decline").fg(ROSE),
                area,
            );
            return Rect::default();
        }
        let width = usize::from(area.width.saturating_sub(4)).max(1);
        let (title, details) = self
            .prompt
            .split_once('\n')
            .unwrap_or(("Allow this action?", self.prompt.as_str()));
        let mut lines: Vec<Line> = wrapped(title, width)
            .into_iter()
            .map(|s| Line::from(format!("  {s}").fg(WHITE).bold()))
            .collect();
        if area.height >= 12 {
            lines.push(Line::default());
        }
        for detail in details.lines() {
            for row in wrapped(detail, width) {
                if detail.starts_with("$ ") {
                    let mut spans = vec![Span::raw("  ")];
                    for (i, word) in row.split_inclusive(char::is_whitespace).enumerate() {
                        let color = match word.trim() {
                            "$" => WHITE,
                            s if s.starts_with('-') => ROSE,
                            s if s.starts_with('\'') || s.starts_with('"') => {
                                Color::Rgb(175, 213, 163)
                            }
                            _ if i == 1 && row.starts_with("$ ") => Color::Rgb(176, 197, 245),
                            _ => WHITE,
                        };
                        spans.push(word.to_owned().fg(color));
                    }
                    lines.push(Line::from(spans));
                } else if let Some((key, value)) = row.split_once(": ") {
                    lines.push(Line::from(vec![
                        format!("  {key}: ").fg(FADE),
                        value.to_owned().fg(WHITE),
                    ]));
                } else {
                    lines.push(Line::from(format!("  {row}").fg(WHITE)));
                }
            }
        }
        let height = (lines.len() + 5).min(area.height as usize) as u16;
        let [chat, panel] = Layout::vertical([C::Min(0), C::Length(height)]).areas(area);
        let available = usize::from(height.saturating_sub(4)).max(1);
        let pages = lines.len().div_ceil(available);
        self.page = self.page.min(pages.saturating_sub(1));
        let mut rows: Vec<_> = lines
            .into_iter()
            .skip(self.page * available)
            .take(available)
            .collect();
        while rows.len() < available {
            rows.push(Line::default());
        }
        for (allow, label) in [(true, "1. Allow once"), (false, "2. Decline")] {
            let selected = self.decision == Some(allow);
            let mut line = Line::from(vec![
                if selected {
                    "› ".fg(RED).bold()
                } else {
                    "  ".into()
                },
                label.fg(WHITE).bold(),
            ]);
            line.spans.push(
                " ".repeat((area.width as usize).saturating_sub(line.width()))
                    .into(),
            );
            rows.push(if selected { line.bg(SELECTED) } else { line });
        }
        let help = if !self.input.is_empty() && pages == 1 {
            "  ↑↓ select   Enter confirm   Esc decline".into()
        } else if width < 50 && pages > 1 {
            format!(" PgUp/PgDn {}/{}  ↵ OK  Esc no", self.page + 1, pages)
        } else if width < 40 {
            " ↑↓  Enter OK  Esc no".into()
        } else if pages > 1 {
            format!(
                "  PgUp/PgDn {}/{}   ↑↓ select   Enter confirm   Esc no",
                self.page + 1,
                pages
            )
        } else {
            "  1 allow   2 decline   ↑↓ select   Enter confirm".into()
        };
        rows.push(Line::from(help.fg(FADE)));
        f.render_widget(
            Paragraph::new(rows)
                .bg(PANEL)
                .block(Block::default().padding(ratatui::widgets::Padding::top(1))),
            panel,
        );
        chat
    }
    fn render(&mut self, f: &mut Frame) {
        let chat = if self.confirm {
            self.approval_panel(f)
        } else if self.sidebar.visible {
            self.sidebar.render(f)
        } else {
            f.area()
        };
        if chat.width == 0 || chat.height == 0 {
            return;
        }
        let w = usize::from(chat.width.saturating_sub(4)).max(1);
        let input = wrapped(&self.input, w);
        let rows = input.len().clamp(1, 5);
        let choices = self.choices();
        let size = choices
            .len()
            .min(7)
            .min(f.area().height.saturating_sub(7 + rows as u16) as usize);
        let [head, body, bar, menu, edit, foot] = Layout::vertical([
            C::Length(2),
            C::Min(1),
            C::Length(u16::from(!self.confirm)),
            C::Length(size as u16),
            C::Length(if self.confirm { 0 } else { rows as u16 + 2 }),
            C::Length(u16::from(!self.confirm)),
        ])
        .areas(chat);
        let dir = std::env::current_dir()
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_default();
        f.render_widget(
            Paragraph::new(Line::from(vec![
                " ◆ ".bold().fg(RED),
                " turncache  ".bold().fg(WHITE),
                clean(&self.model).fg(WHITE),
                if self.autonomous {
                    "   AUTO".bold().fg(RED)
                } else {
                    "   ASK".fg(FADE)
                },
                format!("   / {}", clean(&dir)).fg(FADE),
            ]))
            .block(
                Block::default()
                    .borders(Borders::BOTTOM)
                    .border_style(Color::DarkGray),
            ),
            head,
        );
        let mut lines = Vec::new();
        let live = crate::commands::answer_text(&self.stream)
            .map(clean)
            .unwrap_or_default();
        let count = body.height as usize;
        for (s, streaming) in self
            .lines
            .iter()
            .map(|s| (s, false))
            .chain(std::iter::once((&live, true)))
            .rev()
        {
            if lines.len() >= count + self.scroll {
                break;
            }
            if streaming && s.is_empty() {
                continue;
            }
            if streaming || s.starts_with("• ") {
                let text = if streaming {
                    s.as_str()
                } else {
                    &s["• ".len()..]
                };
                lines.extend(
                    markdown(&text.replace('\t', "    "), w.saturating_sub(2).max(1))
                        .into_iter()
                        .rev(),
                );
                lines.push(Line::default());
                continue;
            }
            if let Some(text) = s.strip_prefix("› ") {
                let rows = message_rows(&text.replace('\t', "    "), w.saturating_sub(2).max(1));
                let bg = Color::Rgb(43, 41, 43);
                lines.push(Line::from(" ".repeat(w)).bg(bg));
                for (i, row) in rows.into_iter().enumerate().rev() {
                    let mut line = Line::from(vec![
                        if i == 0 { "› ".fg(RED) } else { "  ".into() },
                        row.fg(WHITE),
                    ]);
                    line.spans
                        .push(" ".repeat(w.saturating_sub(line.width())).into());
                    lines.push(line.bg(bg));
                }
                lines.push(Line::from(" ".repeat(w)).bg(bg));
                continue;
            }
            if s.starts_with("  ✓ ") || s.starts_with("  × ") {
                lines.push(activity(s, w));
                continue;
            }
            for line in s.rsplit('\n') {
                if lines.len() >= count + self.scroll {
                    break;
                }
                lines.extend(
                    wrapped(&line.replace('\t', "    "), w)
                        .into_iter()
                        .rev()
                        .map(|row| style(&row)),
                );
            }
        }
        let offset = self.scroll.min(lines.len().saturating_sub(count));
        let visible = lines
            .into_iter()
            .skip(offset)
            .take(count)
            .rev()
            .collect::<Vec<_>>();
        f.render_widget(
            Paragraph::new(visible)
                .block(Block::default().padding(ratatui::widgets::Padding::horizontal(2))),
            body,
        );
        if self.confirm {
            return;
        }
        f.render_widget(
            Paragraph::new(self.usage_line.clone())
                .block(Block::default().padding(ratatui::widgets::Padding::horizontal(2))),
            bar,
        );
        if size > 0 {
            let start = (self.choice + 1).saturating_sub(size);
            let width = choices
                .iter()
                .map(|(name, _)| name.len())
                .max()
                .unwrap_or(0)
                .min(28);
            let items = choices
                .iter()
                .enumerate()
                .skip(start)
                .take(size)
                .map(|(i, (name, hint))| {
                    let active = i == self.choice;
                    let marker = if active { " › " } else { "   " };
                    let mut row = Line::from(vec![
                        marker.fg(RED).bold(),
                        format!("{name:width$}  ").fg(WHITE).bold(),
                        hint.fg(if active { WHITE } else { FADE }),
                    ]);
                    row.spans.push(
                        " ".repeat((menu.width as usize).saturating_sub(row.width()))
                            .into(),
                    );
                    if active { row.bg(SELECTED) } else { row }
                })
                .collect::<Vec<_>>();
            f.render_widget(Paragraph::new(items), menu);
        }
        let prefix = wrapped(&self.input[..self.cursor], w);
        let start = prefix.len().saturating_sub(rows);
        let mut editor = input
            .iter()
            .skip(start)
            .take(rows)
            .enumerate()
            .map(|(i, l)| {
                Line::from(vec![
                    if i == 0 {
                        " › ".bold().fg(RED)
                    } else {
                        "   ".into()
                    },
                    if self.selected {
                        l.as_str().fg(WHITE).bg(SELECTED)
                    } else {
                        l.as_str().fg(WHITE)
                    },
                ])
            })
            .collect::<Vec<_>>();
        if self.input.is_empty() {
            editor = vec![Line::from(vec![
                " › ".bold().fg(RED),
                "Ask a question or type /help".fg(FADE),
            ])];
        }
        f.render_widget(
            Paragraph::new(editor).block(
                Block::default()
                    .borders(Borders::TOP | Borders::BOTTOM)
                    .border_style(RED),
            ),
            edit,
        );
        let help = if size > 0 {
            "  ↑↓ select   Enter choose   Tab fill   Esc cancel"
        } else if self.busy {
            "  Esc stop    Enter steer    PgUp scroll"
        } else {
            "  / commands   Tab complete   ← chats   Ctrl+U clear   Alt+Enter newline"
        };
        f.render_widget(Paragraph::new(help.fg(FADE)), foot);
        if !self.sidebar.visible && edit.height >= 3 && edit.width > 4 {
            let col = prefix
                .last()
                .map(|s| unicode_width::UnicodeWidthStr::width(s.as_str()))
                .unwrap_or(0);
            f.set_cursor_position((
                edit.x + 3 + col as u16,
                edit.y + (prefix.len() - start) as u16,
            ));
        }
    }
    fn key(&mut self, e: Event) -> Result<Option<String>> {
        self.dirty = true;
        if self.sidebar.visible && !self.confirm {
            if let Event::Key(k) = e
                && k.kind != KeyEventKind::Release
            {
                return Ok(self.sidebar.key(k.code));
            }
            return Ok(None);
        }
        if let Event::Paste(text) = e {
            self.choice = 0;
            if self.confirm {
                self.decision = None;
            } else {
                if self.selected {
                    self.input.clear();
                    self.cursor = 0;
                    self.selected = false;
                }
                let s = clean(&text.replace('\r', "\n"));
                self.input.insert_str(self.cursor, &s);
                self.cursor += s.len();
            }
            return Ok(None);
        }
        let Event::Key(k) = e else { return Ok(None) };
        if k.kind == KeyEventKind::Release {
            return Ok(None);
        }
        let ctrl = k.modifiers.contains(M::CONTROL);
        if self.confirm {
            if k.kind != KeyEventKind::Press {
                return Ok(None);
            }
            if ctrl && k.code == K::Char('c') {
                bail!("cancelled");
            }
            if !k.modifiers.is_empty() {
                self.decision = None;
                return Ok(None);
            }
            match k.code {
                K::Esc => return Ok(Some("n".into())),
                K::PageUp => self.page = self.page.saturating_sub(1),
                K::PageDown => self.page = self.page.saturating_add(1),
                K::Char('2') => return Ok(Some("n".into())),
                _ if self.review_hidden => return Ok(None),
                K::Char('1') if self.input.is_empty() => return Ok(Some("y".into())),
                K::Up => self.decision = Some(true),
                K::Down => self.decision = Some(false),
                K::Enter => {
                    return Ok(self
                        .decision
                        .map(|yes| if yes { "y".into() } else { "n".into() }));
                }
                _ => self.decision = None,
            }
            return Ok(None);
        }
        if ctrl && k.code == K::Char('a') {
            self.selected = !self.input.is_empty();
            return Ok(None);
        }
        if (ctrl && k.code == K::Char('u'))
            || (self.selected && !ctrl && matches!(k.code, K::Char(_) | K::Backspace | K::Delete))
        {
            self.input.clear();
            self.cursor = 0;
            self.choice = 0;
        }
        self.selected = false;
        if matches!(k.code, K::Up | K::Down | K::Tab | K::Enter) && k.modifiers.is_empty() {
            let choices = self.choices();
            if !choices.is_empty() {
                let n = choices.len();
                match k.code {
                    K::Up => {
                        self.choice = (self.choice + n - 1) % n;
                        return Ok(None);
                    }
                    K::Down => {
                        self.choice = (self.choice + 1) % n;
                        return Ok(None);
                    }
                    _ => {
                        let name = choices[self.choice.min(n - 1)].0;
                        let needs_arg = (self.busy && name == "/model")
                            || matches!(name, "/exec" | "/logs" | "/stop" | "/save" | "/resume");
                        self.input = if name.starts_with('/') {
                            name.to_string()
                        } else if self.input.starts_with("/resume ") {
                            format!("/resume {name}")
                        } else {
                            format!("/model {name}")
                        };
                        if k.code == K::Tab || needs_arg {
                            self.input.push(' ');
                            self.cursor = self.input.len();
                            self.choice = 0;
                            return Ok(None);
                        }
                    }
                }
            }
        }
        self.choice = 0;
        match k.code {
            K::PageUp => self.scroll = self.scroll.saturating_add(8).min(10000),
            K::PageDown => self.scroll = self.scroll.saturating_sub(8),
            K::Char('c') if ctrl => {
                if self.busy {
                    bail!("cancelled")
                }
                return Ok(Some("/quit".into()));
            }
            K::Esc if self.busy => bail!("cancelled"),
            K::Esc => {
                self.input.clear();
                self.cursor = 0;
                self.scroll = 0;
            }
            K::Left if self.cursor == 0 && k.modifiers.is_empty() => {
                return Ok(Some("/sessions".into()));
            }
            K::Char('p') if ctrl => return Ok(Some("/sessions".into())),
            K::Char('d') if ctrl && self.input.is_empty() => return Ok(Some("/quit".into())),
            K::Char(c) if !ctrl => {
                self.input.insert(self.cursor, c);
                self.cursor += c.len_utf8();
            }
            K::Enter if k.modifiers.intersects(M::ALT | M::SHIFT) => {
                self.input.insert(self.cursor, '\n');
                self.cursor += 1;
            }
            K::Enter => {
                self.cursor = 0;
                self.scroll = 0;
                let s = std::mem::take(&mut self.input);
                if !s.is_empty() {
                    self.history.push(s.clone());
                    self.index = self.history.len();
                }
                return Ok(Some(s));
            }
            K::Up | K::Down => {
                self.index = if k.code == K::Up {
                    self.index.saturating_sub(1)
                } else {
                    (self.index + 1).min(self.history.len())
                };
                self.input = self.history.get(self.index).cloned().unwrap_or_default();
                self.cursor = self.input.len();
            }
            K::Home => self.cursor = 0,
            K::End => self.cursor = self.input.len(),
            K::Left | K::Backspace if self.cursor > 0 => {
                self.cursor = self.input[..self.cursor]
                    .char_indices()
                    .next_back()
                    .map_or(0, |(i, _)| i);
                if k.code == K::Backspace {
                    self.input.remove(self.cursor);
                }
            }
            K::Right if self.cursor < self.input.len() => {
                self.cursor += self.input[self.cursor..]
                    .chars()
                    .next()
                    .map_or(0, char::len_utf8)
            }
            K::Delete if self.cursor < self.input.len() => {
                self.input.remove(self.cursor);
            }
            _ => {}
        }
        Ok(None)
    }
    pub fn input(&mut self, timeout: Duration) -> Result<Option<String>> {
        if self.term.is_none() {
            let mut s = String::new();
            if io::stdin().read_line(&mut s)? == 0 {
                return Ok(Some("/quit".into()));
            }
            return Ok(Some(s.trim_end().to_owned()));
        }
        self.draw()?;
        if event::poll(timeout)? {
            return self.key(event::read()?);
        }
        Ok(None)
    }
    pub fn wait_for_login(&mut self) -> Result<()> {
        let delay = Duration::from_millis(50);
        if self.term.is_none() {
            std::thread::sleep(delay);
        } else if event::poll(delay)? {
            match event::read()? {
                Event::Resize(..) => self.redraw()?,
                Event::Key(k)
                    if k.code == K::Esc
                        || (k.code == K::Char('c') && k.modifiers.contains(M::CONTROL)) =>
                {
                    bail!("login cancelled")
                }
                _ => {}
            }
        }
        Ok(())
    }
    pub fn tick(&mut self, wait: Duration) -> Result<()> {
        if self.term.is_none() {
            std::thread::sleep(wait);
            return Ok(());
        }
        if let Some(s) = self.input(wait)?
            && !s.is_empty()
        {
            if s.trim() == "/sessions" {
                if let Err(e) = self.browse() {
                    self.log(format!("Error  ·  {e:#}"));
                }
                return Ok(());
            }
            if s.trim_start().starts_with('/') {
                self.queued.push_back(s);
                self.log("  › Command queued until task ends");
                return Ok(());
            }
            self.pending.push_str(&s);
            self.pending.push('\n');
            self.log(format!("› {s}"));
        }
        Ok(())
    }
    pub fn approve_command(
        &mut self,
        cmd: &str,
        vars: &std::collections::BTreeMap<String, String>,
    ) -> Result<()> {
        if self.is_terminal() && self.autonomous {
            return Ok(());
        }
        if !self.is_terminal() {
            if !vars.is_empty() {
                self.log(format!("environment {vars:?}"));
            }
            return self.approve(&format!("Run in current directory (no sandbox)? {cmd:?}"));
        }
        let mut prompt = format!(
            "Would you like to run this command?\nEnvironment: local  ·  No sandbox\nDirectory: {:?}",
            std::env::current_dir()?
        );
        if !vars.is_empty() {
            prompt.push_str(&format!("\nVariables: {vars:?}"));
        }
        let mut command = String::new();
        for c in cmd.chars() {
            match c {
                '\'' | '"' | '\\' => command.push(c),
                _ => command.extend(c.escape_debug()),
            }
        }
        prompt.push_str(&format!("\n\n$ {command}"));
        self.ask(&prompt, "")
    }
    pub fn approve(&mut self, prompt: &str) -> Result<()> {
        self.ask(prompt, prompt.lines().next().unwrap_or(prompt))
    }
    fn ask(&mut self, prompt: &str, action: &str) -> Result<()> {
        self.stream.clear();
        if self.autonomous {
            self.log(format!("AUTO  ·  {prompt}"));
            return Ok(());
        }
        if self.is_terminal() {
            self.prompt = clean(prompt);
            self.decision = None;
            self.page = 0;
            self.dirty = true;
        } else {
            self.log(format!("{prompt} [y/N]"));
        }
        self.confirm = true;
        self.scroll = 0;
        let result = loop {
            match self.input(Duration::from_secs(60)) {
                Ok(None) => continue,
                other => break other,
            }
        };
        self.confirm = false;
        self.prompt.clear();
        self.dirty = true;
        let approved = result?.as_deref() == Some("y");
        if self.is_terminal() && !approved && action.is_empty() {
            self.log("  × Command declined");
        }
        if self.is_terminal() && !action.is_empty() {
            let decision = if approved { "Allowed" } else { "Declined" };
            self.log(format!("  {decision}  ·  {action}"));
        }
        if !approved {
            return Err(Declined.into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn approval_preserves_shell_metacharacters() {
        assert_eq!(style("Run `pwd`").to_string(), "Run `pwd`");
    }
    #[test]
    fn typing_unicode_and_resizing() {
        let mut ui = Ui::default();
        for c in "Привет".chars() {
            ui.key(Event::Key(event::KeyEvent::new(K::Char(c), M::NONE)))
                .unwrap();
        }
        let mut term = Terminal::new(ratatui::backend::TestBackend::new(54, 14)).unwrap();
        term.draw(|frame| ui.render(frame)).unwrap();
        assert!(format!("{:?}", term.backend().buffer()).contains("Привет"));
        assert_eq!(
            ui.key(Event::Key(event::KeyEvent::new(K::Enter, M::NONE)))
                .unwrap()
                .as_deref(),
            Some("Привет")
        );
    }
}

#[cfg(test)]
mod meter_tests {
    #[test]
    fn missing_usage_is_not_a_token_count() {
        assert_eq!(super::usage(&serde_json::Value::Null), "—");
        assert_eq!(super::usage(&serde_json::json!(0)), "0");
    }
}

#[cfg(test)]
mod presentation {
    use super::*;
    #[test]
    fn unified_diff_and_commands_have_distinct_colors() {
        assert_eq!(style("+updated").spans[0].style.fg, Some(WHITE));
        assert_eq!(style("-removed").spans[0].style.fg, Some(RED));
        assert_eq!(style("@@ -1 +1 @@").spans[0].style.fg, Some(ROSE));
    }
}

#[cfg(test)]
mod menu_tests {
    use super::*;
    fn press(ui: &mut Ui, key: K) -> Option<String> {
        ui.key(Event::Key(event::KeyEvent::new(key, M::NONE)))
            .unwrap()
    }
    #[test]
    fn live_matches_do_not_pollute_history() {
        let mut ui = Ui::default();
        for c in "/mo".chars() {
            press(&mut ui, K::Char(c));
        }
        let mut term = Terminal::new(ratatui::backend::TestBackend::new(54, 14)).unwrap();
        term.draw(|f| ui.render(f)).unwrap();
        let screen = format!("{:?}", term.backend().buffer());
        assert!(
            screen.contains("/model") && screen.contains("Switch model"),
            "{screen}"
        );
        press(&mut ui, K::Tab);
        assert_eq!(ui.input, "/model ");
        assert!(ui.lines.is_empty());
    }
    #[test]
    fn arrows_pick_command_and_history_works_after_submission() {
        let mut ui = Ui::default();
        press(&mut ui, K::Char('/'));
        press(&mut ui, K::Down);
        assert_eq!(press(&mut ui, K::Enter).as_deref(), Some("/status"));
        press(&mut ui, K::Up);
        assert_eq!(ui.input, "/status");
    }
}

#[test]
fn model_picker_prefers_exact_id_and_supports_arrow_selection() {
    let mut ui = Ui::default();
    ui.models = vec![
        ("alpha-mini".into(), "Mini".into()),
        ("alpha".into(), "Alpha".into()),
    ];
    let key = |key| Event::Key(event::KeyEvent::new(key, M::NONE));
    ui.pick_model();
    ui.key(Event::Paste("alpha".into())).unwrap();
    assert_eq!(
        ui.key(key(K::Enter)).unwrap().as_deref(),
        Some("/model alpha")
    );
    ui.pick_model();
    ui.key(key(K::Down)).unwrap();
    assert_eq!(
        ui.key(key(K::Enter)).unwrap().as_deref(),
        Some("/model alpha")
    );
}

#[test]
fn compact_session_meter_omits_empty_jobs_and_unknown_cache() {
    let mut ui = Ui::default();
    ui.set_usage(2, Some(12500), Some(95), None);
    let mut term = Terminal::new(ratatui::backend::TestBackend::new(72, 12)).unwrap();
    term.draw(|f| ui.render(f)).unwrap();
    let s = format!("{:?}", term.backend().buffer());
    assert!(!s.contains("READY"));
    let s = s.lines().find(|line| line.contains("12.5k")).unwrap();
    assert!(
        s.contains("12.5k")
            && s.contains("95")
            && s.contains("2 calls")
            && !s.contains("0 jobs")
            && !s.contains("cache"),
        "{s}"
    );
}

#[test]
fn conversation_uses_distinct_rows_and_whole_words() {
    let mut ui = Ui::default();
    ui.interactive = true;
    ui.log("› вопрос");
    ui.answer("привет работа");
    let mut term = Terminal::new(ratatui::backend::TestBackend::new(16, 18)).unwrap();
    term.draw(|f| ui.render(f)).unwrap();
    let buffer = term.backend().buffer();
    let row = (0..18).find(|&y| buffer[(2, y)].symbol() == "›").unwrap();
    assert_eq!(buffer[(13, row)].bg, Color::Rgb(43, 41, 43));
    let s = format!("{:?}", term.backend().buffer());
    assert!(
        s.contains("вопрос")
            && s.contains("• привет")
            && s.contains("работа")
            && !s.contains("Turncache"),
        "{s}"
    );
}

#[cfg(test)]
mod approval_tests {
    use super::*;
    fn press(ui: &mut Ui, key: K) -> Option<String> {
        ui.key(Event::Key(event::KeyEvent::new(key, M::NONE)))
            .unwrap()
    }
    #[test]
    fn approval_waits_for_explicit_choice_and_preserves_draft() {
        let mut ui = Ui::default();
        ui.input = "draft".into();
        ui.cursor = 5;
        ui.confirm = true;
        for key in [K::Enter, K::Char('x'), K::Down, K::Up] {
            assert_eq!(press(&mut ui, key), None, "{key:?}");
        }
        assert_eq!(press(&mut ui, K::Enter).as_deref(), Some("y"));
        assert_eq!(ui.input, "draft");
        assert_eq!(ui.cursor, 5);
    }
    #[test]
    fn paste_and_modified_keys_cannot_approve() {
        let mut ui = Ui::default();
        ui.confirm = true;
        assert_eq!(ui.key(Event::Paste("y\n".into())).unwrap(), None);
        assert_eq!(
            ui.key(Event::Key(event::KeyEvent::new(K::Char('y'), M::CONTROL)))
                .unwrap(),
            None
        );
        assert_eq!(press(&mut ui, K::Enter), None);
        assert_eq!(press(&mut ui, K::Esc).as_deref(), Some("n"));
    }
    #[test]
    fn long_paste_keeps_the_last_line() {
        let mut ui = Ui::default();
        let text = "строка\n".repeat(900) + "конец";
        ui.key(Event::Paste(text.clone())).unwrap();
        assert_eq!(press(&mut ui, K::Enter), Some(text));
    }
}

#[test]
fn approval_has_scrollable_details_and_fixed_actions() {
    let mut ui = Ui::default();
    ui.confirm = true;
    ui.prompt = "Run command?  ·  No sandbox\n".to_string() + &"first ".repeat(120) + "LAST";
    let mut term = Terminal::new(ratatui::backend::TestBackend::new(54, 14)).unwrap();
    term.draw(|f| ui.render(f)).unwrap();
    let screen = format!("{:?}", term.backend().buffer());
    for text in [
        "Run command?",
        "No sandbox",
        "first",
        "Allow once",
        "Decline",
        "PgDn",
    ] {
        assert!(screen.contains(text), "{screen}");
    }
    assert!(!screen.contains("LAST"));
    for _ in 0..15 {
        ui.key(Event::Key(event::KeyEvent::new(K::PageDown, M::NONE)))
            .unwrap();
    }
    term.draw(|f| ui.render(f)).unwrap();
    let screen = format!("{:?}", term.backend().buffer());
    assert!(
        screen.contains("LAST") && screen.contains("Allow once"),
        "{screen}"
    );
}

#[test]
fn steering_text_does_not_authorize_an_action() {
    let mut ui = Ui::default();
    ui.confirm = true;
    for key in [K::Up, K::Char('y'), K::Char('e'), K::Char('s'), K::Enter] {
        assert_eq!(
            ui.key(Event::Key(event::KeyEvent::new(key, M::NONE)))
                .unwrap(),
            None
        );
    }
}

#[test]
fn command_review_shows_context_and_numbered_actions() {
    let mut ui = Ui::default();
    ui.confirm = true;
    ui.prompt="Would you like to run this command?\nEnvironment: local  ·  No sandbox\nDirectory: project\n\n$ cargo test --locked".into();
    let mut term = Terminal::new(ratatui::backend::TestBackend::new(78, 22)).unwrap();
    let key = |key| Event::Key(event::KeyEvent::new(key, M::NONE));
    assert_eq!(ui.key(key(K::Down)).unwrap(), None);
    term.draw(|f| ui.render(f)).unwrap();
    let b = term.backend().buffer();
    let screen = format!("{b:?}");
    for label in [
        "Environment: local",
        "$ cargo test --locked",
        "1. Allow once",
        "2. Decline",
    ] {
        assert!(screen.contains(label), "{screen}");
    }
    let y = (0..22).find(|&y| b[(2, y)].symbol() == "$").unwrap();
    assert_eq!(b[(2, y)].bg, Color::Rgb(36, 35, 37));
    assert_ne!(b[(4, y)].fg, b[(15, y)].fg);
    assert_eq!(ui.key(key(K::Enter)).unwrap().as_deref(), Some("n"));
}

#[test]
fn busy_menu_and_clear_shortcut() {
    let mut ui = Ui::default();
    ui.busy = true;
    ui.key(Event::Paste("/mo".into())).unwrap();
    assert!(ui.choices().iter().any(|c| c.0 == "/model"));
    ui.key(Event::Key(event::KeyEvent::new(K::Char('u'), M::CONTROL)))
        .unwrap();
    assert!(ui.input.is_empty() && ui.cursor == 0 && ui.busy);
}

#[test]
fn terminal_hides_protocol_and_renders_markdown() {
    let mut ui = Ui::default();
    ui.interactive = true;
    ui.busy = true;
    ui.stream = "note private scratch\nbatch\ncat secret_file".into();
    let mut term = Terminal::new(ratatui::backend::TestBackend::new(72, 20)).unwrap();
    term.draw(|f| ui.render(f)).unwrap();
    let s = format!("{:?}", term.backend().buffer());
    assert!(!s.contains("private scratch") && !s.contains("secret_file") && !s.contains("WORKING"));
    ui.stream = "answer # Итог\n\n**Готово** и `code`\n\n```rs\nlet a = 1;\n```".into();
    term.draw(|f| ui.render(f)).unwrap();
    let s = format!("{:?}", term.backend().buffer());
    assert!(s.contains("Итог") && s.contains("Готово") && s.contains("let a = 1;"));
    for marker in ["answer #", "**", "`code`", "```"] {
        assert!(!s.contains(marker), "{marker}");
    }
}

#[test]
fn digit_decides_immediately() {
    let mut ui = Ui::default();
    ui.confirm = true;
    for (c, result) in [('1', "y"), ('2', "n")] {
        assert_eq!(
            ui.key(Event::Key(event::KeyEvent::new(K::Char(c), M::NONE)))
                .unwrap()
                .as_deref(),
            Some(result)
        );
    }
}

#[test]
fn busy_slash_commands_stay_local() {
    let mut ui = Ui::default();
    ui.busy = true;
    ui.key(Event::Paste("/mo".into())).unwrap();
    ui.key(Event::Key(event::KeyEvent::new(K::Enter, M::NONE)))
        .unwrap();
    assert_eq!(ui.input, "/model ");
    assert!(ui.pending.is_empty());
}

#[test]
fn select_all_replaces_the_whole_draft() {
    let mut ui = Ui::default();
    for code in [K::Char('я'), K::Backspace, K::Delete] {
        ui.key(Event::Paste("large\nтекст".repeat(90))).unwrap();
        ui.key(Event::Key(event::KeyEvent::new(K::Char('a'), M::CONTROL)))
            .unwrap();
        ui.key(Event::Key(event::KeyEvent::new(code, M::NONE)))
            .unwrap();
        assert_eq!(ui.input, if code == K::Char('я') { "я" } else { "" });
    }
}

#[test]
fn long_activity_is_one_line() {
    let mut ui = Ui::default();
    ui.interactive = true;
    ui.log(format!(
        "  ✓ r20  ·  15 ms  ·  python3 {}",
        "X".repeat(1024)
    ));
    let mut term = Terminal::new(ratatui::backend::TestBackend::new(54, 14)).unwrap();
    term.draw(|f| ui.render(f)).unwrap();
    let screen = format!("{:?}", term.backend().buffer());
    assert!(screen.contains("r20") && screen.contains("python3") && screen.contains('…'));
    assert_eq!(screen.lines().filter(|l| l.contains("XXX")).count(), 1);
}

#[test]
fn number_in_a_draft_requires_explicit_review() {
    let mut ui = Ui::default();
    ui.key(Event::Paste("version ".into())).unwrap();
    ui.confirm = true;
    let key = |key| Event::Key(event::KeyEvent::new(key, M::NONE));
    assert_eq!(ui.key(key(K::Char('1'))).unwrap(), None);
    assert_eq!(ui.key(key(K::Up)).unwrap(), None);
    assert_eq!(ui.key(key(K::Enter)).unwrap().as_deref(), Some("y"));
}

#[test]
fn session_picker_completes_the_selected_name() {
    let mut ui = Ui::default();
    ui.sessions = vec!["auto-123".into(), "demo".into()];
    ui.key(Event::Paste("/resume au".into())).unwrap();
    let enter = Event::Key(event::KeyEvent::new(K::Enter, M::NONE));
    assert_eq!(ui.key(enter).unwrap().as_deref(), Some("/resume auto-123"));
}

#[test]
fn sidebar_groups_recent_chats_resizes_and_keeps_draft() {
    use crate::saved::Chat;
    let mut ui = Ui::default();
    ui.key(Event::Paste("draft".into())).unwrap();
    let chats = [
        ("alpha", "old", "Older chat", 120),
        ("beta", "mid", "Another chat", 60),
        ("alpha", "new", "Свежий чат", 5),
    ]
    .map(|(dir, id, title, age)| Chat {
        project: dir.into(),
        name: id.into(),
        title: title.into(),
        modified: std::time::SystemTime::now() - Duration::from_secs(age),
    });
    ui.sidebar.open(chats.to_vec());
    let mut term = Terminal::new(ratatui::backend::TestBackend::new(104, 24)).unwrap();
    let key = |key| Event::Key(event::KeyEvent::new(key, M::NONE));
    term.draw(|f| ui.render(f)).unwrap();
    let screen = format!("{:?}", term.backend().buffer());
    assert!(screen.find("Свежий чат").unwrap() < screen.find("Older chat").unwrap());
    assert!(screen.find("Older chat").unwrap() < screen.find("Another chat").unwrap());
    let before = ui.sidebar.width;
    ui.key(key(K::Char('+'))).unwrap();
    assert!(ui.sidebar.width > before);
    ui.key(key(K::Char(' '))).unwrap();
    term.draw(|f| ui.render(f)).unwrap();
    let screen = format!("{:?}", term.backend().buffer());
    assert!(!screen.contains("Older chat") && screen.contains("Another chat"));
    ui.key(key(K::Right)).unwrap();
    assert!(!ui.sidebar.visible);
    assert_eq!(ui.input, "draft");
    ui.key(key(K::Left)).unwrap();
    assert_eq!(ui.cursor, 4);
    ui.key(key(K::Home)).unwrap();
    assert_eq!(ui.key(key(K::Left)).unwrap().as_deref(), Some("/sessions"));
    ui.sidebar.open(chats.to_vec());
    let result = ui.key(key(K::Enter)).unwrap();
    assert_eq!(result.as_deref(), Some("/resume new"));
}

#[test]
fn switching_sessions_never_reuses_project_input() {
    let mut ui = Ui::default();
    let key = |key| Event::Key(event::KeyEvent::new(key, M::NONE));
    ui.key(Event::Paste("/exec pwd".into())).unwrap();
    ui.key(key(K::Enter)).unwrap();
    ui.key(Event::Paste("draft".into())).unwrap();
    ui.reset_editor();
    assert!(ui.input.is_empty());
    ui.key(key(K::Up)).unwrap();
    assert!(ui.input.is_empty());
}
