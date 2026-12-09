use super::*;
use serde_json::json;

#[test]
fn bounded_literal_selection_does_not_interpret_patterns() {
    let policy: WakePolicy =
        serde_json::from_value(json!({"kind":"prefixes","prefixes":["event:","[error]"]})).unwrap();
    assert!(policy.admits(b"event: done"));
    assert!(policy.admits(b"[error] disconnected"));
    assert!(!policy.admits(b"status: event: done"));
    assert!(!policy.admits(b"error disconnected"));
    assert!(!(WakePolicy::ExitOnly {}).admits(b"event: done"));
    for value in [
        json!({"kind":"prefixes","prefixes":[]}),
        json!({"kind":"prefixes","prefixes":[""]}),
        json!({"kind":"prefixes","prefixes":["x".repeat(129)]}),
        json!({"kind":"prefixes","prefixes":vec!["x"; 9]}),
        json!({"kind":"prefixes","prefixes":["x\ny"]}),
        json!({"kind":"exit_only","prefixes":["x"]}),
        json!({"kind":"unknown"}),
    ] {
        assert!(serde_json::from_value::<WakePolicy>(value.clone()).is_err(), "{value}");
    }
}

#[test]
fn wake_mode_serde_roundtrip_and_default() {
    assert_eq!(WakeMode::default(), WakeMode::Terminal);
    for (mode, wire) in [
        (WakeMode::ExitOnly, json!("exit_only")),
        (WakeMode::Terminal, json!("terminal")),
        (WakeMode::All, json!("all")),
    ] {
        assert_eq!(serde_json::to_value(mode).unwrap(), wire);
        assert_eq!(serde_json::from_value::<WakeMode>(wire).unwrap(), mode);
    }
    assert!(serde_json::from_value::<WakeMode>(json!("verbose")).is_err());
}

#[test]
fn terminal_classifier_suppresses_intermediate_progress_and_wakes_on_terminal_and_urgent() {
    // Routine intermediate progress / heartbeats -> Progress (suppressed under Terminal)
    for payload in [
        r#"{"status":"running","progress":40}"#,
        r#"{"status":"in_progress","step":3,"total":10}"#,
        r#"{"event":"progress","percent":55}"#,
        r#"{"type":"heartbeat","uptime_s":120}"#,
        r#"{"type":"heartbeat","status":"ok"}"#,
        r#"{"event":"healthcheck","status":"ok"}"#,
        r#"{"kind":"status","state":"working"}"#,
        r#"{"outcome":"idle"}"#,
        r#"{"phase":"building","elapsed_seconds":12}"#,
        r#"{"progress":75}"#,
        r#"{"step":2,"total":5}"#,
        r#"{"status":"running","error":null,"urgent":false}"#,
        r#"{"status":"running","error":""}"#,
        r#"{"progress":40,"total":100,"task_id":"build-54","msg":"compiling"}"#,
        "progress: 40%",
        "PROGRESS 3/10",
        "[progress] compiling crate",
        "heartbeat: alive",
        "[heartbeat] ok",
        "status: running",
        "status: unchanged",
        "tick 42",
        "status=running step=2",
        "status=running error=none exit_code=null",
        "   ",
    ] {
        assert_eq!(
            classify_notification(payload.as_bytes()),
            NotificationClass::Progress,
            "expected Progress for {payload:?}"
        );
        assert!(
            !WakeMode::Terminal.admits_notification(payload.as_bytes()),
            "Terminal must suppress {payload:?}"
        );
        assert!(
            WakeMode::All.admits_notification(payload.as_bytes()),
            "All must admit {payload:?}"
        );
        assert!(
            !WakeMode::ExitOnly.admits_notification(payload.as_bytes()),
            "ExitOnly must suppress {payload:?}"
        );
    }

    // Terminal outcomes and explicit urgent/escalation signals -> Salient (always wake under Terminal)
    for payload in [
        r#"{"status":"completed","task":"task-54"}"#,
        r#"{"status":"completed","progress":100}"#,
        r#"{"outcome":"failed","error":"oom"}"#,
        r#"{"state":"crashed","exit_code":137}"#,
        r#"{"event":"progress","urgent":true,"msg":"stuck"}"#,
        r#"{"type":"heartbeat","escalate":true}"#,
        r#"{"type":"heartbeat","error":"connection lost"}"#,
        r#"{"severity":"critical","msg":"pool exhausted"}"#,
        r#"{"level":"error","progress":50,"msg":"disk full"}"#,
        r#"{"event":"escalation","reason":"needs lead decision"}"#,
        r#"{"status":"blocked","blocker":"missing grant"}"#,
        r#"{"outcome":"exhausted"}"#,
        r#"{"event":"job_result","result":{"status":"completed"},"step":3}"#,
        r#"{"event":"progress","data":{"urgent":true}}"#,
        r#"{"event":"progress","data":[{"urgent":true}]}"#,
        r#"{"status":"running","results":[{"status":"failed"}]}"#,
        r#"{"type":"heartbeat","detail":{"error":"disk full"}}"#,
        r#"{"status":"running","meta":{"exit_code":137}}"#,
        "URGENT: gateway unreachable",
        "[urgent] auth expired",
        "escalation: needs decision",
        "status: completed",
        "status: failed",
        "progress: 50% urgent=true",
        "progress: 50% error=disk_full",
        "progress: 50% err=oom",
        "heartbeat exit_code=137",
        "progress: 100% exit=0",
        "heartbeat status=failed",
    ] {
        assert_eq!(
            classify_notification(payload.as_bytes()),
            NotificationClass::Salient,
            "expected Salient for {payload:?}"
        );
        assert!(
            WakeMode::Terminal.admits_notification(payload.as_bytes()),
            "Terminal must admit {payload:?}"
        );
        assert!(
            WakeMode::All.admits_notification(payload.as_bytes()),
            "All must admit {payload:?}"
        );
        assert!(
            !WakeMode::ExitOnly.admits_notification(payload.as_bytes()),
            "ExitOnly must suppress even salient notifications: {payload:?}"
        );
    }

    // Custom domain payloads with neither progress nor urgency markers -> Unclassified (still wake under Terminal)
    for payload in [
        r#"{"record":"a"}"#,
        r#"{"task_id":"build-54","artifact":"/workspace/out.bin"}"#,
        r#"{"event":"job_result","result":{"value":42},"step":3}"#,
        r#"{"task_id":"build-54","artifact":"/workspace/out.bin","step":3}"#,
        r#"{"symbol":"A","price":105.0,"tick":42}"#,
        "task complete",
        "task result",
        "late",
    ] {
        assert_eq!(
            classify_notification(payload.as_bytes()),
            NotificationClass::Unclassified,
            "expected Unclassified for {payload:?}"
        );
        assert!(WakeMode::Terminal.admits_notification(payload.as_bytes()));
        assert!(!WakeMode::ExitOnly.admits_notification(payload.as_bytes()));
    }
}

#[test]
fn exit_only_suppresses_stdout_lines_regardless_of_line_policy() {
    assert!(!WakeMode::ExitOnly.admits_line(&WakePolicy::AnyLine {}, false, b"GET /health 200"));
    assert!(WakeMode::Terminal.admits_line(&WakePolicy::AnyLine {}, false, b"GET /health 200"));
    assert!(!WakeMode::Terminal.admits_line(&WakePolicy::ExitOnly {}, false, b"GET /health 200"));
    assert!(!WakeMode::Terminal.admits_line(&WakePolicy::AnyLine {}, true, b"GET /health 200"));
    assert!(WakeMode::All.admits_line(&WakePolicy::AnyLine {}, false, b"GET /health 200"));
}
