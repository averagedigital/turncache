use crate::{
    commands::{Action, Source},
    ui::Ui,
};
use anyhow::{Context, Result, bail, ensure};
use rustix::process::{Pid, Signal, kill_process_group};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    os::unix::{
        fs::MetadataExt,
        process::{CommandExt, ExitStatusExt},
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
use tempfile::NamedTempFile;
use turncache::{Display, Session, range};

struct Job {
    child: Child,
    file: Option<NamedTempFile>,
    command: String,
    js: bool,
    start: Instant,
    elapsed: Option<Duration>,
}
impl Drop for Job {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = kill_process_group(Pid::from_child(&self.child), Signal::KILL);
            let _ = self.child.wait();
        }
    }
}

pub struct Runtime {
    pub metrics: crate::metrics::Metrics,
    pub workflows: crate::workflows::Workflows,
    active: BTreeMap<String, Job>,
    pub session: Session,
    pub history: Vec<Source>,
    next: usize,
}

impl Runtime {
    pub fn restore_job_counter(&mut self) {
        self.next = self
            .session
            .records()
            .iter()
            .filter_map(|r| r["job"].as_str()?.strip_prefix('j')?.parse().ok())
            .max()
            .unwrap_or(0);
    }
    pub fn new(task: &str, full: bool) -> Result<Self> {
        Self::with_session(Session::new(task, full)?, false)
    }
    pub fn with_session(session: Session, resumed: bool) -> Result<Self> {
        Ok(Self {
            active: BTreeMap::new(),
            workflows: crate::workflows::Workflows::load()?,
            metrics: crate::metrics::Metrics::start(session.full(), resumed)?,
            session,
            history: vec![],
            next: 0,
        })
    }

    pub fn poll(&mut self, ui: &mut Ui) -> Result<()> {
        for id in self.active.keys().cloned().collect::<Vec<_>>() {
            if self
                .active
                .get_mut(&id)
                .context("missing job")?
                .child
                .try_wait()?
                .is_some()
            {
                let job = self.active.remove(&id).context("missing job")?;
                self.session.jobs.remove(&id);
                self.finish(job, Display::Quiet, Some(&id), ui)?;
            }
        }
        Ok(())
    }

    fn result(&mut self, n: usize, src: Source, ui: &mut Ui) {
        let r = &self.session.records()[n - 1];
        if ui.is_terminal() {
            let status = if r["exit"] == 0 {
                "✓".to_owned()
            } else {
                format!("× exit {}", r["exit"])
            };
            let job = r["job"]
                .as_str()
                .map(|s| format!("{s} → "))
                .unwrap_or_default();
            let cmd = src.display();
            let mut summary: String = cmd.chars().take_while(|c| *c != '\n').take(120).collect();
            if summary.len() < cmd.len() {
                summary.push('…');
            }
            ui.log(format!(
                "  {status} {job}r{n}  ·  {} ms  ·  {summary}",
                r["ms"]
            ));
        } else {
            ui.log(format!(
                "{}r{n}  ·  exit {}  ·  {} ms  ·  {} lines  ·  {} B",
                r["job"]
                    .as_str()
                    .map(|s| format!("{s} → "))
                    .unwrap_or_default(),
                r["exit"],
                r["ms"],
                r["lines"],
                r["bytes"]
            ));
        }
        if let Some(error) = r["display_error"].as_str() {
            ui.log(format!(
                "  × r{n} saved  ·  {error}  ·  use a range or $r{n}"
            ));
        }
        self.history.push(src);
    }

    fn finish(
        &mut self,
        mut job: Job,
        mode: Display,
        id: Option<&str>,
        ui: &mut Ui,
    ) -> Result<usize> {
        let status = job.child.wait()?;
        let signal = status.signal();
        let code = match (status.code(), signal) {
            (Some(code), _) => code,
            (_, Some(sig)) => 128 + sig,
            _ => bail!("missing command status"),
        };
        let n = self.session.capture(
            job.file.take().context("missing output")?,
            &job.command,
            code,
            job.elapsed
                .unwrap_or_else(|| job.start.elapsed())
                .as_millis(),
            mode,
            id,
        )?;
        if let Some(sig) = signal {
            self.session.mark_signal(sig);
        }
        let source = if job.js {
            Source::Js(job.command[3..].into())
        } else {
            Source::Bash(job.command.clone())
        };
        self.result(n, source, ui);
        Ok(n)
    }

    pub fn stop(&mut self, id: &str) -> Result<()> {
        self.active.remove(id).context("unknown running job")?;
        self.session.jobs.remove(id);
        Ok(())
    }

