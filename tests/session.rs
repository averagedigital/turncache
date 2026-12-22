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
fn oversized_output_retains_its_id_and_raw_bytes() {
    let mut s = Session::new("recover", false).unwrap();
    let big = "x".repeat(4 * 1024 * 1024 + 1);
    s.output(&big, 0).unwrap();
    assert_eq!(std::fs::read_to_string(s.path(1).unwrap()).unwrap(), big);
    assert!(s.records()[0]["display_error"].is_string());
    assert!(!s.prompt().unwrap().contains("xxxxxxxx"));
    s.output("ok", 0).unwrap();
    assert_eq!(s.read("r2").unwrap(), "ok");
}

#[test]
fn final_answer_consumes_one_call() {
    let mut s = Session::new("expiry", false).unwrap();
    s.advance(json!({"remember":[{"note":"once","ttl":1}]}))
        .unwrap();
    s.answered("done");
    assert!(s.memory().is_empty());
}

#[test]
fn long_trace_has_bounded_catalog_and_stable_pins() {
    let mut s = Session::new("trace", false).unwrap();
    s.advance(json!({"remember":[{"note":"anchor".repeat(256)}]}))
        .unwrap();
    let mut previous = String::new();
    let mut bytes = 0;
    let mut shared = 0;
    for i in 0..128 {
        s.record(&format!("echo {i}"), &format!("row {i}\n"), 0)
            .unwrap();
        let p = s.prompt().unwrap();
        shared += p
            .bytes()
            .zip(previous.bytes())
            .take_while(|(a, b)| a == b)
            .count();
        bytes += p.len();
        previous = p;
        s.advance(json!({})).unwrap();
    }
    let p: serde_json::Value = serde_json::from_str(&previous).unwrap();
    println!(
        "trace bytes={bytes} shared={shared} fresh={}",
        bytes - shared
    );
    assert!(p["catalog"].as_array().unwrap().len() <= 16);
    assert_eq!(
        p["catalog"].as_array().unwrap().last().unwrap()["id"],
        "r128"
    );
    assert_eq!(s.read("r1").unwrap(), "row 0\n");
    assert!(shared > 127 * 1536);
}

#[test]
fn hot_fragments_are_bounded_expire_and_do_not_override_manual_memory() {
    let mut s = Session::new("task", false).unwrap();
    s.output("rare\nhot line\n", 0).unwrap();
    for _ in 0..2 {
        s.advance(json!({"recall":"r1:2-2"})).unwrap();
        assert_eq!(s.prompt().unwrap().matches("hot line").count(), 1);
    }
    s.advance(json!({})).unwrap();
    let p = s.prompt().unwrap();
    assert!(p.contains("hot line") && !p.contains("rare"));
    s.advance(json!({"remember":[{"source":"r1:2-2","ttl":1}]}))
        .unwrap();
    assert_eq!(s.prompt().unwrap().matches("hot line").count(), 1);
    s.advance(json!({})).unwrap();
    assert!(!s.prompt().unwrap().contains("hot line"));
    for i in 0..8 {
        for _ in 0..2 {
            s.output(&format!("chunk{i} {}", "ю".repeat(700)), 0)
                .unwrap();
            s.advance(json!({})).unwrap();
        }
    }
    let p: serde_json::Value = serde_json::from_str(&s.prompt().unwrap()).unwrap();
    assert!(p["working"].to_string().len() <= 4096 && p["working"].to_string().contains("chunk7"));
    for _ in 0..4 {
        s.advance(json!({})).unwrap();
    }
    assert!(!s.prompt().unwrap().contains("chunk7"));
}

#[test]
fn range_lookup_at_end_of_large_snapshot_survives_restore() {
    let mut s = Session::new("trace", false).unwrap();
    s.output(&("abc\n".repeat(500000) + "last"), 0).unwrap();
    let start = std::time::Instant::now();
    for _ in 0..100 {
        assert_eq!(s.read("r1:500000-500001").unwrap(), "abc\nlast");
    }
    println!("100 tail reads {:?}", start.elapsed());
    let dir = tempfile::tempdir().unwrap();
    s.save(dir.path()).unwrap();
    let restored = Session::restore(dir.path()).unwrap();
    assert_eq!(restored.read("r1:256-257").unwrap(), "abc\nabc\n");
    assert_eq!(restored.read("r1:500001-500001").unwrap(), "last");
    for id in ["r01", "r1:500002-500002", "r1:0-1", "r+1"] {
        assert!(restored.read(id).is_err());
    }
}

#[test]
fn invalid_delta_keeps_the_complete_source() {
    use std::io::Write;
    let mut s = Session::new("task", false).unwrap();
    let mut file = s.capture_file().unwrap();
    file.write_all(b"new content").unwrap();
    let n = s
        .capture(file, "test", 0, 1, turncache::Display::Delta(99), None)
        .unwrap();
    assert_eq!(n, 1);
    assert!(s.records()[0]["display_error"].is_string());
    assert_eq!(s.read("r1").unwrap(), "new content");
}

#[test]
fn explicit_range_replaces_hot_whole_result_even_after_expiry() {
    let mut s = Session::new("task", false).unwrap();
    s.output("public\nextra\n", 0).unwrap();
    s.advance(json!({"recall":"r1"})).unwrap();
    s.advance(json!({"remember":[{"source":"r1:1-1","ttl":1}]}))
        .unwrap();
    assert!(!s.prompt().unwrap().contains("extra"));
    s.advance(json!({})).unwrap();
    assert!(!s.prompt().unwrap().contains("public"));
}

#[test]
fn expiring_pin_does_not_move_the_catalog_prefix() {
    let mut s = Session::new("task", false).unwrap();
    s.advance(json!({"remember":[{"note":"anchor","ttl":4}]}))
        .unwrap();
    s.output("first", 0).unwrap();
    let first = s.prompt().unwrap();
    s.advance(json!({})).unwrap();
    s.output("second", 0).unwrap();
    let next = s.prompt().unwrap();
    assert!(next.starts_with(&first[..first.find("r1").unwrap() + 2]));
}
