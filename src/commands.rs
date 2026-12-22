use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};

use turncache::Display;

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub enum Source {
    Bash(String),
    Js(String),
    File(String),
}

impl Source {
    pub fn display(&self) -> String {
        match self {
            Self::File(path) => format!("read {path}"),
            Self::Js(code) => format!("js {code}"),
            Self::Bash(cmd) => cmd.clone(),
        }
    }
}

pub enum Action {
    Execute(Source, Display, bool),
    Replay(Source, Display),
    Set(String, String),
    Wait(String),
    Replace(String, String),
    Batch(String),
    Parallel(String),
    Catalog(String),
    Workflow(String),
    Improve(String, String, bool),
    Memory,
    Answer(String),
}

fn again(args: &str, history: &[Source]) -> Result<Action> {
    let (id, edit) = args.split_once(char::is_whitespace).unwrap_or((args, ""));
    let number = id
        .strip_prefix('r')
        .context("expected rN")?
        .parse::<usize>()?;
    let command = number
        .checked_sub(1)
        .and_then(|i| history.get(i))
        .context("unknown command")?;
    if edit.is_empty() || edit == "--delta" {
        let mode = if edit.is_empty() {
            Display::Text
        } else {
            Display::Delta(number)
        };
        return Ok(Action::Replay(command.clone(), mode));
    }
    let (command, js) = match command {
        Source::Bash(text) => (text, false),
        Source::Js(text) => (text, true),
        Source::File(_) => bail!("file snapshots do not accept substitutions"),
    };
    let pattern = edit
        .trim_start()
        .strip_prefix('s')
        .context("expected s/old/new/")?;
    let delimiter = pattern.chars().next().context("missing delimiter")?;
    ensure!(
        delimiter.is_ascii_punctuation(),
        "expected a punctuation delimiter"
    );
    let fields = pattern.split(delimiter).collect::<Vec<_>>();
    let ["", old, new, ""] = fields.as_slice() else {
        bail!("expected s/old/new/")
    };
    ensure!(
        !old.is_empty() && command.find(old).is_some() && command.find(old) == command.rfind(old),
        "replacement must match exactly once"
    );
    let edited = command.replacen(old, new, 1);
    Ok(Action::Replay(
        if js {
            Source::Js(edited)
        } else {
            Source::Bash(edited)
        },
        Display::Text,
    ))
}

pub fn parse(input: &str, history: &[Source]) -> Result<(Action, Value)> {
    let mut changes = json!({});
    let mut pins = Vec::new();
    let mut forget = Vec::new();
    let mut rest = input.trim();
    ensure!(
        !rest.is_empty() && !rest.starts_with("```"),
        "expected a plain command"
    );
    let action = loop {
        if rest.is_empty() {
            break Action::Memory;
        }
        let (line, tail) = rest.split_once('\n').unwrap_or((rest, ""));
        let (verb, args) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        let args = args.trim();
        match verb {
            "remember" => {
                let words = args.split_whitespace().collect::<Vec<_>>();
                match words.as_slice() {
                    [source] => pins.push(json!({"source":source})),
                    [source, "--ttl", n] => {
                        pins.push(json!({"source":source,"ttl":n.parse::<u32>()?}))
                    }
                    _ => bail!("expected remember rN[:start-end] [--ttl N]"),
                }
            }
            "note" => pins.push(json!({"note":args})),
            "forget" => {
                ensure!(!args.is_empty(), "expected memory ID");
                forget.extend(args.split_whitespace());
            }
            "parallel" => break Action::Parallel(rest[verb.len()..].trim_start().to_owned()),
            "catalog" => {
                ensure!(tail.is_empty(), "expected catalog rN");
                break Action::Catalog(args.into());
            }
            "batch" => break Action::Batch(rest[verb.len()..].trim_start().to_owned()),
            "workflow" => break Action::Workflow(rest[verb.len()..].trim().to_owned()),
            "improve" | "rollback" => {
                let (name, script) = rest[verb.len()..]
                    .trim_start()
                    .split_once(char::is_whitespace)
                    .context("expected workflow name and body or version")?;
                break Action::Improve(name.into(), script.trim_start().into(), verb == "rollback");
            }
            "js" => {
                let code = rest[2..].trim_start();
                ensure!(!code.is_empty(), "expected JavaScript");
                break Action::Execute(Source::Js(code.into()), Display::Text, false);
            }
            "let" => {
                let (name, value) = args.split_once('=').context("expected let name=value")?;
                ensure!(
                    tail.is_empty()
                        && name.starts_with(|c: char| c.is_ascii_lowercase())
                        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                        && !name
                            .strip_prefix('r')
                            .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
                        && std::env::var_os(name).is_none()
                        && !value.contains('\0'),
                    "invalid or reserved variable"
                );
                break Action::Set(name.into(), value.into());
            }
            "read" => {
                ensure!(tail.is_empty() && !args.is_empty(), "expected read PATH");
                break Action::Execute(Source::File(args.into()), Display::Text, false);
            }
            "replace" => {
                let (source, tag) = args
                    .split_once(" <<")
                    .context("expected replace rN:start-end <<'TAG'")?;
                let tag = tag
                    .strip_prefix('\'')
                    .and_then(|v| v.strip_suffix('\''))
                    .context("quote the delimiter")?;
                ensure!(
                    !tag.is_empty() && tag.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
                    "invalid delimiter"
                );
                let text = tail.strip_suffix(tag).context("missing delimiter")?;
                ensure!(
                    (text.is_empty() || text.ends_with('\n')) && !text.lines().any(|l| l == tag),
                    "invalid delimiter placement"
                );
                break Action::Replace(source.into(), text.into());
            }
            "quiet" | "bg" | "run" => {
                let cmd = rest[verb.len()..].trim_start();
                ensure!(!cmd.is_empty(), "missing command");
                let mode = if verb == "quiet" {
                    Display::Quiet
                } else {
                    Display::Text
                };
                break Action::Execute(Source::Bash(cmd.into()), mode, verb == "bg");
            }
            "again" | "recall" | "await" | "delta" => {
                ensure!(tail.is_empty(), "unexpected text after {verb}");
                if verb == "again" {
                    break again(args, history)?;
                }
                if verb == "await" {
                    break Action::Wait(args.into());
                }
                if verb == "delta" {
                    ensure!(!args.contains(char::is_whitespace), "expected delta rN");
                    break again(&format!("{args} --delta"), history)?;
                }
                changes["recall"] = json!(args);
                break Action::Memory;
            }
            "answer" => {
                let text = rest["answer".len()..].trim();
                ensure!(
                    !text.is_empty() && pins.is_empty() && forget.is_empty(),
                    "expected standalone answer"
                );
                break Action::Answer(text.to_owned());
            }
            _ => break Action::Execute(Source::Bash(rest.into()), Display::Text, false),
        }
        rest = tail.trim_start();
    };
    if !pins.is_empty() {
        changes["remember"] = json!(pins);
    }
    if !forget.is_empty() {
        changes["forget"] = json!(forget);
    }
    Ok((action, changes))
}

pub fn answer_text(text: &str) -> Option<&str> {
    let s = text.trim_start();
    if let Some(body) = s
        .strip_prefix("answer")
        .and_then(|s| s.strip_prefix(char::is_whitespace))
    {
        return Some(body.trim_start());
    }
    if matches!(s.split_whitespace().next(), Some("replace" | "js" | "run")) {
        return None;
    }
    s.match_indices('\n').find_map(|(i, _)| {
        s[i + 1..]
            .trim_start()
            .strip_prefix("answer")?
            .strip_prefix(char::is_whitespace)
            .map(str::trim_start)
    })
}
