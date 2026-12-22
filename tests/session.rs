use serde_json::json;
use turncache::Session;

#[test]
fn one_turn_then_only_selected_lines_then_recall() {
    let mut s = Session::new("task", false).unwrap();
    s.output("first\nважно\nthird\n", 0).unwrap();
    assert!(s.prompt().unwrap().contains("third"));
    s.advance(json!({"remember":[{"source":"r1:2-2","ttl":2},{"note":"goal"}]}))
        .unwrap();
    s.output("changed", 1).unwrap();
    let p = s.prompt().unwrap();
    assert!(p.contains("важно") && p.contains("changed") && !p.contains("third"));
    s.advance(json!({})).unwrap();
    assert!(s.prompt().unwrap().contains("важно"));
    s.advance(json!({"recall":"r1:3-3"})).unwrap();
    let p = s.prompt().unwrap();
    assert!(
        p.contains("third") && p.contains("goal") && !p.contains("важно") && !p.contains("changed")
    );
    s.advance(json!({"forget":["m2"]})).unwrap();
    let p = s.prompt().unwrap();
    assert!(!p.contains("third") && !p.contains("goal"));
}
#[test]
fn invalid_refs_and_expirations_are_errors() {
    let mut s = Session::new("task", false).unwrap();
    s.output("abc", 0).unwrap();
    for r in ["r0", "../file", "r1:0-1", "r1:2-1", "r1:1-2", "r2"] {
        assert!(s.advance(json!({"recall":r})).is_err(), "{r}");
    }
    assert!(
        s.advance(json!({"remember":[{"note":"no","ttl":0}]}))
            .is_err()
    );
    assert!(s.advance(json!({"forget":["m1"]})).is_err());
}
#[test]
fn full_history_keeps_old_output() {
    let mut s = Session::new("test", true).unwrap();
    s.output("original", 0).unwrap();
    s.advance(json!({})).unwrap();
    s.output("recent", 0).unwrap();
    let p = s.prompt().unwrap();
    assert!(p.contains("original") && p.contains("recent"));
}

#[test]
fn compare_identical_twelve_step_trace() {
    let mut total = vec![];
    for full in [true, false] {
        let mut s = Session::new("locate a line then recall it", full).unwrap();
        let mut bytes = 0;
        for i in 0..12 {
            s.output(&format!("item {i}\n{}", "payload\n".repeat(4096)), 0)
                .unwrap();
            bytes += s.prompt().unwrap().len();
            if i == 0 {
                s.advance(json!({"remember":[{"source":"r1:1-1"}]}))
                    .unwrap();
            } else {
                s.advance(json!({})).unwrap();
            }
        }
        assert!(s.prompt().unwrap().contains("item 0"));
        total.push(bytes);
    }
    println!("full={} temporary={} bytes", total[0], total[1]);
    assert!(total[1] * 5 < total[0]);
}

#[test]
fn task_and_latest_output_are_labeled_for_the_model() {
    let mut s = Session::new("inspect", false).unwrap();
    s.output("ok", 0).unwrap();
    let state: serde_json::Value = serde_json::from_str(&s.prompt().unwrap()).unwrap();
    assert_eq!(state["task"], "inspect");
    assert_eq!(state["outputs"][0]["text"], "ok");
    assert_eq!(state["catalog"][0]["id"], "r1");
    assert_eq!(state["memory"], json!([]));
}

#[test]
fn command_preview_does_not_repeat_large_scripts_or_outputs() {
    let mut s = Session::new("inspect", false).unwrap();
    s.record(&format!("echo {}TAIL", "я".repeat(300)), "result-only", 0)
        .unwrap();
    s.advance(json!({})).unwrap();
    let p = s.prompt().unwrap();
    assert!(p.contains("echo я") && !p.contains("TAIL") && !p.contains("result-only"));
}

#[test]
fn pinned_line_keeps_source() {
    let mut s = Session::new("source", false).unwrap();
    s.output("one\ntwo", 0).unwrap();
    s.advance(json!({"remember":[{"source":"r1:2-2"}]}))
        .unwrap();
    let state: serde_json::Value = serde_json::from_str(&s.prompt().unwrap()).unwrap();
    assert_eq!(state["memory"][0]["source"], "r1:2-2");
}

#[test]
fn rejected_output_does_not_poison_next_result() {
    let mut s = Session::new("recover", false).unwrap();
    assert!(s.output(&"x".repeat(4 * 1024 * 1024 + 1), 0).is_err());
    s.output("ok", 0).unwrap();
    assert_eq!(s.read("r1").unwrap(), "ok");
}

#[test]
fn final_answer_consumes_one_call() {
    let mut s = Session::new("expiry", false).unwrap();
    s.advance(json!({"remember":[{"note":"once","ttl":1}]}))
        .unwrap();
    s.answered("done");
    assert!(s.memory().is_empty());
}
