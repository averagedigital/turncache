mod snapshots;
use anyhow::{Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
pub use snapshots::{Display, range};
use std::collections::VecDeque;
use std::{collections::BTreeMap, num::NonZeroU32};
use tempfile::TempDir;

const PAGE: usize = 8;
const WORKING_BYTES: usize = 4096;

#[derive(Default)]
struct WorkingSet {
    recent: VecDeque<String>,
    hot: VecDeque<(u64, Value, usize)>,
}

impl WorkingSet {
    fn observe(&mut self, turn: u64, output: Value) -> Result<()> {
        let Some(text) = output["text"].as_str() else {
            return Ok(());
        };
        if text.is_empty() || text.len() > WORKING_BYTES {
            return Ok(());
        }
        if let Some(i) = self.recent.iter().position(|s| s == text) {
            self.recent.remove(i);
            self.recent.push_back(text.into());
            self.hot.retain(|(_, v, _)| v["text"] != text);
            let cost = serde_json::to_vec(&output)?.len() + 1;
            if cost < WORKING_BYTES {
                self.hot.push_back((turn + 3, output, cost));
                while self.hot.iter().map(|x| x.2).sum::<usize>() >= WORKING_BYTES {
                    self.hot.pop_front();
                }
            }
        } else {
            if self.recent.len() == 32 {
                self.recent.pop_front();
            }
            self.recent.push_back(text.into());
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Pin {
    note: Option<String>,
    source: Option<String>,
    ttl: Option<NonZeroU32>,
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct Changes {
    remember: Vec<Pin>,
    forget: Vec<String>,
    recall: Option<String>,
}

#[derive(serde::Serialize, Deserialize)]
struct Memory {
    text: String,
    source: Option<String>,
    end: Option<u64>,
}

pub struct Session {
    pub jobs: BTreeMap<String, Value>,
    pub variables: BTreeMap<String, String>,
    task: String,
    store: TempDir,
    working: WorkingSet,
    records: Vec<Value>,
    offsets: Vec<Vec<u64>>,
    turn_start: usize,
    full: bool,
    visible: Vec<Value>,
    pins: BTreeMap<String, Memory>,
    serial: u64,
    turn: u64,
}

impl Session {
    pub fn new(task: &str, full: bool) -> Result<Self> {
        ensure!(!task.trim().is_empty(), "empty task");
        Ok(Self {
            jobs: BTreeMap::new(),
            variables: BTreeMap::new(),
            task: task.into(),
            store: tempfile::tempdir()?,
            working: WorkingSet::default(),
            records: vec![],
            offsets: vec![],
            turn_start: 0,
            full,
            visible: vec![],
            pins: BTreeMap::new(),
            serial: 0,
            turn: 0,
        })
    }

    pub fn output(&mut self, text: &str, status: i32) -> Result<()> {
        self.record("", text, status)
    }

    pub fn advance(&mut self, changes: Value) -> Result<()> {
        self.change(changes, true)
    }
    pub fn change(&mut self, changes: Value, model_call: bool) -> Result<()> {
        let next = self.turn + u64::from(model_call);
        let Changes {
            remember,
            forget,
            recall,
        } = serde_json::from_value(changes)?;
        let mut additions = vec![];
        for pin in remember {
            let text = match (pin.source.as_deref(), pin.note) {
                (Some(r), None) => self.read(r)?,
                (None, Some(note)) if !note.trim().is_empty() => note,
                _ => bail!("remember needs exactly one source or nonempty note"),
            };
            additions.push(Memory {
                text,
                source: pin.source,
                end: pin.ttl.map(|n| next + u64::from(n.get())),
            });
        }
        let recalled = recall
            .map(|r| self.read(&r).map(|text| json!({"source":r,"text":text})))
            .transpose()?;
        for key in &forget {
            ensure!(self.pins.contains_key(key), "unknown memory {key}");
        }
        self.turn = next;
        self.pins
            .retain(|id, pin| !forget.contains(id) && pin.end.is_none_or(|t| t > self.turn));
        for pin in additions {
            self.serial += 1;
            self.pins.insert(format!("m{}", self.serial), pin);
        }
        if model_call && !self.full {
            self.turn_start = self.records.len();
            self.working.hot.retain(|(end, _, _)| *end > next);
            for output in std::mem::take(&mut self.visible) {
                if let Some(source) = output["source"].as_str() {
                    let id = source.split(':').next().unwrap_or_default();
                    let delta = self
                        .number(id)
                        .is_ok_and(|n| self.records[n - 1].get("delta_from").is_some());
                    if !delta {
                        self.working.observe(next, output)?;
                    }
                }
            }
        }
        for pin in self.pins.values() {
            self.working.hot.retain(|(_, v, _)| {
                fn base(source: &str) -> &str {
                    source.split(':').next().unwrap_or_default()
                }
                v["text"] != pin.text
                    && v["source"].as_str().map(base) != pin.source.as_deref().map(base)
            });
            self.working.recent.retain(|text| text != &pin.text);
        }
        self.visible.extend(recalled);
        Ok(())
    }

    pub fn memory(&self) -> Vec<Value> {
        self.pins.iter().map(|(id,pin)|json!({"id":id,"text":pin.text,"source":pin.source,"remaining":pin.end.map(|e|e.saturating_sub(self.turn))})).collect()
    }
    pub fn event(&mut self, data: Value) {
        self.visible.push(data);
    }
    pub fn latest(&self) -> &str {
        self.visible
            .last()
            .and_then(|v| v["text"].as_str())
            .unwrap_or_default()
    }
    pub fn records(&self) -> &[Value] {
        &self.records
    }
    pub fn follow_up(&mut self, task: &str) {
        self.task.push_str("\nUser: ");
        self.task.push_str(task);
    }
    pub fn answered(&mut self, answer: &str) {
        self.working = WorkingSet::default();
        self.turn += 1;
        self.pins.retain(|_, p| p.end.is_none_or(|t| t > self.turn));
        self.task.push_str("\nAssistant: ");
        self.task.push_str(answer);
        if !self.full {
            self.visible.clear();
        }
    }
    pub fn save(&self, dir: &std::path::Path) -> Result<()> {
        ensure!(self.jobs.is_empty(), "wait for jobs before saving");
        for i in 1..=self.records.len() {
            std::fs::copy(self.path(i)?, dir.join(format!("r{i}")))?;
        }
        self.write_state(std::fs::File::create(dir.join("session.json"))?)
    }
    pub fn write_state(&self, writer: impl std::io::Write) -> Result<()> {
        serde_json::to_writer(
            writer,
            &(
                &self.task,
                &self.records,
                &self.variables,
                &self.pins,
                self.serial,
                self.turn,
                &self.visible,
                self.full,
            ),
        )?;
        Ok(())
    }
    pub fn restore(dir: &std::path::Path) -> Result<Self> {
        Self::read_state(dir, std::fs::File::open(dir.join("session.json"))?)
    }
    pub fn read_state(dir: &std::path::Path, reader: impl std::io::Read) -> Result<Self> {
        let mut s = Self::new("restore", false)?;
        (
            s.task,
            s.records,
            s.variables,
            s.pins,
            s.serial,
            s.turn,
            s.visible,
            s.full,
        ) = serde_json::from_reader(reader)?;
        for (i, record) in s.records.iter().enumerate() {
            let id = format!("r{}", i + 1);
            ensure!(record["id"] == id, "invalid snapshot catalog");
            let path = s.store.path().join(&id);
            std::fs::copy(dir.join(&id), &path)?;
            s.offsets.push(snapshots::index(&path)?.1);
        }
        Ok(s)
    }
    pub fn full(&self) -> bool {
        self.full
    }
    pub fn catalog_page(&self, id: &str) -> Result<&[Value]> {
        let start = (self.number(id)? - 1) / PAGE * PAGE;
        Ok(&self.records[start..(start + PAGE).min(self.records.len())])
    }
    pub fn prompt(&self) -> Result<String> {
        #[derive(serde::Serialize)]
        struct Prompt<'a> {
            task: &'a str,
            memory: Vec<Value>,
            catalog: &'a [Value],
            #[serde(skip_serializing_if = "Option::is_none")]
            archived: Option<usize>,
            #[serde(skip_serializing_if = "Vec::is_empty")]
            working: Vec<&'a Value>,
            #[serde(skip_serializing_if = "Vec::is_empty")]
            archived_errors: Vec<Value>,
            #[serde(skip_serializing_if = "Option::is_none")]
            turn: Option<u64>,
            #[serde(skip_serializing_if = "BTreeMap::is_empty")]
            jobs: &'a BTreeMap<String, Value>,
            #[serde(skip_serializing_if = "Vec::is_empty")]
            variables: Vec<&'a String>,
            outputs: &'a [Value],
        }
        let memory = self
            .pins
            .iter()
            .map(|(id, p)| json!({"id":id,"text":p.text,"source":p.source,"expires_at":p.end}))
            .collect();
        // Keep one full page and the growing page so the front shifts only every PAGE results.
        let start = if self.full {
            0
        } else {
            (self.records.len().saturating_sub(PAGE + 1) / PAGE) * PAGE
        };
        let archived_errors = self.records[self.turn_start.min(start)..start]
            .iter()
            .filter(|r| r["exit"] != 0 || r.get("display_error").is_some())
            .map(|r| json!({"id":r["id"],"exit":r["exit"],"display_error":r["display_error"]}))
            .collect();
        let working = self
            .working
            .hot
            .iter()
            .map(|(_, v, _)| v)
            .filter(|v| !self.visible.iter().any(|o| o["text"] == v["text"]))
            .collect();
        Ok(serde_json::to_string(&Prompt {
            task: &self.task,
            catalog: &self.records[start..],
            archived: (start > 0).then_some(start),
            archived_errors,
            turn: self
                .pins
                .values()
                .any(|p| p.end.is_some())
                .then_some(self.turn),
            working,
            memory,
            jobs: &self.jobs,
            variables: self.variables.keys().collect(),
            outputs: &self.visible,
        })?)
    }
}
