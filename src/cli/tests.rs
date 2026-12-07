use super::*;
use serde_json::json;

#[test]
fn tool_discovery_lists_and_selects_schemas() {
    let result = json!({"tools":[{"name":"control.example","description":"One\n concise description", "inputSchema":{"type":"object"}}]});
    let parse = |args: &[&str]| args.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    assert_eq!(
        ToolDiscovery::parse(&parse(&["--list"]))
            .unwrap()
            .render(&result)
            .unwrap(),
        "control.example\tOne concise description"
    );
    let output = ToolDiscovery::parse(&parse(&["--list", "--json"]))
        .unwrap()
        .render(&result)
        .unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&output).unwrap(),
        result["tools"]
    );
    let output = ToolDiscovery::parse(&parse(&["--schema", "control.example"]))
        .unwrap()
        .render(&result)
        .unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&output).unwrap(),
        result["tools"][0]["inputSchema"]
    );
    assert!(
        ToolDiscovery::parse(&parse(&["--schema", "missing"]))
            .unwrap()
            .render(&result)
            .is_err()
    );
    for args in [
        vec!["--schema"],
        vec!["--list", "unexpected"],
        vec!["--schema", "name", "extra"],
    ] {
        assert!(ToolDiscovery::parse(&parse(&args)).is_err());
    }
}
