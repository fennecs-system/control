//! Virtual grouping plans. No directory on the host is created or mounted.
use super::Document;
use control_journal::snapshot::Part;
use control_knowledge::{Folder, Kind, Note};
use std::collections::BTreeSet;
const INVALID: &str = "Use a relative folder path with 1–8 non-empty names, up to 240 characters, without dot segments, backslashes or control characters.";

pub fn selected(input: &str) -> Result<Option<String>, &'static str> {
    if input.chars().all(|c| c.is_whitespace() && !c.is_control()) {
        Ok(None)
    } else {
        Folder::of(input)
            .map(|folder| Some(folder.as_str().to_owned()))
            .ok_or(INVALID)
    }
}
pub fn path(document: &Document) -> &str {
    document
        .folder
        .as_deref()
        .unwrap_or_else(|| kind_path(Note::parse(&document.body).kind))
}
pub fn kind_path(kind: Option<Kind>) -> &'static str {
    kind.map_or("notes", Kind::as_str)
}
pub fn remember(explicit: &[String], folder: Option<&str>) -> Vec<String> {
    explicit
        .iter()
        .cloned()
        .chain(folder.map(str::to_owned))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}
pub fn paths(documents: &[Part<Document>], explicit: &[String]) -> Vec<String> {
    let mut paths: Vec<_> = explicit
        .iter()
        .map(String::as_str)
        .chain(documents.iter().map(|d| path(d)))
        .filter_map(Folder::of)
        .flat_map(|folder| folder.ancestors().map(str::to_owned).collect::<Vec<_>>())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    paths.sort_by(|a, b| a.split('/').cmp(b.split('/')));
    paths
}
pub fn link(mode: &str, folder: &str) -> String {
    let url = reqwest::Url::parse_with_params("http://control.invalid/knowledge", [("mode", mode), ("folder", folder)])
        .expect("static knowledge URL");
    format!("/knowledge?{}", url.query().unwrap_or_default())
}
pub fn picker(selected: &str, paths: &[String]) -> String {
    let options: String = paths
        .iter()
        .map(|path| format!("<option value='{}'></option>", crate::escape(path)))
        .collect();
    format!(
        "<label class='note-folder'>Folder<input id='note-folder' name='folder' list='note-folders' maxlength='240' value='{}' placeholder='Default category'><datalist id='note-folders'>{options}</datalist></label>",
        crate::escape(selected)
    )
}

pub enum Edit {
    Create {
        path: String,
    },
    Move {
        id: String,
        revision: u64,
        folder: Option<String>,
    },
}
pub struct Plan {
    folders: Vec<String>,
    document: Option<(usize, Document)>,
    pub path: String,
}
pub fn plan(documents: &[Part<Document>], explicit: &[String], edit: Edit, now: u64) -> Result<Plan, &'static str> {
    match edit {
        Edit::Create { path } => {
            let path = Folder::of(&path).ok_or(INVALID)?.as_str().to_owned();
            let folders = explicit
                .iter()
                .cloned()
                .chain([path.clone()])
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            Ok(Plan {
                folders,
                document: None,
                path,
            })
        }
        Edit::Move { id, revision, folder } => {
            let folder = folder.as_deref().map(selected).transpose()?.flatten();
            let (at, old) = documents
                .iter()
                .enumerate()
                .find(|(_, doc)| doc.id == id)
                .ok_or("Note not found.")?;
            if old.revision != revision {
                return Err("This note changed. Reload it before moving it.");
            }
            let mut document = (**old).clone();
            document.folder = folder;
            document.revision = document.revision.saturating_add(1);
            document.saved_at = Some(now);
            let path = path(&document).to_owned();
            let folders = explicit
                .iter()
                .cloned()
                .chain([self::path(old).to_owned(), path.clone()])
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            Ok(Plan {
                folders,
                document: Some((at, document)),
                path,
            })
        }
    }
}

/// The persistence edge shared by the web form and operator MCP.
pub fn commit(
    state: &mut crate::State,
    edit: Edit,
    save: impl FnOnce(&mut crate::State) -> std::io::Result<()>,
) -> Result<String, &'static str> {
    let plan = plan(&state.documents, &state.note_folders, edit, super::now())?;
    let old_folders = state.note_folders.clone();
    *state.note_folders = plan.folders;
    let old_document = plan
        .document
        .map(|(at, document)| (at, std::mem::replace(&mut state.documents[at], document.into())));
    if save(state).is_err() {
        state.note_folders = old_folders;
        if let Some((at, document)) = old_document {
            state.documents[at] = document;
        }
        return Err("Could not save folders to disk. Retry when storage is available.");
    }
    Ok(plan.path)
}

#[cfg(test)]
mod tests;
