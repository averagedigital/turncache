use crate::Session;
use anyhow::{Context, Result, ensure};
use serde_json::json;
use std::{
    fs::{self, File},
    io::{BufRead, BufReader, Read, Seek, SeekFrom, Write},
    path::PathBuf,
    process::{Command, Stdio},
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

const STRIDE: usize = 256;

pub(crate) fn index(path: &std::path::Path) -> Result<(usize, Vec<u64>)> {
    let mut reader = BufReader::new(File::open(path)?);
    let mut offsets = vec![];
    let mut offset = 0;
    let mut lines = 0usize;
    loop {
        let bytes = reader.skip_until(b'\n')?;
        if bytes == 0 {
            break;
        }
        if lines.is_multiple_of(STRIDE) {
            offsets.push(offset);
        }
        lines += 1;
        offset += bytes as u64;
    }
    Ok((lines, offsets))
}

fn render(path: &std::path::Path, bytes: u64, delta: Option<PathBuf>, id: &str) -> Result<String> {
    if let Some(old) = delta {
        let mut output = tempfile::tempfile()?;
        let diff = Command::new("/usr/bin/diff")
            .args(["-U0", "-L"])
            .arg(old.file_name().context("missing result name")?)
            .args(["-L", id])
            .arg(old)
            .arg(path)
            .stdout(Stdio::from(output.try_clone()?))
            .output()?;
        ensure!(
            matches!(diff.status.code(), Some(0 | 1)),
            "diff failed: {}",
            String::from_utf8_lossy(&diff.stderr)
        );
        ensure!(output.metadata()?.len() <= LIMIT, "diff exceeds 4 MiB");
        output.rewind()?;
        let mut text = String::new();
        output.read_to_string(&mut text)?;
        Ok(text)
    } else {
        ensure!(bytes <= LIMIT, "output exceeds 4 MiB");
        Ok(fs::read_to_string(path)?)
    }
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
        let bytes = file.as_file().metadata()?.len();
        file.persist_noclobber(&path)?;
        let mut entry = json!({"id":id,"bytes":bytes,"exit":status,"ms":ms});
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
        let indexed = index(&path);
        match indexed {
            Ok((lines, offsets)) => {
                self.offsets.push(offsets);
                entry["lines"] = json!(lines);
                if !matches!(mode, Display::Quiet) {
                    let delta = if let Display::Delta(old) = mode {
                        entry["delta_from"] = json!(format!("r{old}"));
                        self.path(old).map(Some)
                    } else {
                        Ok(None)
                    };
                    match delta.and_then(|old| render(&path, bytes, old, &id)) {
                        Ok(text) => self.visible.push(json!({"source":id,"text":text})),
                        Err(error) => entry["display_error"] = json!(error.to_string()),
                    }
                }
            }
            Err(error) => {
                self.offsets.push(vec![]);
                entry["display_error"] = json!(format!("line index: {error}"));
            }
        }
        self.records.push(entry);
        Ok(number)
    }

    pub(crate) fn number(&self, id: &str) -> Result<usize> {
        let number = id
            .strip_prefix('r')
            .and_then(|s| s.parse::<usize>().ok())
            .context("invalid result ID")?;
        ensure!(
            number
                .checked_sub(1)
                .and_then(|i| self.records.get(i))
                .is_some_and(|r| r["id"] == id),
            "unknown ref {id}"
        );
        Ok(number)
    }
    pub fn mark_signal(&mut self, signal: i32) {
        if let Some(entry) = self.records.last_mut() {
            entry["signal"] = json!(signal);
        }
    }
    pub fn read(&self, source: &str) -> Result<String> {
        let (id, span) = source
            .split_once(':')
            .map_or((source, None), |(id, s)| (id, Some(s)));
        let number = self.number(id)?;
        let mut reader = BufReader::new(File::open(self.path(number)?)?);
        let mut text = Vec::new();
        if let Some(span) = span {
            let (a, b) = range(span)?;
            let block = (a - 1) / STRIDE;
            let start = self.offsets[number - 1]
                .get(block)
                .context("invalid range")?;
            reader.seek(SeekFrom::Start(*start))?;
            for _ in 0..(a - 1) % STRIDE {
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
