//! Creation is a separate capability: it never grants access to an existing file.
use crate::{
    Allowed, Body, DocumentId, Error, FileId, HttpRequest, Invalid, Limits, Method, Mode, Op, Policy, Text,
    TokenSource, Transport, UnixSeconds, authorize, execute,
};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Clone, Debug)]
pub struct CreateDoc {
    title: String,
    text: Option<Text>,
}
impl CreateDoc {
    pub fn from_args(args: &Value, limits: &Limits) -> Result<Self, Invalid> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Input {
            action: String,
            title: String,
            text: Option<String>,
        }
        let input = Input::deserialize(args)
            .map_err(|_| Invalid("Create needs action, title and optional text; no document id"))?;
        if input.action != "create" || input.title.trim().is_empty() || input.title.chars().count() > 200 {
            return Err(Invalid("Create needs a title of 1–200 characters"));
        }
        Ok(Self {
            title: input.title,
            text: input
                .text
                .filter(|text| !text.is_empty())
                .map(|text| Text::new(text, false, limits))
                .transpose()?,
        })
    }
}

/// A successful creation remains successful if the subsequent text insertion fails.
/// Returning its id prevents a retry from accidentally creating another document.
pub struct Created {
    pub document: DocumentId,
    pub title: String,
    pub text: String,
    pub initialization_error: Option<Error>,
}
impl Created {
    pub fn to_json(&self) -> Value {
        json!({"created": true, "document": self.document.as_str(), "url": format!("https://docs.google.com/document/d/{}/edit", self.document.as_str()), "title": self.title, "initialized": self.initialization_error.is_none(), "initialization_error": self.initialization_error.map(|e| e.to_string()), "message": "Document created. Later edits require this chat's write approval. If initialization failed, edit this document rather than creating another."})
    }
}

pub fn create_document(
    draft: &CreateDoc,
    transport: &impl Transport,
    tokens: &impl TokenSource,
    limits: &Limits,
    now: UnixSeconds,
) -> Result<Created, Error> {
    let request = HttpRequest {
        method: Method::Post,
        url: "https://docs.googleapis.com/v1/documents".into(),
        body: Some(Body::Json(json!({"title": draft.title}))),
    };
    let response = transport
        .send(&request, Some(&tokens.token(now).map_err(Error::Token)?))
        .map_err(Error::Transport)?;
    let body = crate::response::body(&response, limits)?;
    let document = body["documentId"]
        .as_str()
        .and_then(|id| DocumentId::try_from(id).ok())
        .ok_or(Error::Unrecognized)?;
    let mut created = Created {
        document: document.clone(),
        title: draft.title.clone(),
        text: String::new(),
        initialization_error: None,
    };
    if let Some(text) = &draft.text {
        // This temporary authority applies only to the id just returned by Google.
        // It is never persisted in the chat's grants.
        let policy = Policy(vec![Allowed {
            file: FileId::Document(document.clone()),
            mode: Mode::ReadWrite,
        }]);
        let op = authorize(
            &policy,
            Op::AppendText {
                doc: document,
                text: text.clone(),
            },
        )
        .expect("new document matches temporary authority");
        match execute(&op, transport, tokens, limits, now) {
            Ok(_) => created.text = text.as_str().to_owned(),
            Err(error) => created.initialization_error = Some(error),
        }
    }
    Ok(created)
}

#[cfg(test)]
mod tests;
