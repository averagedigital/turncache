use std::{fs, os::unix::fs::PermissionsExt, process::Command};

fn invoke(name: &str, mode: &str) -> std::process::Output {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(name);
    fs::write(&path, r#"#!/bin/sh
set -eu
test -z "${OPENAI_API_KEY-}${ANTHROPIC_API_KEY-}${TURNCACHE_API_KEY-}"
case "$*" in

  *"auth status"*) printf '{"loggedIn":true,"authMethod":"%s","apiProvider":"firstParty","subscriptionType":"max"}' "$(cat "$(dirname "$0")/mode")"; exit 0;;
esac
test "$(cat "$(dirname "$0")/mode")" != api_key || exit 11
/usr/bin/grep -q 'fruit'
case "$*" in
  *--strict-mcp-config*--tools*) ;;
  *) exit 12;;
esac
case "$*" in
  *) echo '{"type":"result","is_error":false,"result":"answer apple","usage":{"input_tokens":11,"output_tokens":2}}';;
esac
"#).unwrap();
    fs::write(dir.path().join("mode"), mode).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    Command::new(env!("CARGO_BIN_EXE_turncache"))
        .env("HOME", dir.path())
        .env("PATH", format!("{}:/usr/bin:/bin", dir.path().display()))
        .env("TURNCACHE_API_KEY", "unused")
        .env("OPENAI_API_KEY", "unused")
        .env("ANTHROPIC_API_KEY", "unused")
        .args(["--provider", name, "fruit"])
        .output()
        .unwrap()
}

#[test]
fn subscriptions_use_cli_login_and_report_usage() {
    {
        let out = invoke("claude", "claude.ai");
        assert!(out.status.success(), "{out:?}");
        assert_eq!(out.stdout, b"apple\n");
        assert!(String::from_utf8_lossy(&out.stderr).contains("input_tokens=11 output_tokens=2"));
    }
}

#[test]
fn api_key_login_is_rejected_before_inference() {
    {
        let out = invoke("claude", "api_key");
        assert!(!out.status.success());
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("subscription login required"),
            "{out:?}"
        );
    }
}

#[test]
fn chatgpt_requires_own_login_and_rejects_custom_destinations() {
    let dir = tempfile::tempdir().unwrap();
    for extra in [
        vec![],
        vec!["--endpoint", "https://example.invalid/v1/responses"],
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_turncache"))
            .env("HOME", dir.path())
            .env("TURNCACHE_API_KEY", "unused")
            .args(["--provider", "chatgpt", "--model", "test"])
            .args(&extra)
            .arg("fruit")
            .output()
            .unwrap();
        assert!(!out.status.success());
        let msg = String::from_utf8_lossy(&out.stderr);
        assert!(
            msg.contains(if extra.is_empty() {
                "turncache login"
            } else {
                "--endpoint"
            }),
            "{msg}"
        );
    }
}

#[test]
fn login_ignores_wrong_state_and_stops_on_denial() {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpStream;
    use std::process::Stdio;
    let tmp = tempfile::tempdir().unwrap();
    let launcher = tmp.path().join(if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    });
    fs::write(
        &launcher,
        r#"#!/bin/sh
printf '%s' "$1" > "$HOME/opened"
"#,
    )
    .unwrap();
    fs::set_permissions(launcher, fs::Permissions::from_mode(0o700)).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_turncache"))
        .arg("login")
        .env("PATH", tmp.path())
        .env("HOME", tmp.path())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
    let url = reqwest::Url::parse(&lines.nth(1).unwrap().unwrap()).unwrap();
    assert_eq!(url.host_str(), Some("auth.openai.com"));
    let params: std::collections::HashMap<_, _> = url.query_pairs().collect();
    assert_eq!(params["code_challenge_method"], "S256");
    assert!(params["scope"].contains("chatgpt.tokens.use.direct"));
    let redirect = reqwest::Url::parse(&params["redirect_uri"]).unwrap();
    for state in ["wrong", &params["state"]] {
        let mut socket = TcpStream::connect(("127.0.0.1", redirect.port().unwrap())).unwrap();
        write!(
            socket,
            "GET /auth/callback?error=access_denied&state={state} HTTP/1.1\r\n\r\n"
        )
        .unwrap();
        let mut line = String::new();
        BufReader::new(socket).read_line(&mut line).unwrap();
        if state == "wrong" {
            assert!(line.contains("400"));
        }
    }
    assert!(!child.wait().unwrap().success());
    assert!(lines.any(|l| l.unwrap().contains("authorization denied")));
    assert!(!tmp.path().join(".local/share/turncache/auth.json").exists());
    assert_eq!(
        fs::read_to_string(tmp.path().join("opened")).unwrap(),
        url.as_str()
    );
}
