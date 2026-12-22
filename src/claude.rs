use crate::ui::Ui;
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::{
    io::{Read, Seek, Write},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

pub fn request(
    model: Option<&str>,
    system: &str,
    prompt: &str,
    ui: &mut Ui,
    started: &mut Option<Instant>,
) -> Result<(String, Value)> {
    let dir = tempfile::tempdir()?;
    let command = || {
        let mut c = Command::new("claude");
        c.current_dir(dir.path())
            .args(["--setting-sources", ""])
            .env_clear();
        for k in [
            "HOME",
            "PATH",
            "USER",
            "TMPDIR",
            "LANG",
            "CLAUDE_CONFIG_DIR",
        ] {
            if let Some(v) = std::env::var_os(k) {
                c.env(k, v);
            }
        }
        c
    };
    let status = command()
        .args(["auth", "status", "--json"])
        .output()
        .context("install Claude Code and run claude auth login")?;
    let auth: Value =
        serde_json::from_slice(&status.stdout).context("cannot read Claude login status")?;
    ensure!(
        status.status.success()
            && auth["loggedIn"] == true
            && auth["authMethod"] == "claude.ai"
            && auth["apiProvider"] == "firstParty"
            && matches!(
                auth["subscriptionType"].as_str(),
                Some("pro" | "max" | "team" | "enterprise" | "ultra")
            ),
        "Claude subscription login required: run claude auth login"
    );
    let mut input = tempfile::tempfile()?;
    input.write_all(prompt.as_bytes())?;
    input.rewind()?;
    let mut output = tempfile::tempfile()?;
    let mut c = command();
    c.args([
        "-p",
        "--output-format",
        "json",
        "--strict-mcp-config",
        "--tools",
        "",
        "--disable-slash-commands",
        "--no-session-persistence",
        "--system-prompt",
        system,
    ]);
    if let Some(m) = model {
        c.args(["--model", m]);
    }
    let mut child = c
        .stdin(input)
        .stdout(output.try_clone()?)
        .stderr(Stdio::null())
        .spawn()?;
    let start = Instant::now();
    *started = Some(start);
    loop {
        if let Some(status) = child.try_wait()? {
            ensure!(
                status.success(),
                "Claude Code failed ({status}), check login and usage limits"
            );
            break;
        }
        let check = ui.tick(Duration::from_millis(32));
        if check.is_err() || start.elapsed() > Duration::from_secs(180) {
            let _ = child.kill();
            child.wait()?;
            check?;
            bail!("Claude request timed out")
        }
    }
    output.rewind()?;
    let v: Value = serde_json::from_reader(output.take(8 * 1024 * 1024))?;
    ensure!(
        v["type"] == "result" && v["is_error"] == false,
        "Claude returned an error"
    );
    let mut usage = v["usage"].clone();
    if let Some(models) = v["modelUsage"].as_object()
        && models.len() == 1
        && usage.is_object()
    {
        usage["reported_model"] = serde_json::to_value(models.keys().next())?;
    }
    Ok((
        v["result"]
            .as_str()
            .context("missing Claude response")?
            .to_owned(),
        usage,
    ))
}
