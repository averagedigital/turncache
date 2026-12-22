use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::thread;

fn run(actions: Vec<&'static str>, approvals: &str) -> (std::process::Output, Vec<String>) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("demo.txt"), "alpha\nbeta\ngamma\n").unwrap();
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!(
        "http://{}/v1/chat/completions",
        server.local_addr().unwrap()
    );
    let mut child = Command::new(env!("CARGO_BIN_EXE_turncache"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .args(["--endpoint", &endpoint, "--model", "test", "find the fruit"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(approvals.as_bytes())
        .unwrap();
    let expected = actions.len();
    let (sent, received) = std::sync::mpsc::channel();
    let handle = thread::spawn(move || {
        let mut prompts = vec![];
        for action in actions {
            let (mut socket, _) = server.accept().unwrap();
            socket
                .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(&socket);
            let mut len = None;
            for line in reader.by_ref().lines() {
                let line = line.unwrap();
                if line.is_empty() {
                    break;
                }
                if let Some(size) = line.to_lowercase().strip_prefix("content-length: ") {
                    len = Some(size.parse::<usize>().unwrap());
                }
            }
            let mut body = vec![0; len.unwrap()];
            reader.read_exact(&mut body).unwrap();
            let request: Value = serde_json::from_slice(&body).unwrap();
            prompts.push(
                request["messages"][1]["content"]
                    .as_str()
                    .unwrap()
                    .to_owned(),
            );
            sent.send(()).unwrap();
            let response = json!({"choices":[{"message":{"content":action}}]}).to_string();
            write!(socket,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{}",response.len(),response).unwrap();
        }
        prompts
    });
    let output = child.wait_with_output().unwrap();
    if received.try_iter().count() != expected {
        panic!("unexpected failure: {output:?}");
    }
    (output, handle.join().unwrap())
}

#[test]
fn shell_memory_and_recall_reach_the_model() {
    let (out, p) = run(
        vec![
            "printf 'pear\\napple\\n'",
            "remember r1:2-2 --ttl 1\necho lemon",
            "recall r1:1-1",
            "answer pear",
        ],
        "y\ny\n",
    );
    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout, b"pear\n");
    let events = String::from_utf8_lossy(&out.stderr);
    assert!(events.contains("remember=1") && events.contains("recall=r1:1-1"));
    assert!(!events.contains("text="));
    let state: Value = serde_json::from_str(&p[2]).unwrap();
    assert_eq!(state["catalog"][1]["command"], "echo lemon");
    let p = p
        .iter()
        .map(|text| {
            let state: Value = serde_json::from_str(text).unwrap();
            json!([state["memory"], state["outputs"]]).to_string()
        })
        .collect::<Vec<_>>();
    assert!(p[1].contains("pear") && p[1].contains("apple"));
    assert!(p[2].contains("apple") && p[2].contains("lemon") && !p[2].contains("pear"));
    assert!(p[3].contains("pear") && !p[3].contains("apple") && !p[3].contains("lemon"));
}
#[test]
fn refused_command_stops() {
    let (out, _) = run(vec!["echo denied"], "n\n");
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("declined"));
}

#[test]
fn memory_only_actions_do_not_require_a_shell() {
    let (out, p) = run(vec!["note purple", "forget m1", "answer done"], "");
    assert!(out.status.success());
    assert!(p[1].contains("purple") && !p[2].contains("purple"));
}

#[test]
fn rerun_and_edit_create_new_results_and_preserve_the_snapshot() {
    let (out, p) = run(
        vec![
            "echo fox",
            "again r1",
            "again r2 s/x/g/",
            "recall r1",
            "answer fox",
        ],
        "y\ny\ny\n",
    );
    assert!(out.status.success(), "{out:?}");
    assert!(p[2].contains("fox") && p[2].contains("r2"));
    assert!(p[3].contains("fog") && p[3].contains("r3"));
    let state: Value = serde_json::from_str(&p[4]).unwrap();
    assert_eq!(state["catalog"][2]["command"], "echo fog");
    assert_eq!(state["outputs"], json!([{"source":"r1","text":"fox\n"}]));
    let events = String::from_utf8_lossy(&out.stderr);
    assert_eq!(events.matches("echo fox").count(), 2);
    assert!(events.contains("echo fog"));
}

#[test]
fn invalid_command_edits_never_reach_shell() {
    for change in [
        "again r99",
        "again r1 s/z/y/",
        "again r1 s/o/y/",
        "again r1 s//y/",
    ] {
        let (out, _) = run(vec!["echo foo", change], "y\n");
        assert!(!out.status.success());
        assert_eq!(
            String::from_utf8_lossy(&out.stderr)
                .matches("[y/N]")
                .count(),
            1
        );
    }
}

fn state(p: &str) -> Value {
    serde_json::from_str(p).unwrap()
}

#[test]
fn quiet_large_output_is_a_session_file() {
    let (out, p) = run(
        vec![
            "quiet yes hello | head -n 900000; exit 7",
            "tail -1 \"$r1\"; echo \"$r1\"",
            "recall r1:2-2",
            "answer done",
        ],
        "y\ny\n",
    );
    assert!(out.status.success(), "{out:?}");
    let s = state(&p[1]);
    let r = &s["catalog"][0];
    assert_eq!(r["lines"], 900000);
    assert_eq!(r["bytes"], 5400000);
    assert_eq!(r["exit"], 7);
    assert!(r["ms"].is_number() && s["outputs"] == json!([]));
    let s = state(&p[2]);
    let text = s["outputs"][0]["text"].as_str().unwrap();
    let file = text.strip_prefix("hello\n").unwrap().trim();
    assert!(file.ends_with("/r1") && !std::path::Path::new(file).exists());
    assert_eq!(state(&p[3])["outputs"][0]["text"], "hello\n");
}

#[test]
fn variables_are_literal_and_delta_keeps_the_complete_result() {
    let (out, p) = run(
        vec![
            "let target=demo.txt",
            "cat \"$target\"",
            "printf 'alpha\\nnew\\ngamma\\n' > demo.txt",
            "again r1 --delta",
            "cat \"$r3\"",
            "let value=$(echo executed)",
            "echo \"$value\"",
            "answer ok",
        ],
        "y\ny\ny\ny\ny\n",
    );
    assert!(out.status.success(), "{out:?}");
    let s = state(&p[4]);
    let delta = s["outputs"][0]["text"].as_str().unwrap();
    assert!(
        delta.contains("-beta") && delta.contains("+new") && !delta.contains("alpha"),
        "{delta}"
    );
    assert_eq!(state(&p[5])["outputs"][0]["text"], "alpha\nnew\ngamma\n");
    assert_eq!(state(&p[7])["outputs"][0]["text"], "$(echo executed)\n");
}

#[test]
fn async_output_is_addressable_after_wait() {
    let (out, p) = run(
        vec![
            "bg sleep 0.1; echo ready; exit 5",
            "echo foreground",
            "await j1",
            "answer done",
        ],
        "y\ny\n",
    );
    assert!(out.status.success(), "{out:?}");
    assert!(p[1].contains("j1"));
    let s = state(&p[3]);
    assert!(
        s["catalog"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["job"] == "j1" && r["exit"] == 5)
    );
    assert!(
        s["outputs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["text"] == "ready\n")
    );
}

#[test]
fn replace_uses_original_lines_and_delta_uses_original_snapshot() {
    let (out, p) = run(
        vec![
            "read demo.txt",
            "replace r1:2-2 <<'EOF'\nnew\nEOF",
            "delta r1",
            "cat demo.txt",
            "answer done",
        ],
        "y\ny\ny\ny\n",
    );
    assert!(out.status.success(), "{out:?}");
    let s = state(&p[3]);
    let diff = s["outputs"][0]["text"].as_str().unwrap();
    assert!(diff.contains("-beta") && diff.contains("+new"));
    assert_eq!(state(&p[4])["outputs"][0]["text"], "alpha\nnew\ngamma\n");
}

#[test]
fn stale_edits_fail_closed() {
    let (out, _) = run(
        vec![
            "read demo.txt",
            "echo changed > demo.txt",
            "replace r1:1-1 <<'EOF'\nwrong\nEOF",
        ],
        "y\ny\ny\n",
    );
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("file changed"),
        "{out:?}"
    );
}

#[test]
fn interactive_session_can_be_saved_and_resumed_without_a_provider() {
    let dir = tempfile::tempdir().unwrap();
    let run_ui = |commands: &str| {
        let mut child = Command::new(env!("CARGO_BIN_EXE_turncache"))
            .current_dir(dir.path())
            .env("HOME", dir.path())
            .env_remove("TURNCACHE_MODEL")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(commands.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let first =
        run_ui("/help\n/exec quiet echo mango\ny\n/exec remember r1:1-1\n/save demo\n/quit\n");
    assert!(first.contains("/jobs") && first.contains("demo"), "{first}");
    let second = run_ui("/sessions\n/resume demo\n/logs r1\n/memory\n/exec again r1\ny\n/quit\n");
    assert!(
        second.contains("mango") && second.contains("m1") && second.contains("r2"),
        "{second}"
    );
}

#[test]
fn unfinished_job_is_terminated_on_exit() {
    let (out, p) = run(vec!["bg sleep 60", "answer done"], "y\n");
    assert!(out.status.success(), "{out:?}");
    let pid = state(&p[1])["jobs"]["j1"]["pid"].as_u64().unwrap();
    assert!(
        !Command::new("/bin/kill")
            .args(["-0", &pid.to_string()])
            .output()
            .unwrap()
            .status
            .success()
    );
}

#[test]
fn interactive_errors_recover_without_losing_state() {
    let dir = tempfile::tempdir().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_turncache"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env("NO_COLOR", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"/exec note keep\n/exec echo unsafe\nn\n/memory\n/quit\n")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let screen = String::from_utf8(out.stdout).unwrap();
    assert!(
        screen.contains("declined") && screen.contains("keep") && !screen.contains('\x1b'),
        "{screen}"
    );
}

#[test]
fn edit_success_is_visible_for_one_turn() {
    let (out, p) = run(
        vec![
            "read demo.txt",
            "replace r1:1-1 <<'END'\nx\nEND",
            "note complete",
            "answer ok",
        ],
        "y\ny\n",
    );
    assert!(out.status.success());
    assert_eq!(state(&p[2])["outputs"][0]["edited"], "r1:1-1");
    assert_eq!(state(&p[2])["outputs"][0]["path"], "demo.txt");
    assert_eq!(state(&p[3])["outputs"], json!([]));
}

fn terminal(home: &std::path::Path, script: &str, flags: &[&str]) -> std::process::Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_turncache"))
        .current_dir(home)
        .env("HOME", home)
        .args(flags)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(script.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

#[test]
fn local_operations_preserve_ttl_and_await_prints_output() {
    let dir = tempfile::tempdir().unwrap();
    let out = terminal(
        dir.path(),
        "/exec quiet echo pears\ny\n/exec remember r1 --ttl 1\n/exec let sample=orange\n/memory\n/exec bg echo blue\ny\n/exec await j1\n/quit\n",
        &[],
    );
    let s = String::from_utf8_lossy(&out.stdout);
    assert!(
        s.contains("\"remaining\": 1") && s.lines().any(|l| l == "blue"),
        "{s}"
    );
}

#[test]
fn batch_uses_earlier_outputs_in_same_model_turn() {
    let (out, p) = run(
        vec![
            "batch\nquiet printf 'pear'\ncat \"$r1\"\necho apple",
            "answer done",
        ],
        "y\ny\ny\n",
    );
    assert!(out.status.success(), "{out:?}");
    let s = state(&p[1]);
    assert_eq!(s["catalog"].as_array().unwrap().len(), 3);
    assert_eq!(
        s["outputs"],
        json!([{"source":"r2","text":"pear"},{"source":"r3","text":"apple\n"}])
    );
}

#[test]
fn autonomous_workflows_are_versioned_and_scoped() {
    let a = tempfile::tempdir().unwrap();
    let out = terminal(
        a.path(),
        "/exec improve check echo red\n/exec improve check echo green\n/exec workflow check\n/exec rollback check 1\n/quit\n",
        &["--autonomous"],
    );
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.lines().any(|l| l == "green") && !text.contains("[y/N]"),
        "{text}"
    );
    let out = terminal(a.path(), "/exec workflow check\ny\n/quit\n", &[]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("[y/N]") && text.lines().any(|l| l == "red"),
        "{text}"
    );
    let out = terminal(
        a.path(),
        "/exec improve ../bad echo hello\n/exec improve loop workflow loop\n/quit\n",
        &["--autonomous"],
    );
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(text.matches("Error").count(), 2, "{text}");
}

#[test]
fn batch_continues_after_failure_and_preserves_exit_codes() {
    let (out, p) = run(vec!["batch\nexit 3\necho next", "answer done"], "y\ny\n");
    assert!(out.status.success());
    assert_eq!(state(&p[1])["catalog"][0]["exit"], 3);
    assert_eq!(state(&p[1])["catalog"][1]["exit"], 0);
}

#[test]
fn javascript_batches_share_one_process_and_handle_quotes() {
    if Command::new("node").arg("--version").output().is_err() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let out = terminal(
        dir.path(),
        "/exec js console.log(['printf a','printf b'].map(sh).join('-'))\n/quit\n",
        &["--autonomous"],
    );
    assert!(
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .any(|s| s == "a-b"),
        "{out:?}"
    );
}

#[test]
fn command_catalog_shows_javascript_source() {
    if Command::new("node").arg("--version").output().is_err() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let out = terminal(
        dir.path(),
        "/exec js console.log(7)\n/history\n/quit\n",
        &["--autonomous"],
    );
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("js console.log(7)"), "{text}");
}

#[test]
fn interactive_workflow_prints_visible_output() {
    let dir = tempfile::tempdir().unwrap();
    let out = terminal(
        dir.path(),
        "/exec improve check echo red\n/exec workflow check\n/quit\n",
        &["--autonomous"],
    );
    assert!(
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .any(|line| line == "red")
    );
}

#[test]
fn responses_sends_stateless_input_and_reads_message_after_reasoning() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}/v1/responses", listener.local_addr().unwrap());
    let home = tempfile::tempdir().unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_turncache"))
        .env("HOME", home.path())
        .args(["--endpoint", &endpoint, "--model", "test", "fruit"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let (mut socket, _) = listener.accept().unwrap();
    let mut reader = BufReader::new(&socket);
    let headers: Vec<_> = reader
        .by_ref()
        .lines()
        .map(Result::unwrap)
        .take_while(|s| !s.is_empty())
        .collect();
    let len = headers
        .iter()
        .find_map(|s| {
            s.to_lowercase()
                .strip_prefix("content-length: ")
                .map(|n| n.parse::<usize>().unwrap())
        })
        .unwrap();
    let mut buf = vec![0; len];
    reader.read_exact(&mut buf).unwrap();
    let body: Value = serde_json::from_slice(&buf).unwrap();
    let reply=json!({"status":"completed","output":[{"type":"reasoning"},{"type":"message","content":[{"type":"output_text","text":"answer apple"}]}],"usage":{"input_tokens":11,"output_tokens":2,"input_tokens_details":{"cached_tokens":7}}}).to_string();
    write!(
        socket,
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
        reply.len(),
        reply
    )
    .unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(body["store"], false);
    assert!(body["instructions"].is_string());
    assert!(
        body["input"][0]["content"]
            .as_str()
            .unwrap()
            .contains("fruit")
    );
    assert_eq!(out.stdout, b"apple\n");
    assert!(String::from_utf8_lossy(&out.stderr).contains("input_tokens=11 output_tokens=2"));
    let sessions = metrics(home.path());
    assert_eq!(sessions.len(), 1);
    let events = &sessions[0];
    assert_eq!(events[0]["version"], env!("CARGO_PKG_VERSION"));
    assert!(events[0]["build"].as_str().is_some_and(|s| !s.is_empty()));
    let call = events.iter().find(|e| e["event"] == "call").unwrap();
    assert_eq!(call["model"], "test");
    assert_eq!(call["cached_tokens"], 7);
    assert_eq!(call["input_tokens"], 11);
    assert_eq!(call["output_tokens"], 2);
    assert_eq!(
        call["context_bytes"],
        body["input"][0]["content"].as_str().unwrap().len()
    );
    let end = events.last().unwrap();
    assert_eq!(end["calls"], 1);
    assert_eq!(end["cached_tokens"], 7);
    assert!(end["wall_ms"].is_u64());
    let log = serde_json::to_string(&events).unwrap();
    for secret in ["fruit", "apple", "127.0.0.1", home.path().to_str().unwrap()] {
        assert!(!log.contains(secret));
    }
}

#[test]
fn signed_in_launch_uses_chatgpt_unless_endpoint_is_explicit() {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join(".local/share/turncache");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("auth.json"), "{}").unwrap();
    let out = terminal(home.path(), "/status\n/exit\n", &["--model", "example"]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("ChatGPT") && !text.contains("127.0.0.1") && !text.contains("Error"),
        "{text}"
    );
    let out = terminal(
        home.path(),
        "/usage\n/exit\n",
        &[
            "--endpoint",
            "http://localhost:9000/v1/responses",
            "--model",
            "local",
        ],
    );
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("localhost:9000") && !text.contains("Error"),
        "{text}"
    );
}

fn metrics(home: &std::path::Path) -> Vec<Vec<Value>> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::read_dir(home.join(".local/share/turncache/.metrics"))
        .unwrap()
        .map(|f| {
            let p = f.unwrap().path();
            assert_eq!(p.extension().unwrap(), "jsonl");
            assert_eq!(
                std::fs::metadata(&p).unwrap().permissions().mode() & 0o077,
                0
            );
            std::fs::read_to_string(p)
                .unwrap()
                .lines()
                .map(|l| serde_json::from_str(l).unwrap())
                .collect()
        })
        .collect()
}

#[test]
fn metrics_rotate_on_new_and_resume_without_recounting_history() {
    let home = tempfile::tempdir().unwrap();
    let out = terminal(
        home.path(),
        "/exec quiet echo private-marker\n/exec again r1\n/exec delta r1\n/exec recall r1\n/metrics\n/save demo\n/new\n/resume demo\n/exec again r1\n/quit\n",
        &["--autonomous"],
    );
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && text.contains("replays") && !text.contains("Error"),
        "{text}"
    );
    let sessions = metrics(home.path());
    assert_eq!(sessions.len(), 3);
    let mut totals: Vec<_> = sessions
        .iter()
        .map(|events| {
            assert_eq!(events[0]["event"], "start");
            assert!(
                !serde_json::to_string(events)
                    .unwrap()
                    .contains("private-marker")
            );
            let end = events.last().unwrap();
            assert_eq!(end["event"], "end");
            assert_eq!(end["calls"], 0);
            (
                end["replays"].as_u64().unwrap(),
                end["recalls"].as_u64().unwrap(),
            )
        })
        .collect();
    totals.sort();
    assert_eq!(totals, [(0, 0), (1, 0), (2, 1)]);
}

