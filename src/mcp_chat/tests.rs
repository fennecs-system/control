use super::*;
use crate::runtime::RunStatus;

fn run(remote: &mut impl Remote, name: &str, args: &Value) -> io::Result<String> {
    call(remote, name, args, Approvals::default())
}

/// The operator endpoint served in process: every call runs the server's own
/// `session_http::rpc`, as `Hive` reaches it over loopback.
struct Local {
    state: crate::State,
    calls: Vec<(String, Value)>,
    decisions: Vec<String>,
}
impl Local {
    fn new() -> Self {
        Self {
            state: crate::State::default(),
            calls: Vec::new(),
            decisions: Vec::new(),
        }
    }
}
impl Remote for Local {
    fn tool(&mut self, name: &str, arguments: Value) -> io::Result<Value> {
        self.calls.push((name.to_owned(), arguments.clone()));
        if name == "control_gate_decide" {
            let chat = arguments["chat"].as_str().unwrap_or("");
            let kind = arguments["kind"].as_str().unwrap_or("");
            let request = arguments["request"].as_str().unwrap_or("");
            let allow = arguments["decision"].as_str() == Some("allow");
            let loopback = arguments["loopback"].as_bool().unwrap_or(false);
            self.decisions.push(format!("{kind} {request} {allow} {loopback}"));
            if kind == "folder"
                && let Some(project) = self
                    .state
                    .chats
                    .iter_mut()
                    .find(|c| c.id == chat)
                    .and_then(|c| c.project.as_mut())
                    .filter(|p| p.request == request)
            {
                project.pending = false;
                project.grant = allow.then(|| "grant".to_owned());
            }
            return Ok(json!({"ok": true, "kind": kind, "request": request}));
        }
        let response = crate::session_http::rpc(
            &mut self.state,
            &json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":arguments}}),
        );
        let result = &response["result"];
        if result["isError"] == true {
            return Err(io::Error::other(
                result["content"][0]["text"].as_str().unwrap_or("Tool request failed."),
            ));
        }
        Ok(result["structuredContent"]["data"].clone())
    }
}
fn created(text: &str) -> String {
    text.strip_prefix("Created chat ")
        .unwrap()
        .split(['.', ' '])
        .next()
        .unwrap()
        .to_owned()
}

#[test]
fn tool_set_offers_decisions_only_when_the_operator_enables_them() {
    let all = definitions(false, Approvals::default());
    let names = all.iter().map(|t| t["name"].as_str().unwrap()).collect::<Vec<_>>();
    assert_eq!(
        names.len(),
        names.iter().collect::<std::collections::HashSet<_>>().len()
    );
    for name in &names {
        assert!(
            !["approve", "allow", "deny", "decide", "answer", "grant", "bot"]
                .iter()
                .any(|word| name.contains(word)),
            "{name}"
        );
    }
    let enabled = definitions(
        false,
        Approvals {
            port: true,
            ..Default::default()
        },
    );
    assert!(enabled.iter().any(|t| t["name"] == "control_chat_decide") && enabled.len() == all.len() + 1);
    let read = definitions(true, Approvals::default());
    assert_eq!(
        read.iter().map(|t| t["name"].as_str().unwrap()).collect::<Vec<_>>(),
        [
            "control_chats_list",
            "control_chat_read",
            "control_chat_team",
            "control_chat_requests",
            "control_knowledge_list",
            "control_knowledge_folders",
            "control_knowledge_read",
            "control_knowledge_search",
            "control_knowledge_lookup",
            "control_knowledge_proposals"
        ]
    );
    assert!(read.iter().all(|t| t["annotations"]["readOnlyHint"] == true));
    assert!(all.iter().filter(|t| t["annotations"]["readOnlyHint"] == false).count() == names.len() - read.len());
    assert!(run(&mut Local::new(), "approve_port", &json!({})).is_err());
}

#[test]
fn operator_loop_creates_sends_reads_and_cancels_through_the_server() {
    let mut remote = Local::new();
    // A name /rename would refuse is refused before any chat exists.
    let error = run(
        &mut remote,
        "control_chat_create",
        &json!({"title":"A title that is longer than thirty-two characters"}),
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("at most 32") && remote.state.chats.is_empty(),
        "{error}"
    );
    let text = run(
        &mut remote,
        "control_chat_create",
        &json!({"title":"Run A","genes":["coordination"],"model":"default"}),
    )
    .unwrap();
    let id = created(&text);
    assert!(text.contains("Future turns use"), "{text}");
    let session = remote.state.chats.iter().find(|c| c.id == id).unwrap();
    assert_eq!(session.name.as_deref(), Some("Run A"));
    assert_eq!(session.lenses.as_deref(), Some(&["coordination".to_owned()][..]));
    assert!(session.model.is_none());

    let listed = run(&mut remote, "control_chats_list", &json!({})).unwrap();
    assert!(listed.contains(&format!("{id} [idle] Run A")), "{listed}");

    let sent = run(
        &mut remote,
        "control_chat_send",
        &json!({"id":id,"message":"Build a farm"}),
    )
    .unwrap();
    assert!(sent.contains("[queued]"), "{sent}");
    assert!(
        run(&mut remote, "control_chats_list", &json!({}))
            .unwrap()
            .contains(&format!("{id} [queued]"))
    );
    let read = run(&mut remote, "control_chat_read", &json!({"id":id})).unwrap();
    assert!(
        read.contains("> Build a farm") && read.contains("genes coordination"),
        "{read}"
    );

    let genes = run(&mut remote, "control_chat_genes", &json!({"id":id,"genes":[]})).unwrap();
    assert!(genes.contains("none"), "{genes}");
    assert!(
        run(
            &mut remote,
            "control_chat_genes",
            &json!({"id":id,"genes":["no-such-gene"]})
        )
        .is_err()
    );

    let cancelled = run(&mut remote, "control_chat_cancel", &json!({"id":id})).unwrap();
    assert!(
        cancelled.contains("cancelled") || cancelled.contains("Stopping"),
        "{cancelled}"
    );
    let all = run(&mut remote, "control_chat_cancel", &json!({"id":id,"all":true})).unwrap();
    assert!(all.starts_with("Cancelled 0 run(s)"), "{all}");
    assert!(
        run(
            &mut remote,
            "control_chat_cancel",
            &json!({"id":id,"all":true,"run_id":"r-1"})
        )
        .is_err()
    );
    assert_eq!(
        run(&mut remote, "control_chat_stop_services", &json!({"id":id,"team":true})).unwrap(),
        "No live services to stop."
    );
}

