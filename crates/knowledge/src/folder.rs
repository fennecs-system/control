//! Virtual note grouping; these values are never filesystem paths.

/// An owned, case-preserving virtual folder path.
///
/// Components are trimmed with [`str::trim`]. Length limits count Unicode
/// scalar values after trimming, including separators in the total. Root is
/// represented by `Option<Folder>` outside this type.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Folder(String);

impl Folder {
    /// Validate and canonicalize slash-separated components.
    /// Control characters are rejected even in surrounding whitespace.
    pub fn of(text: &str) -> Option<Self> {
        if text.chars().any(|c| c == '\\' || c.is_control()) {
            return None;
        }
        let mut path = String::new();
        let mut total = 0;
        for (index, component) in text.split('/').enumerate() {
            let component = component.trim();
            let length = component.chars().count();
            if index >= 8 || length == 0 || length > 80 || matches!(component, "." | "..") {
                return None;
            }
            total += length + usize::from(index > 0);
            if total > 240 {
                return None;
            }
            if index > 0 {
                path.push('/');
            }
            path.push_str(component);
        }
        Some(Self(path))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The immediate parent, or `None` for a single component.
    pub fn parent(&self) -> Option<Self> {
        self.0.rsplit_once('/').map(|(parent, _)| Self(parent.to_owned()))
    }

    /// Borrowed ancestor prefixes in tree order, from the top level to self.
    pub fn ancestors(&self) -> impl Iterator<Item = &str> {
        self.0
            .match_indices('/')
            .map(|(end, _)| &self.0[..end])
            .chain(std::iter::once(self.as_str()))
    }
}

#[cfg(test)]
mod tests;