#[test]
fn no_model_is_not_an_inference_attempt() {
    let home = tempfile::tempdir().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_turncache"))
        .env("HOME", home.path())
        .env_remove("TURNCACHE_MODEL")
        .arg("hello")
        .output()
        .unwrap();
    assert!(!out.status.success());
    let events = metrics(home.path());
    let end = events[0].last().unwrap();
    assert_eq!(end["reason"], "error");
    assert_eq!(end["calls"], 0);
}

#[test]
fn disconnected_stream_retains_full_answer_without_executing_partial_actions() {
    let home = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}/v1/responses", listener.local_addr().unwrap());
    let partial = format!("answer BEGIN {} END", "я".repeat(5000));
    let expected = partial[7..].to_string();
    let worker = thread::spawn(move || {
        for text in [partial, "touch unexpected".to_string()] {
            let (mut socket, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(&socket);
            let len = reader
                .by_ref()
                .lines()
                .map(Result::unwrap)
                .take_while(|s| !s.is_empty())
                .filter_map(|s| {
                    s.to_lowercase()
                        .strip_prefix("content-length: ")
                        .map(|n| n.parse::<usize>().unwrap())
                })
                .last()
                .unwrap();
            reader.read_exact(&mut vec![0; len]).unwrap();
            let event = json!({"type":"response.output_text.delta","delta":text});
            write!(socket,"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: 90000\r\nConnection: close\r\n\r\ndata: {event}\n\n").unwrap();
        }
    });
    let out = terminal(
        home.path(),
        "first\nsecond\n/save rescue\n/quit\n",
        &["--endpoint", &endpoint, "--model", "test", "--autonomous"],
    );
    worker.join().unwrap();
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(
        stdout.contains(&expected) && stdout.contains("Incomplete"),
        "missing partial answer"
    );
    assert!(!home.path().join("unexpected").exists());
    let saved = std::fs::read_to_string(
        home.path()
            .join(".local/share/turncache/rescue/history.json"),
    )
    .unwrap();
    assert!(saved.contains(&expected));
}