    pub fn apply(
        &mut self,
        action: Action,
        changes: Value,
        ui: &mut Ui,
        model_call: bool,
    ) -> Result<()> {
        let count = |key: &str| changes[key].as_array().map_or(0, Vec::len);
        let info = format!("remember={} forget={}", count("remember"), count("forget"));
        let recall = changes["recall"].as_str().map(str::to_owned);
        let changed = count("remember") + count("forget") > 0;
        self.session.change(changes, model_call)?;
        if changed && !ui.is_terminal() {
            ui.log(info);
        }
        if let Some(r) = recall {
            self.metrics.recall();
            if ui.is_terminal() {
                ui.log(format!("  ↳ Recalled {r}"));
            } else {
                ui.log(format!("recall={r}"));
            }
        }
        let replay = matches!(action, Action::Replay(..));
        let action = match action {
            Action::Replay(src, mode) => Action::Execute(src, mode, false),
            other => other,
        };
        match action {
            Action::Execute(source @ (Source::Bash(_) | Source::Js(_)), mode, bg) => {
                ui.approve_command(&source.display(), &self.session.variables)?;
                let job = self.spawn(source)?;
                if replay {
                    self.metrics.replay();
                }
                if bg {
                    self.next += 1;
                    let id = format!("j{}", self.next);
                    self.session
                        .jobs
                        .insert(id.clone(), json!({"pid":job.child.id(),"status":"running"}));
                    ui.log(format!("{id}  ·  running"));
                    self.active.insert(id, job);
                } else {
                    self.join(vec![(job, mode)], ui)?;
                }
            }
            Action::Wait(id) => {
                while self.active.contains_key(&id) {
                    self.poll(ui)?;
                    if self.active.contains_key(&id) {
                        ui.tick(Duration::from_millis(25))?;
                    }
                }
                let n = self
                    .session
                    .records()
                    .iter()
                    .position(|r| r["job"] == id)
                    .context("unknown job")?
                    + 1;
                self.session.reveal(n)?;
            }
            Action::Set(name, value) => {
                self.session.variables.insert(name, value);
            }
            Action::Execute(Source::File(name), mode, _) => {
                ui.approve(&format!("Read {name:?} and send to model?"))?;
                let path = workspace(&name)?;
                let start = Instant::now();
                let mut file = self.session.capture_file()?;
                std::io::copy(&mut fs::File::open(path)?, &mut file)?;
                let n = self.session.capture(
                    file,
                    &format!("read {name}"),
                    0,
                    start.elapsed().as_millis(),
                    mode,
                    None,
                )?;
                self.result(n, Source::File(name), ui);
                if replay {
                    self.metrics.replay();
                }
            }
            Action::Replace(reference, replacement) => {
                self.replace(&reference, &replacement, ui)?
            }
            Action::Catalog(id) => {
                let page = self.session.catalog_page(&id)?;
                if !model_call {
                    ui.log(serde_json::to_string_pretty(page)?);
                }
                self.session.event(json!({"catalog":page}));
            }
            Action::Parallel(script) => self.parallel(&script, ui)?,
            Action::Batch(script) => self.batch(&script, ui)?,
            Action::Workflow(name) => {
                let script = self.workflows.get(&name)?.to_owned();
                self.batch(&script, ui)?;
            }
            Action::Improve(name, body, rollback) => {
                ui.approve(&format!(
                    "Save workspace workflow {name:?} (rollback={rollback}) {body:?}"
                ))?;
                let version = self.workflows.update(&name, &body, rollback)?;
                if model_call && !rollback {
                    self.metrics.workflow_update();
                }
                ui.log(format!("workflow {name}  ·  revision {version}"));
                self.session
                    .event(json!({"workflow":name,"version":version}));
            }
            Action::Memory => {}
            Action::Answer(_) | Action::Replay(..) => bail!("unexpected action"),
        }
        Ok(())
    }

    fn spawn(&mut self, source: Source) -> Result<Job> {
        let (cmd, mut command, js) = match source {
            Source::Bash(cmd) => {
                let mut process = Command::new("/bin/bash");
                process.args(["--noprofile", "--norc", "-c", &cmd]);
                (cmd, process, false)
            }
            Source::Js(code) => {
                let mut process = Command::new("node");
                let script = format!(
                    r#"import {{execSync}} from "node:child_process"; const sh=cmd=>execSync(cmd,{{encoding:"utf8",shell:"/bin/bash"}}); {code}"#
                );
                process.args(["--input-type=module", "-e", &script]);
                (format!("js {code}"), process, true)
            }
            Source::File(_) => bail!("expected executable command"),
        };
        ensure!(!cmd.trim().is_empty(), "empty command");
        let vars = &self.session.variables;

        let file = self.session.capture_file()?;
        self.session.expose(&mut command);
        let child = command
            .env_remove("BASH_ENV")
            .env_remove("TURNCACHE_API_KEY")
            .envs(vars)
            .stdin(Stdio::null())
            .stdout(file.as_file().try_clone()?)
            .stderr(file.as_file().try_clone()?)
            .process_group(0)
            .spawn()?;
        self.metrics.command();
        Ok(Job {
            child,
            file: Some(file),
            command: cmd,
            js,
            start: Instant::now(),
            elapsed: None,
        })
    }

