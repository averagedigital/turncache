use crate::{runtime::Runtime, ui::Ui};
use anyhow::{Context, Result, ensure};
use std::{fs, os::unix::fs::DirBuilderExt, path::PathBuf};
use turncache::Session;

pub fn root() -> Result<PathBuf> {
    let dir = PathBuf::from(std::env::var_os("HOME").context("HOME missing")?)
        .join(".local/share/turncache");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)?;
    Ok(dir)
}
fn path(name: &str) -> Result<PathBuf> {
    ensure!(
        !name.is_empty()
            && name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')),
        "use a session name containing letters, digits, - or _"
    );
    Ok(root()?.join(name))
}

pub fn list() -> Result<String> {
    let mut names = vec![];
    for item in fs::read_dir(root()?)? {
        let item = item?;
        if item.file_type()?.is_dir() && item.path().join("history.json").is_file() {
            names.push(item.file_name().to_string_lossy().to_string());
        }
    }
    names.sort();
    Ok(format!(
        "Sessions  ·  {}\n{}",
        names.len(),
        names.join("\n")
    ))
}

pub fn save(rt: &Runtime, ui: &Ui, name: &str) -> Result<()> {
    let dir = path(name)?;
    ensure!(!dir.exists(), "session already exists");
    let tmp = tempfile::tempdir_in(root()?)?;
    rt.session.save(tmp.path())?;
    serde_json::to_writer(
        fs::File::create(tmp.path().join("history.json"))?,
        &(std::env::current_dir()?, &rt.history, &ui.lines),
    )?;
    fs::rename(tmp.path(), dir)?;
    Ok(())
}

pub fn resume(name: &str, ui: &mut Ui) -> Result<Runtime> {
    let dir = path(name)?;
    let (cwd, history, lines): (PathBuf, Vec<crate::commands::Source>, Vec<String>) =
        serde_json::from_reader(fs::File::open(dir.join("history.json"))?)?;
    ensure!(
        cwd == std::env::current_dir()?,
        "resume from the original directory"
    );
    let session = Session::restore(&dir)?;
    ensure!(
        history.len() == session.records().len(),
        "inconsistent session"
    );
    let mut rt = Runtime::with_session(session, true)?;
    rt.history = history;
    rt.restore_job_counter();
    ui.lines = lines;
    Ok(rt)
}