#[test]
fn mixed_answer_is_never_executed_as_a_shell_command() {
    let (out, _) = run(
        vec!["note test\necho unwanted\nanswer # Report\nbody"],
        "y\n",
    );
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("Report"));
    assert!(!String::from_utf8_lossy(&out.stderr).contains("[y/N]"));
}

#[test]
fn interactive_autosave_survives_restart_and_keeps_results() {
    let home = tempfile::tempdir().unwrap();
    let first = terminal(
        home.path(),
        "/exec quiet echo mango\n/exec remember r1:1-1\n/quit\n",
        &["--autonomous"],
    );
    assert!(first.status.success());
    let listing = terminal(home.path(), "/sessions\n/quit\n", &[]);
    let stdout = String::from_utf8(listing.stdout).unwrap();
    let name = stdout
        .lines()
        .find(|line| line.starts_with("auto-"))
        .expect("no automatic session");
    assert!(
        home.path()
            .join(".local/share/turncache")
            .join(name)
            .join("r1")
            .metadata()
            .unwrap()
            .permissions()
            .readonly()
    );
    let restored = terminal(
        home.path(),
        &format!("/resume {name}\n/history r1\n/logs r1\n/memory\n/quit\n"),
        &[],
    );
    let text = String::from_utf8(restored.stdout).unwrap();
    assert!(
        text.contains("echo mango") && text.matches("mango").count() >= 3,
        "{text}"
    );
}

