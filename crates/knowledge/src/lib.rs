//! The pure core of Control's knowledge: note names, front matter, `[[links]]`
//! resolved once into an [`Index`] (with backlinks), a bounded search scorer
//! and the graph layout the Knowledge page draws.
//!
//! `std` only, with no clock, I/O or application state: callers pass the
//! entries they hold as borrowed [`Entry`] values and own storage, review and
//! rendering. The page, the operator MCP tools, the chat MCP adapter and the
//! worker tools all read knowledge through these functions.
pub mod folder;
pub mod graph;
pub mod markdown;
pub mod note;
pub mod search;

pub use folder::Folder;
pub use note::{EdgeKind, Kind, Link, Name, Note, Relation};
pub use search::{Hit, Query};
use std::collections::HashMap;

/// One entry as the core reads it: its display title and Markdown body.
#[derive(Clone, Copy, Debug)]
pub struct Entry<'a> {
    pub title: &'a str,
    pub body: &'a str,
}

/// Where a link points once resolved against a set of entries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// The entry at this position.
    Entry(usize),
    /// No entry has this name (yet); shown as a ghost.
    Unresolved(Name),
}

/// A typed outgoing reference (body `[[wikilink]]` or frontmatter relation),
/// resolved against an [`Index`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TypedTarget {
    pub kind: EdgeKind,
    pub target: Target,
}

/// The entries' names, `[[links]]`, and typed frontmatter relations, each
/// parsed and resolved once.
#[derive(Debug)]
pub struct Index {
    names: Vec<Option<Name>>,
    positions: HashMap<Name, usize>,
    links: Vec<Vec<Target>>,
    relations: Vec<Vec<TypedTarget>>,
    backlinks: Vec<Vec<usize>>,
}
impl Index {
    pub fn of(entries: &[Entry<'_>]) -> Self {
        let names: Vec<_> = entries.iter().map(|e| Name::of(e.title)).collect();
        let mut positions: HashMap<Name, usize> = HashMap::with_capacity(names.len());
        for (index, name) in names.iter().enumerate() {
            if let Some(name) = name {
                positions.entry(name.clone()).or_insert(index);
            }
        }
        let resolve = |target: Name| {
            positions
                .get(&target)
                .copied()
                .map_or(Target::Unresolved(target), Target::Entry)
        };
        let links: Vec<Vec<Target>> = entries
            .iter()
            .map(|entry| {
                note::links(Note::parse(entry.body).content)
                    .into_iter()
                    .map(|link| resolve(link.target))
                    .collect()
            })
            .collect();
        let relations: Vec<Vec<TypedTarget>> = entries
            .iter()
            .map(|entry| {
                note::relations(entry.body)
                    .into_iter()
                    .map(|rel| TypedTarget {
                        kind: rel.kind,
                        target: resolve(rel.target),
                    })
                    .collect()
            })
            .collect();
        let mut backlinks = vec![Vec::new(); names.len()];
        for (from, targets) in links.iter().enumerate() {
            for target in targets {
                if let Target::Entry(to) = target
                    && *to != from
                {
                    backlinks[*to].push(from);
                }
            }
        }
        Self {
            names,
            positions,
            links,
            relations,
            backlinks,
        }
    }
    pub fn len(&self) -> usize {
        self.names.len()
    }
    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }
    /// The normalized name of entry `index`, if its title is non-empty.
    pub fn name(&self, index: usize) -> Option<&Name> {
        self.names.get(index).and_then(Option::as_ref)
    }
    /// The entry with this name.
    pub fn find(&self, name: &Name) -> Option<usize> {
        self.positions.get(name).copied()
    }
    /// Entry `index`'s `[[wikilinks]]`, in the order they first appear.
    pub fn links(&self, index: usize) -> &[Target] {
        self.links.get(index).map_or(&[], Vec::as_slice)
    }
    /// Entry `index`'s typed frontmatter relations, in the order they first appear.
    pub fn relations(&self, index: usize) -> &[TypedTarget] {
        self.relations.get(index).map_or(&[], Vec::as_slice)
    }
    /// All outgoing typed references from entry `index` (`[[wikilinks]]` as
    /// [`EdgeKind::Link`] followed by typed frontmatter relations).
    pub fn outgoing(&self, index: usize) -> impl Iterator<Item = TypedTarget> + '_ {
        self.links(index)
            .iter()
            .cloned()
            .map(|target| TypedTarget {
                kind: EdgeKind::Link,
                target,
            })
            .chain(self.relations(index).iter().cloned())
    }
    /// The entries that link to entry `index`, in entry order.
    pub fn backlinks(&self, index: usize) -> impl Iterator<Item = usize> + '_ {
        self.backlinks.get(index).into_iter().flatten().copied()
    }
    /// The entries that link to `name`, resolved or not.
    pub fn linking_to<'a>(&'a self, name: &'a Name) -> LinkingTo<'a> {
        match self.find(name) {
            Some(index) => LinkingTo::Resolved(self.backlinks[index].iter()),
            None => LinkingTo::Unresolved {
                links: self.links.iter().enumerate(),
                name,
            },
        }
    }
    /// Resolved `[[wikilink]]` edges between distinct entries.
    pub fn edges(&self) -> impl Iterator<Item = (usize, usize)> + '_ {
        self.links.iter().enumerate().flat_map(|(from, links)| {
            links.iter().filter_map(move |target| match target {
                Target::Entry(to) if *to != from => Some((from, *to)),
                Target::Entry(_) | Target::Unresolved(_) => None,
            })
        })
    }
    /// Resolved directed typed edges (both `[[wikilinks]]` and frontmatter
    /// relations) between distinct entries.
    pub fn typed_edges(&self) -> impl Iterator<Item = (usize, usize, EdgeKind)> + '_ {
        (0..self.names.len()).flat_map(move |from| {
            self.outgoing(from).filter_map(move |typed| match typed.target {
                Target::Entry(to) if to != from => Some((from, to, typed.kind)),
                Target::Entry(_) | Target::Unresolved(_) => None,
            })
        })
    }
}

/// Iterator over entries linking to a resolved or unresolved note name.
pub enum LinkingTo<'a> {
    Resolved(std::slice::Iter<'a, usize>),
    Unresolved {
        links: std::iter::Enumerate<std::slice::Iter<'a, Vec<Target>>>,
        name: &'a Name,
    },
}
impl Iterator for LinkingTo<'_> {
    type Item = usize;
    fn next(&mut self) -> Option<Self::Item> {
        match self {
            Self::Resolved(iter) => iter.next().copied(),
            Self::Unresolved { links, name } => {
                for (from, targets) in links.by_ref() {
                    if targets
                        .iter()
                        .any(|target| matches!(target, Target::Unresolved(missing) if missing == *name))
                    {
                        return Some(from);
                    }
                }
                None
            }
        }
    }
}

/// A fold step keeping the first of equal items.
pub(crate) fn distinct<T: PartialEq>(mut seen: Vec<T>, item: T) -> Vec<T> {
    if !seen.contains(&item) {
        seen.push(item);
    }
    seen
}

#[cfg(test)]
mod tests;
