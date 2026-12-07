//! Pure HTML escaping, URL-encoded form parsing, and minimal error page.
//! Zero state, zero I/O.
use std::collections::HashMap;

/// Minimal error page; the browser's Back button keeps the submitted form draft.
pub fn error_page(message: &str, back: &str) -> String {
    format!(
        "<!doctype html><html lang='en'><head><meta charset='utf-8'><meta name='color-scheme' content='dark'><meta name='darkreader-lock'><title>Control / Not saved</title><link rel='stylesheet' href='/style.css'></head><body><main><h1>Not saved</h1><p role='alert'>{}</p><p>Use the browser's Back button to recover your draft, or <a href='{}'>return</a>.</p></main></body></html>",
        escape(message),
        escape(back)
    )
}

/// HTML-escapes `&`, `<`, `>`, `"` and `'` in one pass.
pub fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    escape_into(&mut out, s);
    out
}

/// [`escape`], appended to `out` without a temporary string.
pub fn escape_into(out: &mut String, s: &str) {
    // The escaped bytes are ASCII, so every split is on a character boundary.
    let start = s.bytes().enumerate().fold(0, |start, (at, byte)| {
        let entity = match byte {
            b'&' => "&amp;",
            b'<' => "&lt;",
            b'>' => "&gt;",
            b'"' => "&quot;",
            b'\'' => "&#39;",
            _ => return start,
        };
        out.push_str(&s[start..at]);
        out.push_str(entity);
        at + 1
    });
    out.push_str(&s[start..]);
}

/// Decodes an `application/x-www-form-urlencoded` component.
pub fn decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() => {
                if let Some(n) = std::str::from_utf8(&bytes[i + 1..i + 3])
                    .ok()
                    .and_then(|hex| u8::from_str_radix(hex, 16).ok())
                {
                    out.push(n);
                    i += 2;
                } else {
                    out.push(bytes[i]);
                }
            }
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Parses an `application/x-www-form-urlencoded` query or form body.
pub fn fields(body: &str) -> HashMap<String, String> {
    body.split('&')
        .filter_map(|p| p.split_once('=').map(|(k, v)| (decode(k), decode(v))))
        .collect()
}

#[cfg(test)]
mod tests;