#[test]
fn crash_during_stream_recovers_text_but_never_runs_it() {
    use std::time::{Duration, Instant};
    let home = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = format!("http://{}/v1/responses", listener.local_addr().unwrap());
    let mut child = Command::new(env!("CARGO_BIN_EXE_turncache"))
        .current_dir(home.path())
        .env("HOME", home.path())
        .args(["--endpoint", &endpoint, "--model", "test", "--autonomous"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    child.stdin.as_mut().unwrap().write_all(b"audit\n").unwrap();
    let start = Instant::now();
    let mut socket = loop {
        if let Ok((socket, _)) = listener.accept() {
            break socket;
        }
        assert!(start.elapsed() < Duration::from_secs(5));
        thread::sleep(Duration::from_millis(10));
    };
    socket
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let mut request = [0; 4096];
    assert!(socket.read(&mut request).unwrap() > 0);
    let event = json!({"type":"response.output_text.delta","delta":"answer recovered draft"});
    write!(socket,"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: 90000\r\n\r\ndata: {event}\n\n").unwrap();
    let root = home.path().join(".local/share/turncache");
    let name = loop {
        if let Some(dir) = std::fs::read_dir(&root).unwrap().flatten().find(|e| {
            e.file_name().to_string_lossy().starts_with("auto-")
                && std::fs::read_to_string(e.path().join("checkpoint"))
                    .unwrap_or_default()
                    .contains("recovered draft")
        }) {
            break dir.file_name().into_string().unwrap();
        }
        if start.elapsed() > Duration::from_secs(5) {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("draft never reached disk");
        }
        thread::sleep(Duration::from_millis(10));
    };
    child.kill().unwrap();
    child.wait().unwrap();
    let out = terminal(
        home.path(),
        &format!("/resume {name}\n/save recovered\n/quit\n"),
        &[],
    );
    assert!(out.status.success());
    let history = std::fs::read_to_string(root.join("recovered/history.json")).unwrap();
    assert!(history.contains("recovered draft") && history.contains("Incomplete"));
}

#[test]
fn shell_and_answer_in_one_reply_is_rejected_before_approval() {
    for reply in [
        "echo unwanted\nanswer # Report\nbody",
        "note x\necho unwanted\nanswer\n# Report",
    ] {
        let (out, _) = run(vec![reply], "n\n");
        assert!(!out.status.success());
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains("Report") && !err.contains("[y/N]"), "{err}");
    }
}

#[test]
fn switching_saved_projects_changes_directory_without_confirming_navigation() {
    let home = tempfile::tempdir().unwrap();
    let other = home.path().join("second");
    std::fs::create_dir(&other).unwrap();
    terminal(
        home.path(),
        "/exec quiet echo mango\n/save original\n/quit\n",
        &["--autonomous"],
    );
    let mut child = Command::new(env!("CARGO_BIN_EXE_turncache"))
        .current_dir(&other)
        .env("HOME", home.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(
            b"/exec pwd\ny\n/resume original\n/exec pwd\ny\n/resume original\n/logs r1\n/quit\n",
        )
        .unwrap();
    let text = String::from_utf8(child.wait_with_output().unwrap().stdout).unwrap();
    assert!(
        !text.contains("Switch project")
            && !text.contains("Switch sessions")
            && text.matches("[y/N]").count() == 2
            && text.contains("mango"),
        "{text}"
    );
    assert!(
        text.lines()
            .any(|s| s == other.canonicalize().unwrap().to_string_lossy())
    );
    assert!(
        text.lines()
            .any(|s| s == home.path().canonicalize().unwrap().to_string_lossy())
    );
}

#[test]
fn parallel_overlaps_in_order_and_handles_failure() {
    let (out, p) = run(
        vec![
            "parallel\nfor i in {1..100}; do if test -f flag; then echo first; exit 0; fi; sleep .01; done; exit 9\ntouch flag; echo second; exit 7\nquiet echo hidden",
            "answer done",
        ],
        "y\ny\ny\n",
    );
    assert!(out.status.success(), "{out:?}");
    let v = state(&p[1]);
    assert_eq!(
        v["outputs"],
        json!([{"source":"r1","text":"first\n"},{"source":"r2","text":"second\n"}])
    );
    assert_eq!(v["catalog"][1]["exit"], 7);
    assert_eq!(v["catalog"][2]["id"], "r3");
    assert!(!p[1].contains("hidden"));
}

#[test]
fn parallel_approves_the_entire_group_before_spawning() {
    let home = tempfile::tempdir().unwrap();
    let out = terminal(home.path(), "/exec parallel touch marker\nn\n/quit\n", &[]);
    assert!(!home.path().join("marker").exists());
    assert!(!String::from_utf8_lossy(&out.stdout).contains("r1  ·"));
    let (out, _) = run(vec!["parallel\necho first\necho second"], "y\nn\n");
    assert!(!out.status.success() && !String::from_utf8_lossy(&out.stderr).contains("r1  ·"));
}

#[test]
fn signal_and_binary_outputs_keep_ids_and_are_reusable() {
    let (out, p) = run(
        vec![
            "printf 'before\\n'; kill -TERM $$",
            "printf '\\377'",
            "wc -c < \"$r2\"; cat \"$r1\"",
            "catalog r1",
            "answer done",
        ],
        "y\ny\ny\n",
    );
    assert!(out.status.success(), "{out:?}");
    assert_eq!(state(&p[1])["catalog"][0]["signal"], 15);
    assert!(state(&p[2])["catalog"][1]["display_error"].is_string());
    let v = state(&p[3]);
    assert_eq!(
        v["outputs"][0]["text"].as_str().unwrap().trim(),
        "1\nbefore"
    );
    assert_eq!(state(&p[4])["outputs"][0]["catalog"][0]["id"], "r1");
}

#[test]
fn local_catalog_shows_requested_page_without_model() {
    let home = tempfile::tempdir().unwrap();
    let out = terminal(
        home.path(),
        "/exec quiet echo mango\n/exec catalog r1\n/quit\n",
        &["--autonomous"],
    );
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("\"id\": \"r1\""), "{text}");
}

#[test]
fn archived_failure_in_a_large_quiet_batch_remains_visible() {
    let (out, p) = run(
        vec![
            "batch\nquiet exit 7\nquiet :\nquiet :\nquiet :\nquiet :\nquiet :\nquiet :\nquiet :\nquiet :\nquiet :\nquiet :\nquiet :\nquiet :\nquiet :\nquiet :\nquiet :\nquiet :",
            "answer ok",
        ],
        &"y\n".repeat(17),
    );
    assert!(out.status.success());
    assert_eq!(state(&p[1])["archived_errors"][0]["id"], "r1");
    assert_eq!(state(&p[1])["archived_errors"][0]["exit"], 7);
}

#[test]
fn batch_returns_catalog_to_model_alongside_other_results() {
    let (out, p) = run(
        vec![
            "batch\nquiet echo first\ncatalog r1\necho last",
            "answer done",
        ],
        "y\ny\n",
    );
    assert!(out.status.success(), "{out:?}");
    let v = state(&p[1]);
    assert_eq!(v["outputs"][0]["catalog"][0]["id"], "r1");
    assert_eq!(v["outputs"][1]["text"], "last\n");
}
