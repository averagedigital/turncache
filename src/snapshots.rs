use crate::Session;
use anyhow::{Context, Result, ensure};
use serde_json::json;
use std::{
    fs::{self, File},
    io::{BufRead, BufReader, Read, Write},
    path::PathBuf,
    process::Command,
};
use tempfile::NamedTempFile;

const LIMIT: u64 = 4 * 1024 * 1024;

#[derive(Clone, Copy, Default)]
pub enum Display {
    #[default]
    Text,
    Quiet,
    Delta(usize),
}

pub fn range(input: &str) -> Result<(usize, usize)> {
    let (a, b) = input.split_once('-').context("expected first-last")?;
    let (a, b) = (a.parse()?, b.parse()?);
    ensure!(a > 0 && a <= b, "invalid line range");
    Ok((a, b))
}

impl Session {
    pub fn capture_file(&self) -> Result<NamedTempFile> {
        Ok(NamedTempFile::new_in(self.store.path())?)
    }

    pub fn reveal(&mut self, n: usize) -> Result<()> {
        let id = format!("r{n}");
        let text = self.read(&id)?;
        self.visible.push(json!({"source":id,"text":text}));
        Ok(())
    }
    pub fn path(&self, id: usize) -> Result<PathBuf> {
        ensure!(id > 0 && id <= self.records.len(), "unknown result r{id}");
        Ok(self.store.path().join(format!("r{id}")))
    }

    pub fn expose(&self, cmd: &mut Command) {
        for entry in &self.records {
            if let Some(id) = entry["id"].as_str() {
                cmd.env(id, self.store.path().join(id));
            }
        }
    }

    pub fn record(&mut self, command: &str, text: &str, status: i32) -> Result<()> {
        let mut file = self.capture_file()?;
        file.write_all(text.as_bytes())?;
        self.capture(file, command, status, 0, Display::Text, None)?;
        Ok(())
    }

    pub fn capture(
        &mut self,
        file: NamedTempFile,
        command: &str,
        status: i32,
        ms: u128,
        mode: Display,
        job: Option<&str>,
    ) -> Result<usize> {
        let number = self.records.len() + 1;
        let id = format!("r{number}");
        let path = self.store.path().join(&id);
        let mut permissions = file.as_file().metadata()?.permissions();
        permissions.set_readonly(true);
        file.as_file().set_permissions(permissions)?;
        let pending = file.path();
        let bytes = fs::metadata(pending)?.len();
        let mut reader = BufReader::new(File::open(pending)?);
        let mut lines = 0usize;
        while reader.skip_until(b'\n')? > 0 {
            lines += 1;
        }
        let mut entry = json!({"id":id,"lines":lines,"bytes":bytes,"exit":status,"ms":ms});
        if let Some(job) = job {
            entry["job"] = json!(job);
        }
        if !command.is_empty() && !matches!(mode, Display::Quiet) {
            let mut chars = command.split('\n').next().unwrap_or_default().chars();
            let mut preview: String = chars.by_ref().take(96).collect();
            if chars.next().is_some() {
                preview.push('…');
            }
            entry["command"] = json!(preview);
        }
        let text = match mode {
            Display::Quiet => None,
            Display::Text => {
                ensure!(bytes <= LIMIT, "output exceeds 4 MiB, use quiet");
                Some(fs::read_to_string(pending)?)
            }
            Display::Delta(old) => {
                entry["delta_from"] = json!(format!("r{old}"));
                let diff = Command::new("/usr/bin/diff")
                    .args(["-U0", "-L", &format!("r{old}"), "-L", &id])
                    .arg(self.path(old)?)
                    .arg(pending)
                    .output()?;
                ensure!(
                    matches!(diff.status.code(), Some(0 | 1)),
                    "diff failed: {}",
                    String::from_utf8_lossy(&diff.stderr)
                );
                ensure!(diff.stdout.len() as u64 <= LIMIT, "diff exceeds 4 MiB");
                Some(String::from_utf8(diff.stdout)?)
            }
        };
        file.persist_noclobber(&path)?;
        if let Some(text) = text {
            self.visible.push(json!({"source":id,"text":text}));
        }
        self.records.push(entry);
        Ok(number)
    }

    pub fn read(&self, source: &str) -> Result<String> {
        let (id, span) = source
            .split_once(':')
            .map_or((source, None), |(id, s)| (id, Some(s)));
        ensure!(
            self.records.iter().any(|r| r["id"] == id),
            "unknown ref {id}"
        );
        let mut reader = BufReader::new(File::open(self.store.path().join(id))?);
        let mut text = Vec::new();
        if let Some(span) = span {
            let (a, b) = range(span)?;
            for _ in 1..a {
                ensure!(reader.skip_until(b'\n')? > 0, "invalid range");
            }
            for _ in a..=b {
                let left = LIMIT + 1 - text.len() as u64;
                ensure!(
                    reader.by_ref().take(left).read_until(b'\n', &mut text)? > 0,
                    "invalid range"
                );
                ensure!(text.len() as u64 <= LIMIT, "selection exceeds 4 MiB");
            }
        } else {
            reader.take(LIMIT + 1).read_to_end(&mut text)?;
            ensure!(text.len() as u64 <= LIMIT, "selection exceeds 4 MiB");
        }
        Ok(String::from_utf8(text)?)
    }
}
