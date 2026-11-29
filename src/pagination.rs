//! Small cursor windows over newest-first read projections. Saved IDs anchor
//! pages so newly appended history does not shift an older page's boundary.
pub const SIZE: usize = 10;
pub fn window(total: usize, older: Option<usize>, newer: Option<usize>) -> std::ops::Range<usize> {
    sized(total, older, newer, SIZE)
}
/// [`window`] with `size` items per page.
pub fn sized(total: usize, older: Option<usize>, newer: Option<usize>, size: usize) -> std::ops::Range<usize> {
    let range = if let Some(index) = older.filter(|index| *index < total) {
        let start = index + 1;
        start..start.saturating_add(size).min(total)
    } else if let Some(index) = newer.filter(|index| *index < total) {
        index.saturating_sub(size)..index
    } else {
        0..size.min(total)
    };
    if range.is_empty() { 0..size.min(total) } else { range }
}
/// The `size` items strictly after `older`, for lists that append the next
/// page instead of replacing the current one: past the end the window is
/// empty, never a jump back to the newest page, so appended pages cannot
/// repeat rows.
pub fn following(total: usize, older: Option<usize>, size: usize) -> std::ops::Range<usize> {
    let start = older.map_or(0, |index| index.saturating_add(1).min(total));
    start..start.saturating_add(size).min(total)
}
pub fn controls(base: &str, newer: Option<&str>, older: Option<&str>) -> String {
    let mut html = String::new();
    for (direction, label, id) in [("newer", "← Newer", newer), ("older", "Older →", older)] {
        if let Some(id) = id {
            let mut url = reqwest::Url::parse("http://localhost").unwrap().join(base).unwrap();
            url.query_pairs_mut().append_pair(direction, id);
            let target = format!("{}?{}", url.path(), url.query().unwrap());
            html.push_str(&format!("<a href='{}'>{label}</a>", crate::escape(&target)));
        }
    }
    if html.is_empty() {
        html
    } else {
        format!("<div class='history-controls' aria-label='History pages'>{html}</div>")
    }
}
#[cfg(test)]
mod tests;
