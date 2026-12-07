//! One catalogue; lens membership is a filter, never a second tool listing.
//! HTML rendering lives in `control_web::tool_catalog`.
use crate::State;
use control_web::tool_catalog::{self, LensFilter};

pub fn render(state: &State, query: &str) -> String {
    Search::of(state, query).render()
}

/// A catalogue search, its lens resolved while state is read so the page
/// renders in `control_web::tool_catalog` after the state lock is released.
pub(crate) struct Search {
    query: String,
    words: Vec<String>,
    lens: LensFilter,
}
impl Search {
    pub(crate) fn of(state: &State, query: &str) -> Self {
        let (roots, words): (Vec<_>, Vec<_>) = query.split_whitespace().partition(|token| lens_terms(token).is_some());
        let roots = roots
            .into_iter()
            .filter_map(lens_terms)
            .flat_map(|lens| lens.split(',').map(str::to_owned))
            .collect::<Vec<_>>();
        let lens = if roots.is_empty() {
            LensFilter::Any
        } else {
            crate::lens_library::resolve(crate::lens_library::Sources::of(state), &roots)
                .map_or(LensFilter::Unknown, |resolved| {
                    LensFilter::Tools(resolved.tools.into_iter().collect())
                })
        };
        Self {
            query: query.to_owned(),
            words: words.into_iter().map(str::to_lowercase).collect(),
            lens,
        }
    }
    pub(crate) fn render(&self) -> String {
        tool_catalog::render(&self.query, &self.words, &self.lens)
    }
}

/// The lens list of a `lens:` (or `lense:`) search term.
fn lens_terms(token: &str) -> Option<&str> {
    token.strip_prefix("lens:").or_else(|| token.strip_prefix("lense:"))
}

#[cfg(test)]
mod tests;
