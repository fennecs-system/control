use super::*;

#[test]
fn every_operator_surface_discovers_setup_and_documents_without_worker_vault_access() {
    for name in [
        "control_google",
        "control_secrets",
        "control_google_doc",
        "control_google_sheet",
    ] {
        assert!(
            crate::tool_registry::http_definitions()
                .iter()
                .any(|tool| tool["name"] == name)
        );
        assert!(
            crate::mcp_stdio::local_definitions()
                .iter()
                .any(|tool| tool["name"] == name)
        );
        assert!(crate::tool_registry::bridge_forward(name));
    }
    let workers = crate::tool_registry::worker_definitions(true);
    assert!(!workers.iter().any(|tool| matches!(
        tool["name"].as_str(),
        Some(
            "control_google"
                | "control_secrets"
                | "control_github_create_pr"
                | "control_github_merge_pr"
                | "control_github_workflow_dispatch"
        )
    )));
    assert!(!crate::tool_registry::bridge_forward("control_github_create_pr"));
    assert!(!crate::tool_registry::bridge_forward("control_github_merge_pr"));
    assert!(!crate::tool_registry::bridge_forward(
        "control_github_workflow_dispatch"
    ));
    assert!(
        crate::tool_registry::http_definitions()
            .iter()
            .any(|tool| tool["name"] == "control_github_create_pr")
    );
    assert!(
        crate::tool_registry::http_definitions()
            .iter()
            .any(|tool| tool["name"] == "control_github_workflow_dispatch")
    );
    let doc = definitions()
        .into_iter()
        .find(|tool| tool["name"] == "control_google_doc")
        .unwrap();
    assert!(
        doc["inputSchema"]["required"]
            .as_array()
            .unwrap()
            .contains(&json!("chat_id"))
    );
    let worker_doc = workers
        .iter()
        .find(|tool| tool["name"] == "control_google_doc")
        .unwrap();
    assert!(
        worker_doc["inputSchema"]["properties"]["chat_id"].is_null(),
        "workers cannot choose a different chat's grants"
    );
}

#[test]
fn secret_values_are_rejected_in_mcp_without_echoing_them() {
    let shared = crate::store::Store::new(crate::State::default());
    for (tool, input) in [
        (
            "control_secrets",
            json!({"args":["add","google-client-secret"],"value":"CANARY-private-value"}),
        ),
        (
            "control_google",
            json!({"action":"client","client_secret":"CANARY-private-value"}),
        ),
    ] {
        let result = call(&shared, tool, &input);
        assert_eq!(result["isError"], true);
        assert!(!result.to_string().contains("CANARY-private-value"));
    }
}

#[test]
fn operator_document_calls_require_a_real_chat_before_any_network_or_vault_access() {
    let shared = crate::store::Store::new(crate::State::default());
    let input = json!({"chat_id":"missing-chat","document":"d","action":"read"});
    let result = call(&shared, "control_google_doc", &input);
    assert_eq!(result["isError"], true);
    assert!(result.to_string().contains("Unknown Control chat"));
}

#[test]
fn private_entry_errors_never_reflect_the_body() {
    let secrets = crate::node_secrets::NodeSecrets::at(None, std::time::Duration::ZERO);
    let response = crate::secrets_web::http(
        &secrets,
        "POST",
        "/secrets/value?name=INVALID",
        b"CANARY-private-value",
        crate::Sidebar::Open,
        crate::navigation::SidebarDms::empty,
    )
    .unwrap();
    let crate::server::routes::Response::Built(bytes) = response else {
        panic!("built reply")
    };
    let text = String::from_utf8(bytes).unwrap();
    assert!(text.starts_with("HTTP/1.1 400"));
    assert!(!text.contains("CANARY-private-value"));
}

#[test]
fn source_import_refuses_symlinks_and_public_files_without_echoing_values() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let root = crate::test_support::scratch("private-source");
    std::fs::create_dir_all(&root).unwrap();
    let source = root.join("value");
    std::fs::write(&source, b"CANARY-private-value").unwrap();
    std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o644)).unwrap();
    let error = private_source(&source).unwrap_err().to_string();
    assert!(!error.contains("CANARY-private-value"));
    std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(&**private_source(&source).unwrap(), b"CANARY-private-value");
    symlink(&source, root.join("link")).unwrap();
    assert!(private_source(&root.join("link")).is_err());
    std::fs::remove_dir_all(root).unwrap();
}