#[test]
fn schedule_tool_requires_operator_opt_in_and_retries_without_a_second_chat() {
    let mut remote = Local::new();
    let args = json!({"key":"daily","title":"Daily","objective":"Check and record prices","every_minutes":1440});
    assert!(run(&mut remote, "control_chat_schedule", &args).is_err());
    assert!(remote.calls.is_empty());
    let opted_in = Approvals {
        bot: true,
        ..Default::default()
    };
    assert!(
        definitions(false, opted_in)
            .iter()
            .any(|tool| tool["name"] == "control_chat_schedule")
    );
    let schedule = call(&mut remote, "control_chat_schedule", &args, opted_in).unwrap();
    let value: Value = serde_json::from_str(&schedule).unwrap();
    let id = value["id"].as_str().unwrap();
    assert_eq!(
        call(&mut remote, "control_chat_schedule", &args, opted_in).unwrap(),
        schedule
    );
    let mut conflicting = args.clone();
    conflicting["every_minutes"] = json!(10);
    assert!(call(&mut remote, "control_chat_schedule", &conflicting, opted_in).is_err());
    assert_eq!(remote.state.chats.len(), 1);
    let manage = |remote: &mut Local, action, approvals| {
        call(
            remote,
            "control_chat_schedule_manage",
            &json!({"id":id,"action":action}),
            approvals,
        )
    };
    assert!(
        manage(&mut remote, "pause", Approvals::default())
            .unwrap()
            .contains("paused")
    );
    assert!(manage(&mut remote, "resume", Approvals::default()).is_err());
    assert!(!manage(&mut remote, "resume", opted_in).unwrap().contains("paused"));
    assert!(manage(&mut remote, "stop", Approvals::default()).is_ok());
    crate::bots::reconcile(&mut remote.state, |_| Ok(())).unwrap();
    crate::bots::reconcile(&mut remote.state, |_| Ok(())).unwrap();
    assert!(
        manage(&mut remote, "status", Approvals::default())
            .unwrap()
            .contains("stopped")
    );
    assert!(remote.state.runtime.runs.is_empty());
}

#[test]
fn schedule_rpc_saves_the_bot_before_releasing_its_dispatcher_wake() {
    struct Save {
        refuse: bool,
        woke: bool,
    }
    impl crate::store::Save for &mut Save {
        fn save(&mut self, _: &mut crate::State) -> io::Result<()> {
            panic!("a scheduling RPC must pass the post-save effects through")
        }
        fn save_then(
            &mut self,
            state: &mut crate::State,
            effects: crate::application::effects::Effects,
        ) -> io::Result<()> {
            assert!(!self.woke);
            assert!(crate::bots::defined(state, &state.chats[0].id));
            assert!(state.chats[0].scheduled_task.is_some());
            assert!(state.runtime.runs.is_empty());
            let saved = if self.refuse {
                Err(io::Error::other("disk unavailable"))
            } else {
                Ok(())
            };
            self.woke = effects.after_held_save(&saved).wake;
            saved
        }
    }

    let request = json!({
        "jsonrpc":"2.0","id":1,"method":"tools/call","params":{
            "name":SCHEDULE,
            "arguments":{"key":"save-first","title":"Save first","objective":"Check state","every_minutes":5}
        }
    });
    let mut state = crate::State::default();
    let mut save = Save {
        refuse: true,
        woke: false,
    };
    let refused = crate::session_http::rpc_with(&mut state, &mut save, &request);
    assert_eq!(refused["result"]["isError"], true);
    assert!(state.chats.is_empty());
    assert!(!save.woke);
    assert_eq!(
        serde_json::to_value(&state.bots).unwrap(),
        serde_json::to_value(crate::bots::Bots::default()).unwrap()
    );
    save.refuse = false;
    let accepted = crate::session_http::rpc_with(&mut state, &mut save, &request);
    assert!(accepted["result"]["structuredContent"]["data"]["id"].is_string());
    assert!(save.woke);
}

#[test]
fn send_refuses_commands_improve_chats_and_bad_input_before_the_server() {
    let mut remote = Local::new();
    let id = created(&run(&mut remote, "control_chat_create", &json!({})).unwrap());
    remote.calls.clear();
    for message in ["/open /etc", " /bot on", "/answer q-1 yes", "/improve", "/model x"] {
        assert!(
            run(&mut remote, "control_chat_send", &json!({"id":id,"message":message})).is_err(),
            "{message}"
        );
    }
    assert!(
        remote.calls.is_empty(),
        "slash commands never reach the server: {:?}",
        remote.calls
    );
    // Command arguments are single tokens, so a model or run cannot smuggle a command.
    assert!(
        run(
            &mut remote,
            "control_chat_model",
            &json!({"id":id,"model":"x\n/open /etc"})
        )
        .is_err()
    );
    assert!(run(&mut remote, "control_chat_cancel", &json!({"id":id,"run_id":"r 1"})).is_err());
    assert!(run(&mut remote, "control_chat_send", &json!({"id":"../x","message":"hi"})).is_err());
    assert!(remote.calls.is_empty());

    remote.state.chats.iter_mut().find(|c| c.id == id).unwrap().improve_mode = true;
    let refused = run(
        &mut remote,
        "control_chat_send",
        &json!({"id":id,"message":"change source"}),
    )
    .unwrap_err();
    assert!(refused.to_string().contains("improve mode"));
    assert!(remote.calls.iter().all(|(name, _)| name != "control_chat_send"));
}

