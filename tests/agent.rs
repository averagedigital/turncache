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
