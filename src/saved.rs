use crate::{runtime::Runtime, ui::Ui};
use anyhow::{Context, Result, ensure};
use std::os::unix::fs::PermissionsExt;
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    os::unix::fs::DirBuilderExt,
    path::PathBuf,
};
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

#[derive(Clone)]
pub struct Chat {
    pub name: String,
    pub project: PathBuf,
    pub title: String,
    pub modified: std::time::SystemTime,
}

fn index(dir: &std::path::Path, ui: &Ui) -> Result<()> {
    let title = ui
        .lines
        .iter()
        .find_map(|s| s.strip_prefix("› "))
        .unwrap_or("");
    let title: String = title
        .lines()
        .next()
        .unwrap_or("")
        .chars()
        .take(100)
        .collect();
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(&mut tmp, &(std::env::current_dir()?, title))?;
    tmp.persist(dir.join("index.json"))?;
    Ok(())
}

pub fn chats(names: &[String]) -> Vec<Chat> {
    let mut chats = Vec::new();
    for name in names {
        match chat(name) {
            Ok(entry) => chats.push(entry),
            Err(error) => chats.push(Chat {
                name: name.clone(),
                project: PathBuf::from("Unavailable"),
                title: format!(
                    "{} · {}",
                    crate::ui::clean(name),
                    crate::ui::clean(&error.to_string())
                ),
                modified: std::time::UNIX_EPOCH,
            }),
        }
    }
    chats
}
fn chat(name: &str) -> Result<Chat> {
    let dir = path(name)?;
    let file = if dir.join("checkpoint").is_file() {
        "checkpoint"
    } else {
        "history.json"
    };
    let modified = fs::metadata(dir.join(file))?.modified()?;
    let (project, title): (PathBuf, String) = if dir.join("index.json").try_exists()? {
        serde_json::from_reader(fs::File::open(dir.join("index.json"))?)?
    } else {
        let mut line = String::new();
        BufReader::new(fs::File::open(dir.join(file))?).read_line(&mut line)?;
        let (cwd, _, lines): (PathBuf, serde::de::IgnoredAny, Vec<String>) =
            serde_json::from_str(&line)?;
        (
            cwd,
            lines
                .iter()
                .find_map(|s| s.strip_prefix("› "))
                .unwrap_or("")
                .to_string(),
        )
    };
    let title = crate::ui::clean(title.lines().next().unwrap_or("")).replace('\t', " ");
    let title = if title.is_empty() || !name.starts_with("auto-") {
        name.to_owned()
    } else {
        title
    };
    Ok(Chat {
        name: name.to_owned(),
        project,
        title,
        modified,
    })
}

pub fn list() -> Result<Vec<String>> {
    let mut names = vec![];
    for item in fs::read_dir(root()?)? {
        let item = item?;
        if !item.file_name().to_string_lossy().starts_with('.')
            && item.file_type()?.is_dir()
            && (item.path().join("history.json").is_file()
                || item.path().join("checkpoint").is_file())
        {
            names.push(item.file_name().to_string_lossy().to_string());
        }
    }
    names.sort();
    names.reverse();
    Ok(names)
}

pub fn save(rt: &Runtime, ui: &Ui, name: &str) -> Result<()> {
    let dir = path(name)?;
    ensure!(!dir.exists(), "session already exists");
    let tmp = tempfile::tempdir_in(root()?)?;
    rt.session.save(tmp.path())?;
    index(tmp.path(), ui)?;
    serde_json::to_writer(
        fs::File::create(tmp.path().join("history.json"))?,
        &(std::env::current_dir()?, &rt.history, &ui.lines),
    )?;
    fs::rename(tmp.path(), dir)?;
    Ok(())
}

pub struct Autosave {
    dir: PathBuf,
    copied: usize,
    pub draft: fs::File,
}

pub fn checkpoint(rt: &Runtime, ui: &mut Ui) -> Result<()> {
    if !ui.interactive {
        return Ok(());
    }
    let dir = match &ui.autosave {
        Some(save) => save.dir.clone(),
        None => {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_millis();
            tempfile::Builder::new()
                .prefix(&format!("auto-{now}-"))
                .permissions(fs::Permissions::from_mode(0o700))
                .tempdir_in(root()?)?
                .keep()
        }
    };
    if ui.autosave.is_none() {
        index(&dir, ui)?;
    }
    let copied = ui.autosave.as_ref().map_or(0, |save| save.copied);
    for n in copied + 1..=rt.history.len() {
        let mut tmp = tempfile::NamedTempFile::new_in(&dir)?;
        std::io::copy(&mut fs::File::open(rt.session.path(n)?)?, &mut tmp)?;
        tmp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o400))?;
        tmp.persist(dir.join(format!("r{n}")))?;
    }
    // Two JSON lines commit together. Only received answer bytes follow them.
    let mut tmp = tempfile::NamedTempFile::new_in(&dir)?;
    {
        let mut out = std::io::BufWriter::new(&mut tmp);
        serde_json::to_writer(
            &mut out,
            &(std::env::current_dir()?, &rt.history, &ui.lines),
        )?;
        out.write_all(b"\n")?;
        rt.session.write_state(&mut out)?;
        out.write_all(b"\n")?;
        out.flush()?;
    }
    let draft = tmp.persist(dir.join("checkpoint"))?;
    ui.autosave = Some(Autosave {
        dir,
        copied: rt.history.len(),
        draft,
    });
    Ok(())
}

pub fn resume(name: &str, ui: &mut Ui) -> Result<Runtime> {
    let dir = path(name)?;
    let auto = dir.join("checkpoint").is_file();
    let mut reader = BufReader::new(fs::File::open(dir.join(if auto {
        "checkpoint"
    } else {
        "history.json"
    }))?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let (cwd, history, mut lines): (PathBuf, Vec<crate::commands::Source>, Vec<String>) =
        serde_json::from_str(&line)?;
    let original = std::env::current_dir()?;
    ensure!(
        cwd.is_absolute() && cwd.is_dir(),
        "saved project is unavailable"
    );
    let session = if auto {
        line.clear();
        reader.read_line(&mut line)?;
        let state = Session::read_state(&dir, line.as_bytes())?;
        let mut draft = Vec::new();
        reader.read_to_end(&mut draft)?;
        if !draft.is_empty() {
            lines.push(format!(
                "• {}\n",
                crate::ui::clean(&String::from_utf8_lossy(&draft))
            ));
            lines.push("Incomplete reply  ·  recovered after interruption".into());
        }
        state
    } else {
        Session::restore(&dir)?
    };
    ensure!(
        history.len() == session.records().len(),
        "inconsistent session"
    );
    std::env::set_current_dir(&cwd)?;
    let mut rt = match Runtime::with_session(session, true) {
        Ok(rt) => rt,
        Err(e) => {
            std::env::set_current_dir(original)?;
            return Err(e);
        }
    };
    rt.history = history;
    rt.restore_job_counter();
    ui.lines = lines;
    Ok(rt)
}
