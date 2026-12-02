use super::*;
use crate::{AccessToken, HttpResponse, TokenError, TransportError};
use std::cell::RefCell;

const ID: &str = "1AbCdEfGhIjKlMnOpQrStUvWxYz0123456789_-abcd";
struct Google {
    requests: RefCell<Vec<HttpRequest>>,
    initialize_status: u16,
}
impl Transport for Google {
    fn send(&self, request: &HttpRequest, _: Option<&AccessToken>) -> Result<HttpResponse, TransportError> {
        self.requests.borrow_mut().push(request.clone());
        Ok(if request.url.ends_with("/documents") {
            HttpResponse {
                status: 200,
                body: json!({"documentId": ID}).to_string().into_bytes(),
            }
        } else {
            assert_eq!(
                request.url,
                format!("https://docs.googleapis.com/v1/documents/{ID}:batchUpdate")
            );
            HttpResponse {
                status: self.initialize_status,
                body: b"{}".to_vec(),
            }
        })
    }
}
struct Tokens;
impl TokenSource for Tokens {
    fn token(&self, _: UnixSeconds) -> Result<AccessToken, TokenError> {
        Ok(AccessToken::new("test-only".into()))
    }
}
#[test]
fn initial_text_only_targets_the_new_document_and_failed_initialization_keeps_its_id() {
    let limits = Limits::DEFAULT;
    let draft = CreateDoc::from_args(
        &json!({"action": "create", "title": "Hello", "text": "Hello world"}),
        &limits,
    )
    .unwrap();
    for status in [200, 403] {
        let google = Google {
            requests: RefCell::new(Vec::new()),
            initialize_status: status,
        };
        let created = create_document(&draft, &google, &Tokens, &limits, UnixSeconds(1)).unwrap();
        assert_eq!(created.document.as_str(), ID);
        assert_eq!(created.initialization_error, (status == 403).then_some(Error::Denied));
        assert_eq!(created.text, if status == 200 { "Hello world" } else { "" });
        assert_eq!(google.requests.borrow().len(), 2);
        assert_eq!(
            google.requests.borrow()[0].body,
            Some(Body::Json(json!({"title": "Hello"})))
        );
        assert_eq!(created.to_json()["created"], true);
    }
}
#[test]
fn creation_cannot_be_used_to_write_an_existing_document_or_exceed_limits() {
    for args in [
        json!({"action":"create", "title":"Title", "document":ID}),
        json!({"action":"append", "title":"Title"}),
        json!({"action":"create", "title":" "}),
        json!({"action":"create", "title":"Title", "text":"a".repeat(16001)}),
    ] {
        assert!(CreateDoc::from_args(&args, &Limits::DEFAULT).is_err());
    }
    let google = Google {
        requests: RefCell::new(Vec::new()),
        initialize_status: 500,
    };
    let draft = CreateDoc::from_args(&json!({"action":"create", "title":"Blank"}), &Limits::DEFAULT).unwrap();
    assert!(
        create_document(&draft, &google, &Tokens, &Limits::DEFAULT, UnixSeconds(1))
            .unwrap()
            .initialization_error
            .is_none()
    );
    assert_eq!(google.requests.borrow().len(), 1);
}
