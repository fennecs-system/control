use super::*;

#[test]
fn saving_any_tab_preserves_controls_from_the_other_tabs() {
    use scraper::{Html, Selector};
    let current = permissions::Permissions {
        agent_chat_tools: true,
        mcp_approvals: permissions::Approvals {
            folder: true,
            port: true,
            ..Default::default()
        },
        auto_approval: AutoApproval {
            mode: Mode::Auto,
            standing_targets: vec!["127.0.0.1:25565".into()],
            strict: vec!["local".into()],
            notices: true,
            ..Default::default()
        },
        ..Default::default()
    };
    for tab in [Tab::Requests, Tab::Automation, Tab::Agents, Tab::Activity] {
        let html = Html::parse_fragment(&form_with(&current, tab));
        let form = html.select(&Selector::parse("form").unwrap()).next().unwrap();
        let fields = form
            .select(&Selector::parse("input, select, textarea").unwrap())
            .filter_map(|input| {
                let name = input.value().attr("name")?;
                assert!(input.value().attr("disabled").is_none());
                let value = match input.value().name() {
                    "input"
                        if matches!(input.value().attr("type"), Some("radio" | "checkbox"))
                            && input.value().attr("checked").is_none() =>
                    {
                        return None;
                    }
                    "select" => input
                        .select(&Selector::parse("option[selected]").unwrap())
                        .next()?
                        .value()
                        .attr("value")?
                        .to_owned(),
                    "textarea" => input.text().collect(),
                    _ => input.value().attr("value").unwrap_or("").to_owned(),
                };
                Some((name.to_owned(), value))
            })
            .collect();
        assert_eq!(update(&fields), current);
    }
}

fn fields(pairs: &[(&str, &str)]) -> std::collections::HashMap<String, String> {
    pairs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect()
}

#[test]
fn form_fields_choose_each_kind_and_absent_boxes_are_off() {
    let saved = update(&fields(&[
        ("mcp_folder", "yes"),
        ("mcp_question", "yes"),
        ("mcp_port", "no"),
        ("agent_chat_tools", "yes"),
    ]));
    assert!(saved.mcp_approvals.folder && saved.mcp_approvals.question);
    assert!(!saved.mcp_approvals.port && !saved.mcp_approvals.bot);
    assert!(saved.agent_chat_tools);
    assert_eq!(saved.auto_approval, AutoApproval::default(), "strict unless chosen");
    assert_eq!(update(&Default::default()), permissions::Permissions::default());
}

#[test]
fn the_auto_approval_form_sets_the_mode_kinds_targets_and_strict_principals() {
    let saved = update(&fields(&[
        ("auto_mode", "auto"),
        ("auto_port", "auto"),
        ("auto_bot", "ask"),
        ("standing_targets", "127.0.0.1:25565\r\n\r\n mirror.example.com:8080 "),
        ("strict_discord:42", "yes"),
        ("auto_folder", "auto"),
    ]));
    let policy = saved.auto_approval;
    assert_eq!(
        (policy.mode, policy.port, policy.bot),
        (Mode::Auto, KindMode::Auto, KindMode::Ask)
    );
    assert_eq!(policy.standing_targets, ["127.0.0.1:25565", "mirror.example.com:8080"]);
    assert_eq!(policy.strict, ["discord:42"]);
    assert!(!policy.notices, "an unticked box is off");
    assert!(policy.validate().is_ok(), "there is no folder setting to pick up");
    let strict = update(&fields(&[("auto_mode", "strict"), ("auto_port", "auto")])).auto_approval;
    assert_eq!(strict.mode, Mode::Strict);
    assert!(
        update(&fields(&[("auto_mode", "auto"), ("standing_targets", "not a target")]))
            .auto_approval
            .validate()
            .is_err(),
        "saving refuses it"
    );
}

#[test]
fn page_lists_every_kind_of_pending_request_with_its_dm() {
    let mut state = crate::State::default();
    let chat = crate::chat::create(&mut state);
    let html = render(&state);
    assert!(html.contains("No pending requests.") && html.contains("action='/manage/permissions'"));
    assert!(
        html.contains("value='strict' checked") && !html.contains("value='auto' checked"),
        "strict by default"
    );
    assert!(
        !html.contains("mcp_folder' value='yes' checked") && !html.contains("agent_chat_tools' value='yes' checked"),
        "everything else is off"
    );
    assert!(html.contains("Folder access (host files) and anything involving credentials always ask"));
    assert!(html.contains("Running now") && html.contains("No automatic decisions yet."));
    state.chats[0].project = Some(
        serde_json::from_value(
            serde_json::json!({"request":"req-1","path":"/srv/<data>","grant":null,"head":null,"pending":true}),
        )
        .unwrap(),
    );
    let html = render(&state);
    assert!(
        html.contains("<span class='tag'>folder</span>") && html.contains("/srv/&lt;data&gt;"),
        "{html}"
    );
    assert!(html.contains(&format!("href='/dm/{chat}'")));
}
