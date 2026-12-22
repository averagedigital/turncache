mod snapshots;
use anyhow::{Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
pub use snapshots::{Display, range};
use std::{collections::BTreeMap, num::NonZeroU32};
use tempfile::TempDir;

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
    records: Vec<Value>,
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
            records: vec![],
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
            self.visible.clear();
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
        serde_json::to_writer(
            std::fs::File::create(dir.join("session.json"))?,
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
        ) = serde_json::from_reader(std::fs::File::open(dir.join("session.json"))?)?;
        for (i, record) in s.records.iter().enumerate() {
            let id = format!("r{}", i + 1);
            ensure!(record["id"] == id, "invalid snapshot catalog");
            std::fs::copy(dir.join(&id), s.store.path().join(id))?;
        }
        Ok(s)
    }
    pub fn full(&self) -> bool {
        self.full
    }
    pub fn prompt(&self) -> Result<String> {
        #[derive(serde::Serialize)]
        struct Prompt<'a> {
            task: &'a str,
            catalog: &'a [Value],
            memory: Vec<Value>,
            #[serde(skip_serializing_if = "BTreeMap::is_empty")]
            jobs: &'a BTreeMap<String, Value>,
            #[serde(skip_serializing_if = "Vec::is_empty")]
            variables: Vec<&'a String>,
            outputs: &'a [Value],
        }
        let memory = self.memory();
        Ok(serde_json::to_string(&Prompt {
            task: &self.task,
            catalog: &self.records,
            memory,
            jobs: &self.jobs,
            variables: self.variables.keys().collect(),
            outputs: &self.visible,
        })?)
    }
}
