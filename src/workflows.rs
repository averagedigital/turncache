use anyhow::{Context, Result, bail, ensure};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::Write,
    path::PathBuf,
};

#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct Workflows(BTreeMap<String, Vec<String>>);

fn directory() -> Result<PathBuf> {
    let mut path = crate::saved::root()?.join(".workflows");
    for component in std::env::current_dir()?.components() {
        if let std::path::Component::Normal(name) = component {
            path.push(name);
        }
    }
    Ok(path)
}

pub fn steps(script: &str) -> Result<Vec<&str>> {
    let lines = script
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>();
    ensure!(!lines.is_empty(), "empty batch");
    for line in &lines {
        let verb = line.split_whitespace().next().context("missing command")?;
        ensure!(
            !matches!(
                verb,
                "batch" | "parallel" | "workflow" | "improve" | "rollback" | "answer" | "replace"
            ),
            "nested workflows and multiline steps are not allowed"
        );
    }
    Ok(lines)
}

impl Workflows {
    pub fn load() -> Result<Self> {
        let file = directory()?.join("workflows.json");
        if !file.try_exists()? {
            return Ok(Self::default());
        }
        Ok(serde_json::from_reader(File::open(file)?)?)
    }
    pub fn catalog(&self) -> String {
        self.0
            .iter()
            .map(|(k, v)| format!("{k}@{}", v.len()))
            .collect::<Vec<_>>()
            .join(" ")
    }
    pub fn get(&self, name: &str) -> Result<&str> {
        self.0
            .get(name)
            .and_then(|v| v.last())
            .map(String::as_str)
            .context("unknown workflow")
    }
    pub fn update(&mut self, name: &str, body: &str, rollback: bool) -> Result<usize> {
        ensure!(
            !name.is_empty()
                && name.len() <= 64
                && name
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')),
            "invalid workflow name"
        );
        let dir = directory()?;
        fs::create_dir_all(&dir)?;
        let lock = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join("lock"))?;
        lock.try_lock()
            .context("another session is updating workflows")?;
        let mut current = Self::load()?;
        let versions = current.0.entry(name.to_owned()).or_default();
        let script = if rollback {
            let version = body.parse::<usize>()?;
            versions
                .get(version.checked_sub(1).context("versions begin at 1")?)
                .context("unknown workflow version")?
                .clone()
        } else {
            body.to_owned()
        };
        steps(&script)?;
        if script.len() > 65536 {
            bail!("workflow exceeds 64 KiB")
        }
        versions.push(script);
        let version = versions.len();
        let mut tmp = tempfile::NamedTempFile::new_in(&dir)?;
        serde_json::to_writer(&mut tmp, &current)?;
        tmp.flush()?;
        tmp.persist(dir.join("workflows.json"))?;
        *self = current;
        Ok(version)
    }
}
