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

pub const COMMANDS: &str = "/workflows /model /endpoint /exec /jobs /stop /logs /memory /history /save /sessions /resume /new /help /quit";
const MINT: Color = Color::Rgb(76, 216, 176);
const FADE: Color = Color::Rgb(139, 151, 171);
const SKY: Color = Color::Rgb(119, 187, 255);
const GOLD: Color = Color::Rgb(247, 188, 104);
const RED: Color = Color::Rgb(247, 119, 124);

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

fn style(line: &str) -> Line<'_> {
    if let Some((id, details)) = line.split_once("  ·  exit ") {
        let status = if details.starts_with("0 ") { MINT } else { RED };
        return Line::from(vec![
            id.bold().fg(status),
            "  ·  exit ".fg(FADE),
            details.fg(status),
        ]);
    }
    let color = if line.starts_with('+') {
        MINT
    } else if line.starts_with('-') || line.starts_with("Error") {
        RED
    } else if line.starts_with("›") || line.starts_with("◆") || line.starts_with("@@") {
        SKY
    } else if line.starts_with("Run ") || line.starts_with("Replace ") || line.starts_with("Read ")
    {
        GOLD
    } else if line.starts_with('#') {
        return Line::from(line.bold().fg(MINT));
    } else if line.starts_with("  │") || line.starts_with("  ╰") {
        SKY
    } else if line.contains(" · ") {
        FADE
    } else {
        Color::Reset
    };
    Line::from(
        line.split_inclusive('`')
            .enumerate()
            .map(|(i, s)| if i % 2 == 1 { s.fg(MINT) } else { s.fg(color) })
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
    pub stream: String,
    pub pending: String,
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
    pub fn answer(&mut self, text: &str) {
        self.stream.clear();
        if self.interactive {
            self.log(format!("◆ Turncache\n{text}\n"))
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
    fn render(&self, f: &mut Frame) {
        let w = usize::from(f.area().width.saturating_sub(4)).max(1);
        let input = wrapped(&self.input, w);
        let rows = input.len().clamp(1, 5);
        let [head, body, bar, edit, foot] = Layout::vertical([
            C::Length(2),
            C::Min(1),
            C::Length(1),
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
                " ◈  turncache  ".bold().fg(MINT),
                clean(&self.model).fg(SKY),
                if self.autonomous {
                    "   AUTO".bold().fg(GOLD)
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
        for s in self.lines.iter().chain(std::iter::once(&live)).rev() {
            if lines.len() >= count + self.scroll {
                break;
            }
            for line in s.rsplit('\n') {
                if lines.len() >= count + self.scroll {
                    break;
                }
                lines.extend(wrapped(&line.replace('\t', "    "), w).into_iter().rev());
            }
        }
        let offset = self.scroll.min(lines.len().saturating_sub(count));
        let visible = lines
            .iter()
            .skip(offset)
            .take(count)
            .rev()
            .map(|s| style(s))
            .collect::<Vec<_>>();
        f.render_widget(
            Paragraph::new(visible)
                .block(Block::default().padding(ratatui::widgets::Padding::horizontal(2))),
            body,
        );
        let (label, tint) = if self.confirm {
            ("APPROVE  y / N", GOLD)
        } else if self.busy {
            ("WORKING", SKY)
        } else {
            ("READY", MINT)
        };
        f.render_widget(
            Paragraph::new(Line::from(vec![
                format!("  ● {label}   ").bold().fg(tint),
                self.meter.as_str().fg(FADE),
            ])),
            bar,
        );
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
                        " › ".bold().fg(tint)
                    } else {
                        "   ".into()
                    },
                    l.as_str().into(),
                ])
            })
            .collect::<Vec<_>>();
        if self.input.is_empty() && !self.confirm {
            editor = vec![Line::from(vec![
                " › ".bold().fg(tint),
                "Ask a question or type /help".fg(FADE),
            ])];
        }
        f.render_widget(
            Paragraph::new(editor).block(
                Block::default()
                    .borders(Borders::TOP | Borders::BOTTOM)
                    .border_style(tint),
            ),
            edit,
        );
        let help = if self.confirm {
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
            K::Tab => {
                let matches = COMMANDS
                    .split_whitespace()
                    .filter(|s| s.starts_with(&self.input))
                    .collect::<Vec<_>>();
                if let [s] = matches.as_slice() {
                    self.input = format!("{s} ");
                    self.cursor = self.input.len();
                } else if !matches.is_empty() {
                    self.log(matches.join("  "));
                }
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
        assert_eq!(style("+updated").spans[0].style.fg, Some(MINT));
        assert_eq!(style("-removed").spans[0].style.fg, Some(RED));
        assert_eq!(style("@@ -1 +1 @@").spans[0].style.fg, Some(SKY));
    }
}
