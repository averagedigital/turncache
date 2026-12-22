use super::*;
use crate::saved::Chat;
use std::collections::HashSet;
use std::path::PathBuf;
use std::time::SystemTime;

#[derive(Default)]
pub(crate) struct Sidebar {
    pub(super) visible: bool,
    pub(super) width: u16,
    chats: Vec<Chat>,
    collapsed: HashSet<PathBuf>,
    pos: usize,
}

impl Sidebar {
    pub(crate) fn open(&mut self, mut chats: Vec<Chat>) {
        chats.sort_by_key(|chat| std::cmp::Reverse(chat.modified));
        let mut order = std::collections::HashMap::new();
        for chat in &chats {
            let next = order.len();
            order.entry(chat.project.clone()).or_insert(next);
        }
        chats.sort_by_key(|chat| order[&chat.project]);
        self.chats = chats;
        self.pos = 0;
        self.collapsed.clear();
        if self.width == 0 {
            self.width = 34;
        }
        self.visible = true;
    }
    fn first(&self, i: usize) -> bool {
        i == 0 || self.chats[i - 1].project != self.chats[i].project
    }
    fn shown(&self, i: usize) -> bool {
        self.first(i) || !self.collapsed.contains(&self.chats[i].project)
    }
    pub(super) fn key(&mut self, k: K) -> Option<String> {
        match k {
            K::Right | K::Esc => self.visible = false,
            K::Char('+' | '=') => self.width = (self.width + 4).min(76),
            K::Char('-') => self.width = self.width.saturating_sub(4).max(22),
            K::Up => {
                if let Some(i) = (0..self.pos).rev().find(|&i| self.shown(i)) {
                    self.pos = i;
                }
            }
            K::Down => {
                if let Some(i) = (self.pos + 1..self.chats.len()).find(|&i| self.shown(i)) {
                    self.pos = i;
                }
            }
            K::Enter | K::Char(' ') => {
                let chat = self.chats.get(self.pos)?;
                if !self.collapsed.remove(&chat.project) {
                    if k == K::Enter {
                        self.visible = false;
                        return Some(format!("/resume {}", chat.name));
                    }
                    self.collapsed.insert(chat.project.clone());
                    while !self.first(self.pos) {
                        self.pos -= 1;
                    }
                }
            }
            _ => {}
        }
        None
    }
    pub(super) fn render(&self, f: &mut Frame) -> Rect {
        let area = f.area();
        let width = if area.width < 66 {
            area.width
        } else {
            self.width.min(area.width - 40)
        };
        let [panel, chat] = Layout::horizontal([C::Length(width), C::Min(0)]).areas(area);
        let [header, body, hints] =
            Layout::vertical([C::Length(2), C::Min(1), C::Length(2)]).areas(panel);
        f.render_widget(
            Block::default()
                .bg(PANEL)
                .borders(Borders::RIGHT)
                .border_style(Color::DarkGray),
            panel,
        );
        f.render_widget(
            Paragraph::new(Line::from(vec![
                "  ◆  Chats  ".bold().fg(WHITE),
                self.chats.len().to_string().fg(ROSE),
            ])),
            header,
        );
        let mut rows = Vec::new();
        let mut selected = 0;
        let now = SystemTime::now();
        for (i, c) in self.chats.iter().enumerate() {
            let closed = self.collapsed.contains(&c.project);
            if self.first(i) {
                let count = self.chats[i..]
                    .iter()
                    .take_while(|x| x.project == c.project)
                    .count();
                let project = c
                    .project
                    .file_name()
                    .unwrap_or(c.project.as_os_str())
                    .to_string_lossy();
                let marker = if closed { "▸" } else { "▾" };
                rows.push(
                    Line::from(format!(" {marker} {}  {count}", clean(&project)))
                        .fg(if closed && i == self.pos { RED } else { FADE })
                        .bold(),
                );
            }
            if !closed {
                let t = now.duration_since(c.modified).unwrap_or_default().as_secs();
                let age = match t {
                    0..60 => "now".to_owned(),
                    60..3600 => format!("{}m", t / 60),
                    3600..86400 => format!("{}h", t / 3600),
                    _ => format!("{}d", t / 86400),
                };
                let active = i == self.pos;
                let title = activity(&c.title, usize::from(width).saturating_sub(age.len() + 6))
                    .to_string();
                let mut row = Line::from(vec![
                    if active {
                        " › ".fg(RED)
                    } else {
                        "   ".into()
                    },
                    title.fg(WHITE),
                ]);
                row.spans.push(
                    " ".repeat((width as usize).saturating_sub(row.width() + age.len() + 2))
                        .into(),
                );
                row.spans.push(age.fg(if active { ROSE } else { FADE }));
                rows.push(if active { row.bg(SELECTED) } else { row });
            }
            if i == self.pos {
                selected = rows.len() - 1;
            }
        }
        if rows.is_empty() {
            rows.push(Line::from("  No saved chats").fg(FADE));
        }
        let start = (selected + 1).saturating_sub(body.height as usize);
        f.render_widget(
            Paragraph::new(rows.into_iter().skip(start).collect::<Vec<_>>())
                .block(Block::default().padding(ratatui::widgets::Padding::right(1))),
            body,
        );
        f.render_widget(
            Paragraph::new(" ↑↓ pick   ↵ open\n → close   ± size   Space fold").fg(FADE),
            hints,
        );
        chat
    }
}