    fn parallel(&mut self, script: &str, ui: &mut Ui) -> Result<()> {
        let steps = crate::workflows::steps(script)?;
        ensure!(
            (2..=8).contains(&steps.len()),
            "parallel needs 2-8 independent steps"
        );
        let mut plans = Vec::new();
        for step in steps {
            let (action, changes) = crate::commands::parse(step, &self.history)?;
            let Action::Execute(source @ (Source::Bash(_) | Source::Js(_)), mode, false) = action
            else {
                bail!("parallel accepts only Bash, quiet and js");
            };
            ensure!(
                changes == json!({}),
                "memory changes belong outside parallel"
            );
            plans.push((source, mode));
        }
        for (src, _) in &plans {
            ui.approve_command(&src.display(), &self.session.variables)?;
        }
        let mut jobs = Vec::new();
        let mut failed = None;
        for (source, mode) in plans {
            match self.spawn(source) {
                Ok(job) => jobs.push((job, mode)),
                Err(error) => {
                    failed = Some(error);
                    break;
                }
            }
        }
        self.join(jobs, ui)?;
        if let Some(error) = failed {
            return Err(error);
        }
        Ok(())
    }

    fn join(&mut self, mut jobs: Vec<(Job, Display)>, ui: &mut Ui) -> Result<()> {
        let mut interrupted = None;
        if jobs.len() > 1 || ui.is_terminal() {
            loop {
                let mut running = false;
                for (job, _) in &mut jobs {
                    if job.elapsed.is_none() {
                        if job.child.try_wait()?.is_some() {
                            job.elapsed = Some(job.start.elapsed());
                        } else {
                            running = true;
                        }
                    }
                }
                if !running {
                    break;
                }
                if let Err(error) = ui.tick(Duration::from_millis(5)) {
                    interrupted = Some(error);
                    for (job, _) in &mut jobs {
                        if job.child.try_wait()?.is_none() {
                            let _ = kill_process_group(Pid::from_child(&job.child), Signal::KILL);
                        }
                    }
                    break;
                }
            }
        }
        // Reap and persist every launched command even after an interrupt.
        let mut failure = None;
        for (job, mode) in jobs {
            if let Err(error) = self.finish(job, mode, None, ui) {
                failure.get_or_insert(error);
            }
        }
        if let Some(error) = failure.or(interrupted) {
            return Err(error);
        }
        Ok(())
    }

    fn batch(&mut self, script: &str, ui: &mut Ui) -> Result<()> {
        for line in crate::workflows::steps(script)? {
            let (action, changes) = crate::commands::parse(line, &self.history)?;
            self.apply(action, changes, ui, false)?;
            crate::saved::checkpoint(self, ui)?;
        }
        Ok(())
    }

    fn replace(&mut self, reference: &str, replacement: &str, ui: &mut Ui) -> Result<()> {
        let (id, span) = reference
            .split_once(':')
            .context("expected rN:first-last")?;
        let n = id
            .strip_prefix('r')
            .context("expected rN")?
            .parse::<usize>()?;
        let Some(Source::File(name)) = n.checked_sub(1).and_then(|i| self.history.get(i)) else {
            bail!("replace requires a read snapshot")
        };
        let path = workspace(name)?;
        let old = self.session.read(id)?;
        let (a, b) = range(span)?;
        let lines: Vec<_> = old.split_inclusive('\n').collect();
        ensure!(b <= lines.len(), "invalid line range");
        let meta = fs::metadata(&path)?;
        ensure!(
            meta.nlink() == 1 && fs::read(&path)? == old.as_bytes(),
            "file changed or has multiple links"
        );
        let removed = lines[a - 1..b].concat();
        ui.approve(&format!(
            "Replace {name:?} lines {a}-{b}\n- {removed:?}\n+ {replacement:?}"
        ))?;
        let mut file = NamedTempFile::new_in(path.parent().context("no parent")?)?;
        for line in &lines[..a - 1] {
            file.write_all(line.as_bytes())?;
        }
        file.write_all(replacement.as_bytes())?;
        for line in &lines[b..] {
            file.write_all(line.as_bytes())?;
        }
        file.as_file().set_permissions(meta.permissions())?;
        ensure!(
            workspace(name)? == path && fs::read(&path)? == old.as_bytes(),
            "file changed"
        );
        file.persist(path)?;
        self.session.event(json!({"edited":reference,"path":name}));
        ui.log(format!("edited {name:?}  ·  {reference}"));
        Ok(())
    }
}

fn workspace(name: &str) -> Result<PathBuf> {
    let path = Path::new(name);
    let absolute = path.canonicalize()?;
    ensure!(
        !path.is_symlink() && absolute.starts_with(std::env::current_dir()?) && absolute.is_file(),
        "expected a regular workspace file"
    );
    Ok(absolute)
}
