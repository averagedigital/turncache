use anyhow::{Result, bail, ensure};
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

fn style(line: &str) -> Line<'_> {
    if let Some((id, details)) = line.split_once("  ·  exit ") {
        let status = if details.starts_with("0 ") {
            WHITE
        } else {
            RED
        };
        return Line::from(vec![
            id.bold().fg(status),
            "  ·  exit ".fg(FADE),
            details.fg(status),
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
        return Line::from(line.bold().fg(WHITE));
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
            .map(|(i, s)| if i % 2 == 1 { s.fg(WHITE) } else { s.fg(color) })
            .collect::<Vec<_>>(),
    )
}

#[derive(Default)]
pub struct Ui {
    term: Option<DefaultTerminal>,
    pub interactive: bool,
    pub autonomous: bool,
    pub lines: Vec<String>,
    pub model: String,
    pub meter: String,
    pub usage_line: Line<'static>,
    pub stream: String,
    pub pending: String,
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
    pub confirm: bool,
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
    pub fn pick_model(&mut self) {
        self.input = "/model ".into();
        self.cursor = self.input.len();
        self.choice = 0;
        self.dirty = true;
    }
    fn choices(&self) -> Vec<(&str, &str)> {
        if self.busy || self.confirm || !self.input.starts_with('/') {
            return Vec::new();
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
    fn render(&self, f: &mut Frame) {
        let w = usize::from(f.area().width.saturating_sub(4)).max(1);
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
            C::Length(1),
            C::Length(size as u16),
            C::Length(rows as u16 + 2),
            C::Length(1),
        ])
        .areas(f.area());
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
        let live = clean(&self.stream);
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
            let user = s.starts_with("› ");
            if user || s.starts_with("• ") || (streaming && !live.is_empty()) {
                let text = s
                    .strip_prefix("› ")
                    .or_else(|| s.strip_prefix("• "))
                    .unwrap_or(s);
                let mut rows =
                    message_rows(&text.replace('\t', "    "), w.saturating_sub(2).max(1));
                if user {
                    rows.insert(0, String::new());
                    rows.push(String::new());
                }
                for (i, row) in rows.into_iter().enumerate().rev() {
                    let prefix = match (user, i) {
                        (true, 1) => "› ",
                        (false, 0) => "• ",
                        _ => "  ",
                    };
                    lines.push((format!("{prefix}{row}"), Some(user)));
                }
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
                        .map(|row| (row, None)),
                );
            }
        }
        let offset = self.scroll.min(lines.len().saturating_sub(count));
        let visible = lines
            .iter()
            .skip(offset)
            .take(count)
            .rev()
            .map(|(s, role)| match role {
                None => style(s),
                Some(user) => {
                    let split = s.chars().next().map_or(0, char::len_utf8);
                    let mut row = Line::from(vec![
                        s[..split].fg(if *user { RED } else { FADE }).bold(),
                        s[split..].fg(WHITE),
                    ]);
                    if *user {
                        row.spans
                            .push(" ".repeat(w.saturating_sub(row.width())).into());
                        row.bg(Color::Rgb(43, 41, 43))
                    } else {
                        row
                    }
                }
            })
            .collect::<Vec<_>>();
        f.render_widget(
            Paragraph::new(visible)
                .block(Block::default().padding(ratatui::widgets::Padding::horizontal(2))),
            body,
        );
        let (label, tint) = if self.confirm {
            ("APPROVE  y / N", RED)
        } else if self.busy {
            ("WORKING", ROSE)
        } else {
            ("READY", WHITE)
        };
        f.render_widget(
            Paragraph::new(Line::from(
                vec![format!("  ● {label}   ").bold().fg(tint)]
                    .into_iter()
                    .chain(self.usage_line.spans.iter().cloned())
                    .collect::<Vec<_>>(),
            )),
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
                    let row = Line::from(vec![
                        marker.fg(RED).bold(),
                        format!("{name:width$}  ").fg(WHITE).bold(),
                        hint.fg(if active { WHITE } else { FADE }),
                    ]);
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
                    l.as_str().fg(WHITE),
                ])
            })
            .collect::<Vec<_>>();
        if self.input.is_empty() && !self.confirm {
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
        } else if self.confirm {
            "  y approve    n decline    PgUp review"
        } else if self.busy {
            "  Esc stop    Enter steer    PgUp scroll"
        } else {
            "  / commands    Tab complete    Alt+Enter newline    Ctrl+P sessions    Esc clear"
        };
        f.render_widget(Paragraph::new(help.fg(FADE)), foot);
        if !self.confirm && edit.height >= 3 && edit.width > 4 {
            let col = prefix
                .last()
                .map(|s| unicode_width::UnicodeWidthStr::width(s.as_str()))
                .unwrap_or(0);
            f.set_cursor_position((3 + col as u16, edit.y + (prefix.len() - start) as u16));
        }
    }
    fn key(&mut self, e: Event) -> Result<Option<String>> {
        self.dirty = true;
        if let Event::Paste(text) = e {
            self.choice = 0;
            if !self.confirm {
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
                        let needs_arg =
                            matches!(name, "/exec" | "/logs" | "/stop" | "/save" | "/resume");
                        self.input = if name.starts_with('/') {
                            name.to_string()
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
                if self.busy || self.confirm {
                    bail!("cancelled")
                }
                return Ok(Some("/quit".into()));
            }
            _ if self.confirm => {
                return Ok(Some(if k.code == K::Char('y') { "y" } else { "n" }.into()));
            }
            K::Esc if self.busy => bail!("cancelled"),
            K::Esc => {
                self.input.clear();
                self.cursor = 0;
                self.scroll = 0;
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
            self.pending.push_str(&s);
            self.pending.push('\n');
            self.log("› instruction queued");
        }
        Ok(())
    }
    pub fn approve(&mut self, prompt: &str) -> Result<()> {
        self.stream.clear();
        if self.autonomous {
            self.log(format!("AUTO  ·  {prompt}"));
            return Ok(());
        }
        self.log(format!("{prompt} [y/N]"));
        self.confirm = true;
        self.scroll = 0;
        let result = loop {
            match self.input(Duration::from_secs(60)) {
                Ok(None) => continue,
                other => break other,
            }
        };
        self.confirm = false;
        self.dirty = true;
        ensure!(result?.as_deref() == Some("y"), "command declined");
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
    let s = s.lines().find(|line| line.contains("READY")).unwrap();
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