#[test]
fn team_and_requests_cover_spawned_chats_without_deciding_them() {
    let mut remote = Local::new();
    let lead = created(&run(&mut remote, "control_chat_create", &json!({"title":"Lead"})).unwrap());
    let child = crate::chat::create(&mut remote.state);
    remote.state.chats.last_mut().unwrap().parent_chat = Some(lead.clone());
    let team = run(&mut remote, "control_chat_team", &json!({"id":lead})).unwrap();
    assert!(
        team.contains(&format!("\n  {child} [idle]")) && team.contains("No live services."),
        "{team}"
    );

    assert!(
        run(&mut remote, "control_chat_requests", &json!({"id":child}))
            .unwrap()
            .starts_with("Nothing in task")
    );
    remote.state.chats.last_mut().unwrap().project = Some(
        serde_json::from_value(json!({"request":"req-1","path":"/srv/data","grant":null,"head":null,"pending":true}))
            .unwrap(),
    );
    let requests = run(&mut remote, "control_chat_requests", &json!({"id":lead})).unwrap();
    assert!(
        requests.contains(&format!("folder req-1 (chat {child}) · Folder request · /srv/data"))
            && requests.contains("cannot approve"),
        "{requests}"
    );
    assert!(
        run(&mut remote, "control_chats_list", &json!({"roots_only":true}))
            .unwrap()
            .lines()
            .count()
            == 1
    );
}

#[test]
fn reads_are_paged_and_bounded() {
    let mut remote = Local::new();
    let id = created(&run(&mut remote, "control_chat_create", &json!({})).unwrap());
    for n in 0..7 {
        run(
            &mut remote,
            "control_chat_send",
            &json!({"id":id,"message":format!("step {n} {}", "x".repeat(3000))}),
        )
        .unwrap();
    }
    let page = run(
        &mut remote,
        "control_chat_read",
        &json!({"id":id,"limit":2,"max_chars":200}),
    )
    .unwrap();
    assert!(
        page.contains("Messages 5–7 of 7; older: before=5") && page.contains("#6") && !page.contains("#4"),
        "{page}"
    );
    assert!(page.contains("more chars]") && page.len() < 2000, "{}", page.len());
    let older = run(&mut remote, "control_chat_read", &json!({"id":id,"before":5,"limit":2})).unwrap();
    assert!(
        older.contains("#3") && older.contains("#4") && !older.contains("#5"),
        "{older}"
    );
    assert!(run(&mut remote, "control_chat_read", &json!({"id":id,"limit":500})).is_err());
    assert!(clip(&"🦊".repeat(10), 3).starts_with("🦊🦊🦊… [7 more"));
}

#[test]
fn json_rpc_lists_tools_and_reports_unavailable_control_as_a_tool_error() {
    let mut connect = || -> io::Result<Local> { Err(io::Error::other("Start the server first")) };
    let mut connection = None;
    let listed = dispatch(
        &mut connect,
        &mut connection,
        &json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}),
    );
    let tools = listed["result"]["tools"].as_array().unwrap();
    let forwarded_integrations = crate::operator_integrations::definitions()
        .into_iter()
        .filter(|tool| tool["name"].as_str().is_some_and(crate::tool_registry::bridge_forward))
        .count();
    assert_eq!(tools.len(), TOOLS.len() - 2 + forwarded_integrations);
    assert!(!tools.iter().any(|tool| matches!(
        tool["name"].as_str(),
        Some("control_chat_decide" | "control_chat_schedule")
    )));
    let init = dispatch(
        &mut connect,
        &mut connection,
        &json!({"jsonrpc":"2.0","id":2,"method":"initialize","params":{}}),
    );
    assert_eq!(init["result"]["serverInfo"]["name"], "control-chat");
    let failed = dispatch(
        &mut connect,
        &mut connection,
        &json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"control_chats_list","arguments":{}}}),
    );
    assert_eq!(failed["result"]["isError"], true);
    assert!(
        failed["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Start the server")
    );
    let mut connect = || -> io::Result<Local> { Ok(Local::new()) };
    let ok = dispatch(
        &mut connect,
        &mut connection,
        &json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"control_chats_list"}}),
    );
    assert_eq!(ok["result"]["isError"], false);
    assert!(connection.is_some(), "a working session is kept");
    assert!(
        dispatch(
            &mut connect,
            &mut connection,
            &json!({"jsonrpc":"1.0","id":5,"method":"ping"})
        )["error"]
            .is_object()
    );
}

#[test]
fn a_waiting_design_question_stays_with_the_operator() {
    let (state, chat) = crate::design::tests::paused();
    let mut remote = Local {
        state,
        calls: Vec::new(),
        decisions: Vec::new(),
    };
    let refused = run(
        &mut remote,
        "control_chat_send",
        &json!({"id":chat,"message":"Use JSON"}),
    )
    .unwrap_err();
    assert!(refused.to_string().contains("design question"), "{refused}");
    assert!(remote.calls.iter().all(|(name, _)| name != "control_chat_send"));
    assert!(remote.state.runtime.runs[0].question.as_ref().unwrap().pending());
    let requests = run(&mut remote, "control_chat_requests", &json!({"id":chat})).unwrap();
    assert!(
        requests.starts_with("question ") && requests.contains("cannot approve"),
        "{requests}"
    );
    assert!(
        run(&mut remote, "control_chat_read", &json!({"id":chat}))
            .unwrap()
            .contains("1 questions")
    );
}

