use super::*;
use control_google::{AccessToken, DocumentId, FileId, HttpRequest, HttpResponse, TransportError};
use std::cell::RefCell;

const DOC: &str = "1AbCdEfGhIjKlMnOpQrStUvWxYz0123456789_-abcd";
const CANARY: &str = "ya29.CANARY-tool-token-41d0";
const NOW: UnixSeconds = UnixSeconds(1_800_000_000);

fn chat() -> Chat {
    Chat("c-1".into())
}
fn granted(mode: Mode) -> Records {
    let mut grants = Records::default();
    let access = Access::Google {
        file: FileId::Document(DocumentId::try_from(DOC).unwrap()),
        mode,
    };
    grants
        .ask(&chat(), access, RequestId("g-0".into()), control_grants::UnixSeconds(1))
        .unwrap();
    grants
        .decide(
            control_grants::ByOperator::person(),
            |_| true,
            &RequestId("g-0".into()),
            control_grants::Decision::Allow,
            control_grants::UnixSeconds(2),
        )
        .unwrap();
    grants
}
fn read() -> Value {
    json!({"action": "read", "document": DOC})
}
fn append() -> Value {
    json!({"action": "append", "document": DOC, "text": "Walls done."})
}

#[test]
fn creation_needs_no_file_grant_but_later_edits_do() {
    let grants = Records::default();
    assert!(matches!(
        plan(
            &grants,
            "c-1",
            "control_google_doc",
            &json!({"action":"create", "title":"Hello", "text":"Hello world"})
        ),
        Ok(Plan::Create { .. })
    ));
    assert_eq!(grants.waiting().count(), 0);
    assert!(matches!(
        plan(&grants, "c-1", "control_google_doc", &append()),
        Ok(Plan::Ask { .. })
    ));
}

#[test]
fn reading_a_linked_doc_is_automatic_but_writing_requires_one_grant() {
    assert!(matches!(
        plan(
            &Records::default(),
            "c-1",
            "control_google_sheet",
            &json!({"action":"read", "spreadsheet":DOC, "range":"A1:B2"})
        ),
        Ok(Plan::Ask {
            access: Access::Google { mode: Mode::Read, .. },
            ..
        })
    ));
    assert!(matches!(
        plan(&Records::default(), "c-1", "control_google_doc", &read()),
        Ok(Plan::Document { .. })
    ));
    assert!(matches!(
        plan(&Records::default(), "c-1", "control_google_doc", &append()),
        Ok(Plan::Ask {
            access: Access::Google {
                mode: Mode::ReadWrite,
                ..
            },
            ..
        })
    ));
    let grants = granted(Mode::ReadWrite);
    for args in [read(), append()] {
        assert!(matches!(
            plan(&grants, "c-1", "control_google_doc", &args),
            Ok(Plan::Document { .. })
        ));
    }
    assert_eq!(grants.waiting().count(), 0);
}

/// Answers Google API requests from a script and counts them.
struct Google {
    sent: RefCell<usize>,
    status: u16,
}
impl Transport for Google {
    fn send(&self, request: &HttpRequest, bearer: Option<&AccessToken>) -> Result<HttpResponse, TransportError> {
        *self.sent.borrow_mut() += 1;
        assert!(request.url.starts_with("https://docs.googleapis.com/"));
        assert_eq!(bearer.map(AccessToken::expose), Some(CANARY));
        Ok(HttpResponse {
            status: self.status,
            body: json!({"title": "Plan", "body": {"content": [{"paragraph": {"elements": [{"textRun": {"content": format!("token {CANARY}?\n")}}]}}]}})
                .to_string()
                .into_bytes(),
        })
    }
}
struct Canary;
impl TokenSource for Canary {
    fn token(&self, _: UnixSeconds) -> Result<control_google::AccessToken, TokenError> {
        Ok(control_google::AccessToken::new(CANARY.into()))
    }
}

#[test]
fn editing_an_unlisted_document_becomes_one_request_and_no_google_call() {
    let mut grants = Records::default();
    let Ok(Plan::Ask { chat, access }) = plan(&grants, "c-1", "control_google_doc", &append()) else {
        panic!("an unlisted document is asked for")
    };
    let answer = ask(&mut grants, &chat, access.clone(), RequestId("g-1".into()), 1);
    let text = answer.to_string();
    assert!(text.contains("requested"), "{text}");
    assert!(text.contains("do not wait"), "{text}");
    assert_eq!(grants.waiting().count(), 1);
    // Asking again finds the same request.
    let again = ask(&mut grants, &chat, access, RequestId("g-2".into()), 2).to_string();
    assert!(again.contains("g-1"), "{again}");
    assert_eq!(grants.waiting().count(), 1);
    assert_eq!(grants.granted(&chat).count(), 0, "asking grants nothing");
}

#[test]
fn a_read_only_grant_refuses_a_write_and_asks_for_read_write() {
    let grants = granted(Mode::Read);
    assert!(matches!(
        plan(&grants, "c-1", "control_google_doc", &read()),
        Ok(Plan::Document { .. })
    ));
    let Ok(Plan::Ask { access, .. }) = plan(&grants, "c-1", "control_google_doc", &append()) else {
        panic!("a write on a read-only grant is not run")
    };
    assert!(matches!(
        access,
        Access::Google {
            mode: Mode::ReadWrite,
            ..
        }
    ));
    // Reads are automatic; write grants remain scoped to one chat.
    assert!(matches!(
        plan(&grants, "c-2", "control_google_doc", &append()),
        Ok(Plan::Ask { .. })
    ));
    assert!(matches!(
        plan(&granted(Mode::ReadWrite), "c-1", "control_google_doc", &append()),
        Ok(Plan::Document { .. })
    ));
}

#[test]
fn the_drive_cannot_be_listed_or_searched() {
    let grants = granted(Mode::ReadWrite);
    for action in ["list", "search", "find"] {
        assert!(
            plan(
                &grants,
                "c-1",
                "control_google_doc",
                &json!({"action": action, "document": DOC})
            )
            .is_err()
        );
    }
    for name in ["control_google_drive", "control_google_search", "control_google"] {
        assert!(plan(&grants, "c-1", name, &read()).is_err(), "{name}");
    }
    assert!(definitions().iter().all(|tool| {
        let actions = tool["inputSchema"]["properties"]["action"]["enum"].to_string();
        !actions.contains("list") && !actions.contains("search")
    }));
}

#[test]
fn an_allowed_call_reaches_google_once_and_never_shows_the_token() {
    let grants = granted(Mode::Read);
    let Ok(Plan::Document { authorized, .. }) = plan(&grants, "c-1", "control_google_doc", &read()) else {
        panic!("an allowed read runs")
    };
    let google = Google {
        sent: RefCell::new(0),
        status: 200,
    };
    let result = run(&authorized, &google, &Canary, NOW);
    assert_eq!(*google.sent.borrow(), 1);
    // The document's own text is the agent's to read (it is untrusted
    // data); the token never comes from Control itself.
    let shown = result.to_string().replace(&format!("token {CANARY}?"), "");
    assert!(!shown.contains(CANARY), "{shown}");
    assert!(shown.contains("untrusted"));
    let denied = run(
        &authorized,
        &Google {
            sent: RefCell::new(0),
            status: 403,
        },
        &Canary,
        NOW,
    );
    assert!(!denied.to_string().contains(CANARY));
    assert!(denied.to_string().contains("Google denied access"), "{denied}");
}
