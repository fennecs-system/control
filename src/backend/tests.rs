use super::*;

#[test]
fn registrations_agree_with_persisted_ids_and_execution_modes() {
    for backend in Backend::ALL {
        let id = backend.id();
        assert_eq!(Backend::named(id), Some(backend));
        assert_eq!(serde_json::to_string(&backend).unwrap(), format!("\"{id}\""));
        let command = Backend::command(id).map(|(selected, _)| selected);
        assert_eq!(command, (!backend.runs_control_loop()).then_some(backend));
    }
    assert!(Backend::command("unknown").is_none());
}
