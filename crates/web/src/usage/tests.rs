use super::*;

#[test]
fn format_elapsed_scales_cleanly() {
    assert_eq!(format_elapsed(0), "0s");
    assert_eq!(format_elapsed(450), "450ms");
    assert_eq!(format_elapsed(4_200), "4.2s");
    assert_eq!(format_elapsed(125_000), "2m 5s");
    assert_eq!(format_elapsed(3_720_000), "1h 2m");
}

#[test]
fn chat_stats_renders_metrics_tables_and_keeps_unknown_distinct_from_zero() {
    let unrecorded = ChatStats {
        chat_id: "c-100-0".into(),
        title: "DM <alpha>".into(),
        runs: 1,
        summary: Summary {
            attempts: 1,
            failed: 1,
            ..Summary::default()
        },
        elapsed_ms: 1_500,
        unrecorded: 1,
        models: vec![ModelStats {
            provider: "OpenAI / Codex".into(),
            model: "gpt-5".into(),
            account: "default".into(),
            summary: Summary {
                attempts: 1,
                failed: 1,
                ..Summary::default()
            },
            elapsed_ms: 1_500,
            unrecorded: 1,
        }],
        children: Vec::new(),
    }
    .render();
    assert!(!unrecorded.contains("class='eyebrow'"), "{unrecorded}");
    assert!(unrecorded.contains("<h2>DM &lt;alpha&gt; · Stats</h2>"), "{unrecorded}");
    assert!(unrecorded.contains("href='/dm/c-100-0'"), "{unrecorded}");
    assert!(unrecorded.contains("href='/?view=monitor'"), "{unrecorded}");
    assert!(
        unrecorded.contains("<b>0/1</b><span>MEASURED ATTEMPTS</span>"),
        "{unrecorded}"
    );
    assert!(unrecorded.contains("<b>—</b><span>INPUT TOKENS</span>"), "{unrecorded}");
    assert!(unrecorded.contains("<b>—</b><span>CACHED INPUT</span>"), "{unrecorded}");
    assert!(
        unrecorded.contains("<b>—</b><span>OUTPUT TOKENS</span>"),
        "{unrecorded}"
    );
    assert!(unrecorded.contains("unrecorded: 1"), "{unrecorded}");
    assert!(!unrecorded.contains("Spawned team chats"), "{unrecorded}");

    let measured = ChatStats {
        chat_id: "c-100-0".into(),
        title: "Lead".into(),
        runs: 2,
        summary: Summary {
            attempts: 2,
            measured: 1,
            completed: 1,
            partial: 1,
            tokens: TokenCounts {
                input_tokens: 1_200,
                cached_input_tokens: 800,
                output_tokens: 300,
            },
            ..Summary::default()
        },
        elapsed_ms: 4_200,
        unrecorded: 1,
        models: vec![ModelStats {
            provider: "Anthropic / Claude".into(),
            model: "claude-sonnet-4-5".into(),
            account: "work".into(),
            summary: Summary {
                attempts: 2,
                measured: 1,
                partial: 1,
                tokens: TokenCounts {
                    input_tokens: 1_200,
                    cached_input_tokens: 800,
                    output_tokens: 300,
                },
                ..Summary::default()
            },
            elapsed_ms: 4_200,
            unrecorded: 1,
        }],
        children: vec![ChildChatStats {
            chat_id: "c-100-1".into(),
            title: "Worker".into(),
            runs: 1,
            summary: Summary {
                attempts: 1,
                measured: 1,
                tokens: TokenCounts {
                    input_tokens: 500,
                    cached_input_tokens: 100,
                    output_tokens: 50,
                },
                ..Summary::default()
            },
            elapsed_ms: 900,
            unrecorded: 0,
        }],
    }
    .render();
    assert!(measured.contains("<b>1200</b><span>INPUT TOKENS</span>"), "{measured}");
    assert!(measured.contains("<b>800</b><span>CACHED INPUT</span>"), "{measured}");
    assert!(measured.contains("<b>300</b><span>OUTPUT TOKENS</span>"), "{measured}");
    assert!(
        measured.contains("Anthropic / Claude · claude-sonnet-4-5 (work)"),
        "{measured}"
    );
    assert!(measured.contains("Spawned team chats (1)"), "{measured}");
    assert!(measured.contains("href='/dm/c-100-1/stats'"), "{measured}");
}