#[test]
fn folder_requests_wait_for_the_operator_unless_folder_approvals_are_enabled() {
    let mut remote = Local::new();
    let id = created(&run(&mut remote, "control_chat_create", &json!({})).unwrap());
    let raised = run(&mut remote, "control_chat_open", &json!({"id":id,"paths":["/srv/one"]})).unwrap();
    assert!(raised.contains("Requested /srv/one"), "{raised}");
    let project = remote.state.chats[0].project.clone().unwrap();
    assert!(project.pending && project.grant.is_none() && remote.decisions.is_empty());
    let listed = run(&mut remote, "control_chat_requests", &json!({"id":id})).unwrap();
    assert!(
        listed.contains(&format!("folder {} (chat {id})", project.request)) && listed.contains("cannot approve"),
        "{listed}"
    );
    assert!(
        run(
            &mut remote,
            "control_chat_open",
            &json!({"id":id,"paths":["/srv/one","/srv/two"]})
        )
        .unwrap_err()
        .to_string()
        .contains("Permissions")
    );
    assert!(run(&mut remote, "control_chat_open", &json!({"id":id,"paths":["relative"]})).is_err());
    // Not enabled: no decision of any kind.
    for kind in Approvals::KINDS {
        assert!(
            run(
                &mut remote,
                "control_chat_decide",
                &json!({"id":id,"kind":kind,"request":project.request,"decision":"allow","answer":"1"})
            )
            .is_err()
        );
    }
    assert!(remote.decisions.is_empty());

    let folders = Approvals {
        folder: true,
        ..Default::default()
    };
    let opened = call(
        &mut remote,
        "control_chat_open",
        &json!({"id":id,"paths":["/srv/one","/srv/two"]}),
        folders,
    )
    .unwrap();
    assert_eq!(remote.decisions.len(), 2, "{opened}");
    assert!(
        remote
            .decisions
            .iter()
            .all(|d| d.starts_with("folder ") && d.ends_with(" true false"))
    );
    // Only the enabled kind.
    assert!(
        call(
            &mut remote,
            "control_chat_decide",
            &json!({"id":id,"kind":"port","request":"p-1","decision":"allow"}),
            folders
        )
        .is_err()
    );
    let ports = Approvals {
        port: true,
        ..Default::default()
    };
    call(
        &mut remote,
        "control_chat_decide",
        &json!({"id":id,"kind":"port","request":"p-1","decision":"deny"}),
        ports,
    )
    .unwrap();
    assert_eq!(remote.decisions.last().unwrap(), "port p-1 false false");
    // Knowledge proposals are their own switch, off by default (reviewed in Control).
    assert!(
        call(
            &mut remote,
            "control_chat_decide",
            &json!({"id":id,"kind":"knowledge","request":"claim:0","decision":"allow"}),
            ports
        )
        .is_err()
    );
    call(
        &mut remote,
        "control_chat_decide",
        &json!({"id":id,"kind":"knowledge","request":"claim:0","decision":"allow"}),
        Approvals {
            knowledge: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(remote.decisions.last().unwrap(), "knowledge claim:0 true false");
}

#[test]
fn every_pending_kind_reaches_the_channel_notification_path() {
    let (mut state, chat) = crate::design::tests::paused();
    state.chats[0].project = Some(
        serde_json::from_value(json!({"request":"req-9","path":"/srv/data","grant":null,"head":null,"pending":true}))
            .unwrap(),
    );
    let groups = crate::chat::pending_requests(&state);
    let group = groups
        .as_array()
        .unwrap()
        .iter()
        .find(|g| g["chat_id"] == chat.as_str())
        .unwrap();
    let kinds = control_client::operator::pending(group)
        .iter()
        .map(|p| p.kind)
        .collect::<Vec<_>>();
    use control_client::operator::Kind;
    assert!(
        kinds.contains(&Kind::Question) && kinds.contains(&Kind::Folder),
        "{kinds:?}"
    );
    // Saved settings that predate folder forwarding still forward it with ports.
    let settings = control_client::channel::Settings {
        enabled: true,
        kinds: vec![Kind::Question, Kind::Bot, Kind::Port, Kind::Notice],
        ..Default::default()
    };
    assert!(settings.forwards(&chat, Kind::Folder));
    let folder = control_client::operator::pending(group)
        .into_iter()
        .find(|p| p.kind == Kind::Folder)
        .unwrap();
    assert!(
        control_client::operator::reply(&folder, "allow").is_err(),
        "folders are approved in Control, not by reply"
    );
}

fn question(text: &str) -> String {
    text.strip_prefix("Asked question ")
        .unwrap()
        .split(' ')
        .next()
        .unwrap()
        .to_owned()
}

#[test]
fn design_ask_from_outside_a_run_raises_an_operator_question_on_the_decisions_desk() {
    use control_client::operator::{self, Command, Kind};
    let mut remote = Local::new();
    let before = crate::design::decision_revision(&remote.state);
    let asked = run(
        &mut remote,
        "control_design_ask",
        &json!({"question":"Ship the parser now?","options":["Ship","Wait a day"],"recommended":0}),
    )
    .unwrap();
    let first = question(&asked);
    let desk = crate::design::desk(&remote.state).unwrap().to_owned();
    assert!(
        asked.contains(&format!("in chat {desk}")) && asked.contains("approves nothing"),
        "{asked}"
    );
    // One desk, reused: a second question lands in the same DM.
    let second = question(
        &run(
            &mut remote,
            "control_design_ask",
            &json!({"question":"Which name?","options":["alpha","beta","gamma"]}),
        )
        .unwrap(),
    );
    assert_eq!(remote.state.chats.len(), 1);
    assert_ne!(
        crate::design::decision_revision(&remote.state),
        before,
        "channels re-read requests on this revision"
    );

    // Listed like an agent's question, and in the kinds the Discord notifier forwards.
    let listed = run(&mut remote, "control_chat_requests", &json!({"id":desk})).unwrap();
    assert!(
        listed.contains(&format!("question {first} (chat {desk})")) && listed.contains(&format!("question {second}")),
        "{listed}"
    );
    let groups = remote.tool("control_requests_list", json!({})).unwrap();
    let group = groups
        .as_array()
        .unwrap()
        .iter()
        .find(|g| g["chat_id"] == desk.as_str())
        .unwrap();
    let pending = operator::pending(group);
    assert!(
        pending.iter().filter(|p| p.kind == Kind::Question).count() == 2
            && pending[0].body.contains("Ship the parser now?"),
        "{pending:?}"
    );
    assert!(
        crate::chat::requests(&remote.state, &desk)
            .unwrap()
            .contains("Wait a day")
    );
    // Plain text to a chat waiting on a question still stays with the operator.
    assert!(
        run(&mut remote, "control_chat_send", &json!({"id":desk,"message":"Ship"}))
            .unwrap_err()
            .to_string()
            .contains("design question")
    );

    // The operator replies on Discord to the second question first: option 2.
    let reply = pending.iter().find(|p| p.id == second).unwrap();
    let Command::Send(command) = operator::reply(reply, "2").unwrap() else {
        panic!("a question reply is a chat command")
    };
    remote
        .tool("control_chat_send", json!({"id":desk,"message":command}))
        .unwrap();
    let read = run(&mut remote, "control_chat_read", &json!({"id":desk})).unwrap();
    assert!(
        read.contains("beta") && read.contains(&format!("Decision recorded for {second}")),
        "{read}"
    );
    // Then their own direction for the first, typed in the DM (web or TUI).
    remote
        .tool(
            "control_chat_send",
            json!({"id":desk,"message":format!("/answer {first} Ship it after the benchmarks")}),
        )
        .unwrap();
    let read = run(&mut remote, "control_chat_read", &json!({"id":desk})).unwrap();
    assert!(
        read.contains("Ship it after the benchmarks") && read.contains(&format!("Decision recorded for {first}")),
        "{read}"
    );
    // Answering records the choice and starts nothing.
    assert!(
        remote
            .state
            .runtime
            .runs
            .iter()
            .all(|r| r.status == RunStatus::Completed && r.attempts.is_empty())
    );
    assert!(
        run(&mut remote, "control_chat_requests", &json!({"id":desk}))
            .unwrap()
            .contains("Nothing")
    );
}

#[test]
fn the_asker_withdraws_its_question_and_history_keeps_it() {
    let mut remote = Local::new();
    let ask = |remote: &mut Local, text: &str| {
        question(
            &run(
                remote,
                "control_design_ask",
                &json!({"question":text,"options":["Yes","No"]}),
            )
            .unwrap(),
        )
    };
    let (moot, open) = (ask(&mut remote, "Rename the crate?"), ask(&mut remote, "Ship today?"));
    let desk = crate::design::desk(&remote.state).unwrap().to_owned();
    let revision = crate::design::decision_revision(&remote.state);
    let withdrawn = run(
        &mut remote,
        "control_design_withdraw",
        &json!({"question_id":moot,"reason":"Settled in review"}),
    )
    .unwrap();
    assert!(
        withdrawn.starts_with(&format!("Withdrew question {moot}")),
        "{withdrawn}"
    );
    assert_ne!(crate::design::decision_revision(&remote.state), revision);
    // Gone from every pending list, still in history with who and why.
    let listed = run(&mut remote, "control_chat_requests", &json!({"id":desk})).unwrap();
    assert!(
        !listed.contains(&moot) && listed.contains(&format!("question {open}")),
        "{listed}"
    );
    let held = remote
        .state
        .runtime
        .runs
        .iter()
        .find(|r| r.question.as_ref().is_some_and(|q| q.id == *moot.as_str()))
        .unwrap();
    assert_eq!(held.status, RunStatus::Cancelled);
    let crate::design::Status::Withdrawn { withdrawn, asked_at } = &held.question.as_ref().unwrap().status else {
        panic!("withdrawn questions keep their record")
    };
    assert_eq!(withdrawn.by, crate::design::Withdrawer::Asker);
    assert!(asked_at.is_some());
    let read = run(&mut remote, "control_chat_read", &json!({"id":desk})).unwrap();
    assert!(read.contains("Withdrawn by the asker: Settled in review"), "{read}");
    // Once only, and never an answered question.
    assert!(
        run(&mut remote, "control_design_withdraw", &json!({"question_id":moot}))
            .unwrap_err()
            .to_string()
            .contains("no longer pending")
    );
    remote
        .tool(
            "control_chat_send",
            json!({"id":desk,"message":format!("/answer {open} 1")}),
        )
        .unwrap();
    assert!(run(&mut remote, "control_design_withdraw", &json!({"question_id":open})).is_err());
    assert!(
        run(
            &mut remote,
            "control_design_withdraw",
            &json!({"question_id":moot,"reason":" "})
        )
        .is_err(),
        "a blank reason is refused"
    );
}

#[test]
fn an_agents_question_is_withdrawn_only_for_the_operator_and_its_run_ends_without_continuing() {
    let (state, chat) = crate::design::tests::paused();
    let mut remote = Local {
        state,
        calls: Vec::new(),
        decisions: Vec::new(),
    };
    let id = remote.state.runtime.runs[0].question.as_ref().unwrap().id.to_string();
    let refused = run(&mut remote, "control_design_withdraw", &json!({"question_id":id})).unwrap_err();
    assert!(refused.to_string().contains("Only the party that asked"), "{refused}");
    assert!(remote.state.runtime.runs[0].question.as_ref().unwrap().pending());
    // The operator let this bridge decide questions, so it may also withdraw one.
    let approvals = Approvals {
        question: true,
        ..Default::default()
    };
    call(
        &mut remote,
        "control_design_withdraw",
        &json!({"question_id":id}),
        approvals,
    )
    .unwrap();
    let held = &remote.state.runtime.runs[0];
    let crate::design::Status::Withdrawn { withdrawn, .. } = &held.question.as_ref().unwrap().status else {
        panic!("withdrawn")
    };
    assert_eq!(withdrawn.by, crate::design::Withdrawer::Operator);
    // Released as a cancel releases it: no continuation, the chat is free and
    // the published workspace is unchanged.
    assert_eq!(held.status, RunStatus::Cancelled);
    assert_eq!(remote.state.runtime.runs.len(), 1);
    assert_eq!(crate::scheduler::phase(held), control_core::scheduling::Phase::Inactive);
    assert_eq!(remote.state.chats[0].workspace.as_deref(), Some("last-good"));
    assert!(crate::design::pending(&remote.state, &chat).is_empty());
    assert!(
        run(&mut remote, "control_chat_requests", &json!({"id":chat}))
            .unwrap()
            .contains("Nothing")
    );
}

#[test]
fn design_ask_in_a_named_chat_never_pauses_a_turn() {
    let mut remote = Local::new();
    let busy = created(&run(&mut remote, "control_chat_create", &json!({})).unwrap());
    run(
        &mut remote,
        "control_chat_send",
        &json!({"id":busy,"message":"Build the parser"}),
    )
    .unwrap();
    let refused = run(
        &mut remote,
        "control_design_ask",
        &json!({"id":busy,"question":"Now?","options":["Yes","No"]}),
    )
    .unwrap_err();
    assert!(refused.to_string().contains("Decisions DM"), "{refused}");
    let idle = created(&run(&mut remote, "control_chat_create", &json!({})).unwrap());
    let asked = question(
        &run(
            &mut remote,
            "control_design_ask",
            &json!({"id":idle,"question":"Now?","options":["Yes","No"]}),
        )
        .unwrap(),
    );
    assert!(crate::design::desk(&remote.state).is_none());
    assert!(
        run(&mut remote, "control_chat_requests", &json!({"id":idle}))
            .unwrap()
            .contains(&asked)
    );
    // Invalid input is refused before anything is recorded.
    assert!(
        run(
            &mut remote,
            "control_design_ask",
            &json!({"question":"Only one?","options":["Yes"]})
        )
        .is_err()
    );
    // A cancelled question ends without an answer and is never retried as a turn.
    remote
        .tool("control_chat_send", json!({"id":idle,"message":"/cancel"}))
        .unwrap();
    assert!(
        !run(&mut remote, "control_chat_requests", &json!({"id":idle}))
            .unwrap()
            .contains(&asked)
    );
    let run_id = remote
        .state
        .runtime
        .runs
        .iter()
        .find(|r| crate::design::asked(r))
        .unwrap()
        .id()
        .to_string();
    remote.state.runtime.retry(&run_id);
    assert_eq!(
        remote.state.runtime.runs.get(&run_id).unwrap().status,
        RunStatus::Cancelled
    );
}

/// Pins the chat bridge's envelopes, including malformed input.
#[test]
fn chat_bridge_envelopes_are_pinned() {
    let mut connect = || -> io::Result<Local> { Ok(Local::new()) };
    let mut connection = None;
    let init = dispatch(
        &mut connect,
        &mut connection,
        &json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}),
    );
    assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
    assert_eq!(init["result"]["capabilities"], json!({"tools":{}}));
    assert_eq!(
        init["result"]["serverInfo"],
        json!({"name":"control-chat","version":env!("CARGO_PKG_VERSION")})
    );
    assert!(
        init["result"]["instructions"]
            .as_str()
            .unwrap()
            .starts_with("Drive Control chats as the local operator")
    );
    assert_eq!(init.as_object().unwrap().len(), 3);
    for (request, expected) in [
        (
            json!({"jsonrpc":"2.0","id":2,"method":"initialize","params":{"protocolVersion":"1999-01-01"}}),
            None,
        ),
        (
            json!({"jsonrpc":"2.0","id":3,"method":"ping"}),
            Some(json!({"jsonrpc":"2.0","id":3,"result":{}})),
        ),
        (
            json!({"jsonrpc":"1.0","id":4,"method":"ping"}),
            Some(json!({"jsonrpc":"2.0","id":4,"error":{"code":-32600,"message":"Invalid JSON-RPC request"}})),
        ),
        (
            json!({"id":5,"method":"tools/list"}),
            Some(json!({"jsonrpc":"2.0","id":5,"error":{"code":-32600,"message":"Invalid JSON-RPC request"}})),
        ),
        (
            json!({"jsonrpc":"2.0","id":6,"method":"resources/list"}),
            Some(json!({"jsonrpc":"2.0","id":6,"error":{"code":-32601,"message":"Method not found"}})),
        ),
        (
            json!({"jsonrpc":"2.0","method":"ping"}),
            Some(json!({"jsonrpc":"2.0","id":null,"result":{}})),
        ),
        (
            json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"nope"}}),
            Some(
                json!({"jsonrpc":"2.0","id":7,"result":{"content":[{"type":"text","text":"Unknown tool. This bridge serves chat tools only."}],"isError":true}}),
            ),
        ),
        (
            json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"control_chats_list","arguments":[]}}),
            Some(
                json!({"jsonrpc":"2.0","id":8,"result":{"content":[{"type":"text","text":"Arguments must be an object."}],"isError":true}}),
            ),
        ),
    ] {
        let response = dispatch(&mut connect, &mut connection, &request);
        match expected {
            Some(expected) => assert_eq!(response, expected, "{request}"),
            None => assert_eq!(response["result"]["protocolVersion"], "2025-11-25"),
        }
    }
    let listed = dispatch(
        &mut connect,
        &mut connection,
        &json!({"jsonrpc":"2.0","id":9,"method":"tools/list"}),
    );
    let mut expected = definitions(false, crate::permissions::read().mcp_approvals);
    expected.extend(
        crate::operator_integrations::definitions()
            .into_iter()
            .filter(|tool| tool["name"].as_str().is_some_and(crate::tool_registry::bridge_forward)),
    );
    assert_eq!(listed, json!({"jsonrpc":"2.0","id":9,"result":{"tools":expected}}));
    let ok = dispatch(
        &mut connect,
        &mut connection,
        &json!({"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"control_chats_list"}}),
    );
    assert_eq!(ok["result"]["content"][0]["type"], "text");
    assert_eq!(
        (ok["result"]["isError"].clone(), ok["result"].as_object().unwrap().len()),
        (json!(false), 2)
    );
}

/// The bridge validates a model with the selection grammar itself, so every
/// form reaches the server and nothing else does.
#[test]
fn named_accounts_and_pools_pass_the_bridge_and_reach_the_parser() {
    let mut remote = Local::new();
    remote.state.runtime.accounts =
        crate::accounts::Store::parse(br#"{"accounts":[{"backend":"codex","name":"second","kind":"subscription"}]}"#)
            .unwrap();
    let text = run(
        &mut remote,
        "control_chat_create",
        &json!({"model":"codex+second:gpt-6.1-sol"}),
    )
    .unwrap();
    assert!(text.contains("Future turns use codex+second:gpt-6.1-sol"), "{text}");
    let id = created(&text);
    let pooled = run(
        &mut remote,
        "control_chat_model",
        &json!({"id":id,"model":"codex+*:gpt-6.1-sol"}),
    )
    .unwrap();
    assert!(pooled.contains("Future turns use codex+*:gpt-6.1-sol"), "{pooled}");
    // An unknown account is the server's refusal, listing the accounts there are.
    let missing = run(
        &mut remote,
        "control_chat_model",
        &json!({"id":id,"model":"codex+nope:gpt-6.1-sol"}),
    )
    .unwrap_err();
    assert!(
        missing.to_string().contains("Accounts of codex: default, second."),
        "{missing}"
    );
    // The grammar's own refusals stop at the bridge, before the server.
    remote.calls.clear();
    for model in [
        "codex+a+b:m",
        "codex: m",
        "x\n/open /etc",
        "codex:m@a@b",
        "codex+Second:m",
    ] {
        let refused = run(&mut remote, "control_chat_model", &json!({"id":id,"model":model})).unwrap_err();
        assert!(refused.to_string().starts_with("model: "), "{model}: {refused}");
    }
    assert!(remote.calls.is_empty(), "{:?}", remote.calls);
}

/// A queued turn held by its account's cooldown says so through the chat MCP,
/// in the one wording, and a pile of held turns sends one Discord notice.
#[test]
fn a_held_turn_says_why_in_chat_read_and_chats_list() {
    let mut remote = Local::new();
    let id = created(&run(&mut remote, "control_chat_create", &json!({"title":"Held"})).unwrap());
    run(
        &mut remote,
        "control_chat_send",
        &json!({"id":id,"message":"Build a farm"}),
    )
    .unwrap();
    let codex = crate::providers::Target {
        backend: crate::backend::Backend::Codex,
        ..Default::default()
    };
    remote
        .state
        .runtime
        .runs
        .iter_mut()
        .for_each(|run| run.target = codex.clone());
    let now = crate::providers::accounts::now();
    let runtime = &mut remote.state.runtime;
    runtime.account_status = runtime.account_status.ended(
        crate::backend::Backend::Codex,
        &crate::accounts::AccountName::implicit(),
        now,
        crate::accounts::Ended::Limited(None),
        now,
    );
    let held = "Held: codex account default reached its usage limit; retrying at ";
    let clear = "Clear on the providers page or run `control accounts clear codex default`.";
    let read = run(&mut remote, "control_chat_read", &json!({"id":id})).unwrap();
    assert!(
        read.contains(held) && read.contains("UTC (in 5m). ") && read.contains(clear),
        "{read}"
    );
    let listed = run(&mut remote, "control_chats_list", &json!({})).unwrap();
    assert!(
        listed.contains(&format!("{id} [queued]")) && listed.contains(held),
        "{listed}"
    );
    // One notice for the chat and account, however many turns it holds.
    let second = remote.state.runtime.runs[0].clone().with_id("run-held-second");
    remote.state.runtime.runs.push(second);
    let notices = crate::providers::accounts::held_notices(&remote.state.runtime);
    assert_eq!(notices.len(), 2, "{notices:?}");
    assert_eq!(notices.iter().filter(|(_, notice)| notice.is_some()).count(), 1);
    assert!(notices[0].1.as_deref().is_some_and(|text| text.starts_with(held)));
    remote.state.runtime.runs[0].emitted = Some(RunStatus::Queued);
    remote.state.runtime.runs[1].emitted = Some(RunStatus::Queued);
    assert!(crate::providers::accounts::held_notices(&remote.state.runtime).is_empty());
    let mut third = remote.state.runtime.runs[0].clone().with_id("run-held-third");
    third.emitted = None;
    remote.state.runtime.runs.push(third);
    assert_eq!(
        crate::providers::accounts::held_notices(&remote.state.runtime),
        [(2, None)],
        "an earlier notice still covers it"
    );
}

#[test]
fn chat_goal_sends_one_goal_command_and_shows_refusals() {
    let mut remote = Local::new();
    let id = created(&run(&mut remote, "control_chat_create", &json!({})).unwrap());
    remote.calls.clear();
    assert!(
        run(
            &mut remote,
            "control_chat_goal",
            &json!({"id":id,"goal":"x > 1\n/open /etc"})
        )
        .is_err()
    );
    assert!(remote.calls.is_empty(), "{:?}", remote.calls);
    assert!(
        run(&mut remote, "control_chat_goal", &json!({"id":id}))
            .unwrap()
            .starts_with("No goal.")
    );
    // A DM that is not a bot cannot be re-woken, so the goal is refused.
    let refused = run(
        &mut remote,
        "control_chat_goal",
        &json!({"id":id,"goal":"stone_placed >= 300"}),
    )
    .unwrap_err();
    assert!(refused.to_string().contains("/bot on"), "{refused}");
}

/// Knowledge → Review's form, as the operator posts it.
fn operator_review(state: &mut crate::State, id: &str, decision: &str) -> String {
    let body = format!(
        "id={}&decision={decision}&response=json",
        id.trim_start_matches("claim:")
    );
    let out = crate::knowledge::handle(
        state,
        crate::storage::save,
        "POST",
        "/review",
        &Default::default(),
        body.as_bytes(),
        crate::Sidebar::Open,
    )
    .unwrap()
    .into_bytes();
    String::from_utf8(out).unwrap()
}
fn proposed_id(text: &str) -> String {
    text.strip_prefix("Proposed ")
        .unwrap()
        .split(' ')
        .next()
        .unwrap()
        .to_owned()
}

#[test]
fn knowledge_proposals_wait_for_the_operator_then_become_searchable() {
    let mut remote = Local::new();
    let text = run(
        &mut remote,
        "control_knowledge_propose",
        &json!({"name":"pr-merge-workflow","description":"Local checks before push","type":"feedback",
            "body":"Run the checks, open a PR, never merge. See [[design-philosophy]].","reason":"Standing direction"}),
    )
    .unwrap();
    let id = proposed_id(&text);
    assert!(
        text.contains("[pending]") && text.contains("Nothing is written"),
        "{text}"
    );
    // Pending: listed as the caller's and as an operator request, never readable as knowledge.
    let mine = run(&mut remote, "control_knowledge_proposals", &json!({})).unwrap();
    assert!(mine.contains(&format!("{id} [pending] note")), "{mine}");
    assert!(
        run(
            &mut remote,
            "control_knowledge_read",
            &json!({"name":"pr-merge-workflow"})
        )
        .is_err()
    );
    let searched = run(&mut remote, "control_knowledge_search", &json!({"query":"checks"})).unwrap();
    assert!(searched.starts_with("No matches"), "{searched}");
    let listed = run(&mut remote, "control_knowledge_list", &json!({})).unwrap();
    assert!(listed.starts_with("Notes 0–0 of 0") && listed.contains(&id), "{listed}");
    let desk = crate::design::desk(&remote.state).unwrap().to_owned();
    let requests = run(&mut remote, "control_chat_requests", &json!({"id":desk})).unwrap();
    assert!(requests.contains(&format!("knowledge {id}")), "{requests}");
    // The bridge cannot decide it unless the operator enabled knowledge decisions.
    assert!(
        run(
            &mut remote,
            "control_chat_decide",
            &json!({"id":desk,"kind":"knowledge","request":id,"decision":"allow"})
        )
        .is_err()
    );
    assert!(remote.decisions.is_empty());

    assert!(operator_review(&mut remote.state, &id, "accepted").starts_with("HTTP/1.1 200"));
    let found = run(
        &mut remote,
        "control_knowledge_search",
        &json!({"query":"merge checks"}),
    )
    .unwrap();
    assert!(found.contains("pr-merge-workflow.md (score"), "{found}");
    let read = run(
        &mut remote,
        "control_knowledge_read",
        &json!({"name":"pr-merge-workflow"}),
    )
    .unwrap();
    assert!(
        read.contains("Path: feedback/pr-merge-workflow") && read.contains("Description: Local checks before push"),
        "{read}"
    );
    let listed = run(&mut remote, "control_knowledge_list", &json!({})).unwrap();
    assert!(
        listed.contains("feedback/pr-merge-workflow · pr-merge-workflow.md — Local checks before push [rev 1"),
        "{listed}"
    );
    assert!(listed.contains("unresolved: design-philosophy"), "{listed}");
    let looked = run(
        &mut remote,
        "control_knowledge_lookup",
        &json!({"name":"design-philosophy"}),
    )
    .unwrap();
    assert!(
        looked.contains("No note named design-philosophy") && looked.contains("Backlinks: pr-merge-workflow ("),
        "{looked}"
    );
    let mine = run(
        &mut remote,
        "control_knowledge_proposals",
        &json!({"status":"accepted"}),
    )
    .unwrap();
    assert!(mine.contains(&format!("{id} [accepted]")), "{mine}");

    // An update names the revision it read; the operator rejects this one.
    let stale = run(
        &mut remote,
        "control_knowledge_propose",
        &json!({"name":"pr-merge-workflow","body":"x","reason":"y","base_revision":7}),
    );
    assert!(stale.is_err());
    let update = proposed_id(
        &run(
            &mut remote,
            "control_knowledge_propose",
            &json!({"name":"pr-merge-workflow","body":"Rewritten","reason":"Clearer","base_revision":1}),
        )
        .unwrap(),
    );
    assert!(operator_review(&mut remote.state, &update, "rejected").starts_with("HTTP/1.1 200"));
    let read = run(
        &mut remote,
        "control_knowledge_read",
        &json!({"name":"pr-merge-workflow"}),
    )
    .unwrap();
    assert!(read.contains("revision 1") && !read.contains("Rewritten"), "{read}");
    let mine = run(&mut remote, "control_knowledge_proposals", &json!({})).unwrap();
    assert!(mine.contains(&format!("{update} [rejected]")), "{mine}");
}

/// No knowledge tool on this bridge, whatever its arguments, accepts a
/// proposal or writes note content: only the operator's review does, or
/// `control_chat_decide` when the operator enabled knowledge decisions.
#[test]
fn no_knowledge_tool_admits_knowledge_without_the_operator() {
    let mut remote = Local::new();
    let proposal = json!({"name":"note","body":"[[note]]","reason":"r"});
    let id = proposed_id(&run(&mut remote, "control_knowledge_propose", &proposal).unwrap());
    let attempts = [
        ("control_knowledge_propose", proposal.clone()),
        (
            "control_knowledge_propose",
            json!({"name":"note","body":"b","reason":"r","base_revision":1}),
        ),
        (
            "control_knowledge_propose",
            json!({"name":"other","body":"b","reason":"r","decision":"accepted","id":0}),
        ),
        (
            "control_knowledge_propose",
            json!({"name":"other","body":"b","reason":"r","chat":"not-a-chat"}),
        ),
        ("control_knowledge_proposals", json!({"status":"pending"})),
        ("control_knowledge_list", json!({"type":"none"})),
        ("control_knowledge_read", json!({"id":id})),
        ("control_knowledge_search", json!({"query":"note"})),
        ("control_knowledge_lookup", json!({"name":"note"})),
        ("control_knowledge_folder_create", json!({"path":"Work/Control"})),
        ("control_knowledge_folders", json!({})),
        (
            "control_knowledge_move",
            json!({"id":"missing","revision":1,"folder":"Work/Control"}),
        ),
    ];
    for (tool, args) in attempts {
        let _ = run(&mut remote, tool, &args);
        assert!(remote.decisions.is_empty(), "{tool} decided");
        assert!(remote.state.documents.is_empty(), "{tool} wrote a note");
        assert!(
            remote
                .state
                .collective
                .proposals
                .iter()
                .all(|p| p.status == crate::collective::ProposalStatus::Pending),
            "{tool} admitted a proposal"
        );
    }
    // Every call they made went to a knowledge tool or a read.
    assert!(
        remote
            .calls
            .iter()
            .all(|(name, _)| name.starts_with("control_knowledge_") && name != "control_knowledge_review"),
        "{:?}",
        remote.calls
    );
    // The operator endpoint offers no knowledge tool that reviews/decides proposals
    // (operator review goes through `control.gate.decide`; `control.knowledge.save`
    // is direct operator authoring and is not exposed to chat/worker tools).
    let tools = crate::tool_registry::http_definitions();
    let knowledge = tools
        .iter()
        .filter_map(|t| t["name"].as_str())
        .filter(|n| n.contains("knowledge"))
        .collect::<Vec<_>>();
    assert_eq!(
        knowledge,
        [
            "control_knowledge_search",
            "control_knowledge_read",
            "control_knowledge_lookup",
            "control_knowledge_list",
            "control_knowledge_proposals",
            "control_knowledge_propose",
            "control_knowledge_folders",
            "control_knowledge_folder_create",
            "control_knowledge_move",
            "control_knowledge_graph",
            "control_knowledge_neighbors",
            "control_knowledge_subgraph",
            "control_knowledge_stale",
            "control_knowledge_save",
        ]
    );
    // With knowledge decisions enabled, control_chat_decide goes through the operator's review form.
    let enabled = Approvals {
        knowledge: true,
        ..Default::default()
    };
    let desk = crate::design::desk(&remote.state).unwrap().to_owned();
    call(
        &mut remote,
        "control_chat_decide",
        &json!({"id":desk,"kind":"knowledge","request":id,"decision":"allow"}),
        enabled,
    )
    .unwrap();
    assert_eq!(remote.decisions, [format!("knowledge {id} true false")]);
}
