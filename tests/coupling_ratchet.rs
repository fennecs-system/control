//! Coupling ratchet: counts the remaining coupling between core logic and the
//! runtime, server and UI in non-test workspace source, and fails when a count
//! differs from its ceiling. A rise means new coupling; remove it instead of
//! raising the ceiling. A fall means coupling was removed; lower the ceiling
//! to the new count so it cannot come back. See CONTRIBUTING.md.
//!
//! The matching is textual (comments and string contents are stripped, test
//! modules skipped), so counts are proxies: they move with the code, not
//! exactly with the design rule.
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// Metric -> ceiling, today's exact count on `main`.
const CEILINGS: [(&str, usize); 16] = [
    ("fn_state", 460),
    ("fn_store", 133),
    ("thread_spawn", 53),
    ("thread_sleep", 28),
    ("global_statics_root", 36),
    ("global_statics_crates", 9),
    ("clock_raw", 109),
    ("clock_helper_calls", 97),
    ("clock_helper_defs", 6),
    ("fs_outside_edges", 327),
    ("command_outside_edges", 7),
    ("engine_isolation", 36),
    ("markup_outside_pages", 496),
    ("backend_branches", 36),
    ("stream_handlers", 21),
    ("respond_outside_server", 70),
];

/// The edge interpreter that owns the whole state.
const STORE: [&str; 2] = ["src/store.rs", "src/store/"];
/// The one designated thread spawner.
const SPAWNER: &str = "src/server/socket.rs";
/// Edge modules that may touch the filesystem and run processes directly.
const IO_EDGES: [&str; 6] = [
    "src/storage.rs",
    "src/storage/",
    "src/store.rs",
    "crates/journal/",
    "crates/config/",
    "crates/isolation/",
];
/// Modules that render HTML.
const PAGES: [&str; 2] = ["src/pages.rs", "src/pages/"];
/// The module that owns provider names.
const BACKEND: [&str; 2] = ["src/backend.rs", "src/backend/"];
/// The HTTP edge, which may write replies to the socket.
const SERVER: [&str; 2] = ["src/server.rs", "src/server/"];
/// Tags that mark a string literal as HTML.
const TAGS: [&str; 44] = [
    "a", "article", "aside", "b", "body", "br", "button", "circle", "code", "dd", "details", "div", "dl", "dt", "em",
    "footer", "form", "h1", "h2", "h3", "h4", "head", "header", "hr", "html", "i", "img", "input", "label", "li",
    "main", "meta", "nav", "ol", "option", "p", "pre", "script", "section", "select", "small", "span", "strong",
    "summary",
];
const MORE_TAGS: [&str; 10] = [
    "style", "svg", "table", "tbody", "td", "textarea", "th", "thead", "tr", "ul",
];

/// One source file with comments removed, string literals replaced by `""`
/// and test-only items cut out.
struct Source {
    path: String,
    code: String,
    strings: Vec<String>,
}

impl Source {
    fn root(&self) -> bool {
        self.path.starts_with("src/")
    }
    fn under(&self, prefixes: &[&str]) -> bool {
        prefixes
            .iter()
            .any(|prefix| self.path == *prefix || self.path.starts_with(prefix))
    }
}

/// A metric: its name, what it counts and how to fix a rise.
struct Metric {
    name: &'static str,
    what: &'static str,
    count: fn(&Source) -> usize,
}

const METRICS: [Metric; 16] = [
    Metric {
        name: "fn_state",
        what: "fns in src/ (outside src/store) taking `&State`/`&mut State`; take the narrow fields or a `Read` view",
        count: |source| {
            if source.root() && !source.under(&STORE) {
                signatures(&source.code, "State")
            } else {
                0
            }
        },
    },
    Metric {
        name: "fn_store",
        what: "fns in src/ (outside src/store) taking `&Store`; return a plan and commit once at the caller",
        count: |source| {
            if source.root() && !source.under(&STORE) {
                signatures(&source.code, "Store")
            } else {
                0
            }
        },
    },
    Metric {
        name: "thread_spawn",
        what: "`thread::spawn`/`Builder`/`scope` outside src/server/socket.rs; go through the spawner",
        count: |source| {
            if source.path == SPAWNER {
                0
            } else {
                ["thread::spawn", "thread::Builder", "thread::scope"]
                    .iter()
                    .map(|token| tokens(&source.code, token))
                    .sum()
            }
        },
    },
    Metric {
        name: "thread_sleep",
        what: "`thread::sleep`; wait on a passed-in clock or event",
        count: |source| tokens(&source.code, "thread::sleep"),
    },
    Metric {
        name: "global_statics_root",
        what: "mutable or lazy statics in src/; pass the state in",
        count: |source| if source.root() { statics(&source.code) } else { 0 },
    },
    Metric {
        name: "global_statics_crates",
        what: "mutable or lazy statics in crates/; pass the state in",
        count: |source| if source.root() { 0 } else { statics(&source.code) },
    },
    Metric {
        name: "clock_raw",
        what: "`Instant::now`/`SystemTime::now`; take a clock or a `Tx`",
        count: |source| tokens(&source.code, "Instant::now") + tokens(&source.code, "SystemTime::now"),
    },
    Metric {
        name: "clock_helper_calls",
        what: "calls to ambient `now()`/`now_ms()` helpers; take a clock or a `Tx`",
        count: |source| helper_calls(&source.code),
    },
    Metric {
        name: "clock_helper_defs",
        what: "parameterless `fn now()`/`fn now_ms()` helper copies; delete them",
        count: |source| {
            ["fn now()", "fn now_ms()"]
                .iter()
                .map(|token| tokens(&source.code, token))
                .sum()
        },
    },
    Metric {
        name: "fs_outside_edges",
        what: "`fs::` outside the storage/journal/config/isolation edges; return an effect",
        count: |source| {
            if source.under(&IO_EDGES) {
                0
            } else {
                tokens(&source.code, "fs::")
            }
        },
    },
    Metric {
        name: "command_outside_edges",
        what: "`process::Command`/`Command::new` outside the edges; run it through isolation",
        count: |source| {
            if source.under(&IO_EDGES) {
                0
            } else {
                tokens(&source.code, "process::Command") + tokens(&source.code, "Command::new")
            }
        },
    },
    Metric {
        name: "engine_isolation",
        what: "calls to the `engine::isolation()` global; pass `&dyn Isolation` in",
        count: |source| tokens(&source.code, "engine::isolation("),
    },
    Metric {
        name: "markup_outside_pages",
        what: "string literals holding HTML tags outside src/pages; return data and render in pages",
        count: |source| {
            if source.under(&PAGES) {
                0
            } else {
                source.strings.iter().filter(|text| markup(text)).count()
            }
        },
    },
    Metric {
        name: "backend_branches",
        what: "`Backend::<provider>` outside src/backend; add a fact to the backend instead",
        count: |source| {
            if source.under(&BACKEND) {
                0
            } else {
                ["Codex", "Claude", "Grok", "Antigravity", "Local"]
                    .iter()
                    .map(|name| tokens(&source.code, &format!("Backend::{name}")))
                    .sum()
            }
        },
    },
    Metric {
        name: "stream_handlers",
        what: "fns outside src/server taking `&mut impl Write` and returning `bool` (handlers that write their own reply); return a `Response`",
        count: |source| {
            if source.under(&SERVER) {
                0
            } else {
                stream_handlers(&source.code)
            }
        },
    },
    Metric {
        name: "respond_outside_server",
        what: "`control_http::respond` outside src/server; return a `Response` value",
        count: |source| {
            if source.under(&SERVER) {
                0
            } else {
                tokens(&source.code, "control_http::respond(")
            }
        },
    },
];

fn ident(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// Occurrences of `token` not preceded by an identifier character or a `.`,
/// and, when `token` ends in an identifier character, not followed by one.
fn tokens(code: &str, token: &str) -> usize {
    let bytes = code.as_bytes();
    let open_end = token.as_bytes().last().is_some_and(|&last| ident(last));
    code.match_indices(token)
        .filter(|(at, _)| *at == 0 || !(ident(bytes[at - 1]) || bytes[at - 1] == b'.'))
        .filter(|(at, _)| !open_end || bytes.get(at + token.len()).is_none_or(|&next| !ident(next)))
        .count()
}

/// Calls to ambient `now()`/`now_ms()` helpers: any path or bare call, but not
/// a method on a passed-in clock, a definition or `Instant`/`SystemTime`.
fn helper_calls(code: &str) -> usize {
    let bytes = code.as_bytes();
    ["now()", "now_ms()"]
        .iter()
        .flat_map(|token| code.match_indices(token))
        .filter(|(at, _)| *at == 0 || !(ident(bytes[at - 1]) || bytes[at - 1] == b'.'))
        .filter(|(at, _)| {
            let before = code[..*at].trim_end();
            !["fn", "Instant::", "SystemTime::"]
                .iter()
                .any(|word| before.ends_with(word))
        })
        .count()
}

/// The parameter list of each `fn` signature, whitespace collapsed.
fn parameter_lists(code: &str) -> impl Iterator<Item = (String, &str)> + '_ {
    code.match_indices("fn ")
        .filter(move |(at, _)| *at == 0 || !ident(code.as_bytes()[at - 1]))
        .filter_map(move |(at, _)| {
            let rest = &code[at..];
            let open = rest.find('(')?;
            let end = rest.find(['{', ';']).unwrap_or(rest.len());
            if open > end {
                return None;
            }
            let close = open
                + rest[open..]
                    .char_indices()
                    .try_fold(0usize, |depth, (index, c)| match c {
                        '(' => Ok(depth + 1),
                        ')' if depth == 1 => Err(index),
                        ')' => Ok(depth - 1),
                        _ => Ok(depth),
                    })
                    .err()?;
            let end = end.max(close + 1);
            let list = rest[open + 1..close].split_whitespace().collect::<Vec<_>>().join(" ");
            Some((list, &rest[close + 1..end]))
        })
}

/// Whether a parameter list takes `&name` or `&mut name` (any lifetime, any
/// `crate::`/`super::`/`state::`/`store::` path, not `name<..>`).
fn takes(list: &str, name: &str) -> bool {
    list.match_indices('&').any(|(at, _)| {
        let mut rest = list[at + 1..].trim_start();
        if let Some(lifetime) = rest.strip_prefix('\'') {
            rest = lifetime
                .trim_start_matches(|c: char| c.is_ascii_alphanumeric() || c == '_')
                .trim_start();
        }
        rest = rest.strip_prefix("mut ").unwrap_or(rest).trim_start();
        while let Some(stripped) = ["crate::", "super::", "self::", "state::", "store::"]
            .iter()
            .find_map(|prefix| rest.strip_prefix(prefix))
        {
            rest = stripped;
        }
        rest.strip_prefix(name)
            .is_some_and(|after| after.bytes().next().is_none_or(|next| !ident(next) && next != b'<'))
    })
}

fn signatures(code: &str, name: &str) -> usize {
    parameter_lists(code).filter(|(list, _)| takes(list, name)).count()
}

fn stream_handlers(code: &str) -> usize {
    parameter_lists(code)
        .filter(|(list, _)| {
            list.contains("&mut impl Write")
                || list.contains("&mut impl std::io::Write")
                || list.contains("&mut impl io::Write")
        })
        .filter(|(_, returns)| returns.split_whitespace().collect::<String>() == "->bool")
        .count()
}

/// `static` items whose type can change at runtime.
fn statics(code: &str) -> usize {
    let bytes = code.as_bytes();
    code.match_indices("static ")
        .filter(|(at, _)| *at == 0 || !(ident(bytes[at - 1]) || bytes[at - 1] == b'\''))
        .filter(|(at, _)| {
            let rest = &code[at + "static ".len()..];
            let declaration = &rest[..rest.find(['=', ';']).unwrap_or(rest.len())];
            declaration.trim_start().starts_with("mut ")
                || [
                    "Mutex", "RwLock", "Atomic", "OnceLock", "LazyLock", "OnceCell", "Lazy<", "Cell<", "Condvar",
                ]
                .iter()
                .any(|kind| declaration.contains(kind))
        })
        .count()
}

/// Whether a string literal contains an HTML tag such as `<div`, `</p>`.
fn markup(text: &str) -> bool {
    text.match_indices('<').any(|(at, _)| {
        let rest = &text[at + 1..];
        let (closing, rest) = rest.strip_prefix('/').map_or((false, rest), |rest| (true, rest));
        let name_end = rest.find(|c: char| !c.is_ascii_alphanumeric()).unwrap_or(rest.len());
        let name = &rest[..name_end];
        let next = rest[name_end..].chars().next();
        (TAGS.contains(&name) || MORE_TAGS.contains(&name))
            && match next {
                Some('>') => true,
                Some(' ' | '\n' | '/') => !closing,
                _ => false,
            }
    })
}

/// Strip comments and string/char literal contents. Returns the code (each
/// literal left as `""`) and each literal's byte offset in that code and text.
fn lex(source: &str) -> (String, Vec<(usize, String)>) {
    let bytes = source.as_bytes();
    let mut code = String::with_capacity(source.len());
    let mut strings = Vec::new();
    let mut i = 0;
    let literal = |code: &mut String, strings: &mut Vec<(usize, String)>, text: &[u8]| {
        strings.push((code.len(), String::from_utf8_lossy(text).into_owned()));
        code.push_str("\"\"");
    };
    while i < bytes.len() {
        let byte = bytes[i];
        let prev = (i > 0).then(|| bytes[i - 1]);
        if source[i..].starts_with("//") {
            i = source[i..].find('\n').map_or(bytes.len(), |end| i + end);
        } else if source[i..].starts_with("/*") {
            let mut depth = 0;
            while i < bytes.len() {
                if source[i..].starts_with("/*") {
                    depth += 1;
                    i += 2;
                } else if source[i..].starts_with("*/") {
                    depth -= 1;
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    i += source[i..].chars().next().map_or(1, char::len_utf8);
                }
            }
            code.push(' ');
        } else if byte == b'r'
            && prev.is_none_or(|p| !ident(p) || (p == b'b' && (i < 2 || !ident(bytes[i - 2]))))
            && source[i + 1..].trim_start_matches('#').starts_with('"')
        {
            let hashes = source[i + 1..].len() - source[i + 1..].trim_start_matches('#').len();
            let start = i + 2 + hashes;
            let close = format!("\"{}", "#".repeat(hashes));
            let end = source[start..].find(&close).map_or(bytes.len(), |end| start + end);
            literal(&mut code, &mut strings, &bytes[start..end]);
            i = (end + close.len()).min(bytes.len());
        } else if byte == b'"' {
            let start = i + 1;
            let mut end = start;
            while end < bytes.len() && bytes[end] != b'"' {
                end += if bytes[end] == b'\\' { 2 } else { 1 };
            }
            let end = end.min(bytes.len());
            literal(&mut code, &mut strings, &bytes[start..end]);
            i = end + 1;
        } else if byte == b'\'' {
            let rest = &source[i + 1..];
            let char_end = if rest.starts_with('\\') {
                rest[2..].find('\'').map(|end| end + 2)
            } else {
                rest.chars()
                    .next()
                    .map(char::len_utf8)
                    .filter(|&len| rest[len..].starts_with('\''))
            };
            match char_end {
                Some(end) => {
                    code.push_str("' '");
                    i += end + 2;
                }
                None => {
                    code.push('\'');
                    i += 1;
                }
            }
        } else {
            let len = source[i..].chars().next().map_or(1, char::len_utf8);
            code.push_str(&source[i..i + len]);
            i += len;
        }
    }
    (code, strings)
}

/// Whether a `#[cfg(...)]` predicate is test-only: it names `test` or a
/// test feature (`features` are the string literals inside it) and no `not(`.
fn test_only(predicate: &str, features: &[&str]) -> bool {
    !predicate.contains("not(")
        && (tokens(predicate, "test") > 0
            || features
                .iter()
                .any(|feature| ["testing", "test-isolation", "fixture"].contains(feature)))
}

/// Byte ranges of `code` gated on a test-only cfg, and the names of
/// out-of-line modules so gated (`#[cfg(test)] mod tests;`). `strings` are
/// the literals `lex` took out of `code`, by offset.
fn test_items(code: &str, strings: &[(usize, String)]) -> (Vec<(usize, usize)>, Vec<String>) {
    let bytes = code.as_bytes();
    let mut ranges = Vec::new();
    let mut modules = Vec::new();
    let mut search = 0;
    while let Some(found) = code[search..].find("#[cfg(") {
        let at = search + found;
        let Some(attribute_end) = code[at..].find(")]").map(|end| at + end + 2) else {
            break;
        };
        search = attribute_end;
        let features = strings
            .iter()
            .filter(|(offset, _)| (at..attribute_end).contains(offset))
            .map(|(_, text)| text.as_str())
            .collect::<Vec<_>>();
        if !test_only(&code[at + 6..attribute_end - 2], &features) {
            continue;
        }
        let mut j = attribute_end;
        let mut depth = 0i32;
        let end = loop {
            match bytes.get(j) {
                None => break bytes.len(),
                Some(b'(' | b'[') => depth += 1,
                Some(b')' | b']') => depth -= 1,
                Some(b';' | b',') if depth == 0 => break j + 1,
                Some(b'}') if depth == 0 => break j,
                Some(b'{') if depth == 0 => {
                    let mut braces = 0i32;
                    let close = code[j..].char_indices().find_map(|(index, c)| {
                        braces += match c {
                            '{' => 1,
                            '}' => -1,
                            _ => 0,
                        };
                        (braces == 0).then_some(j + index + 1)
                    });
                    break close.unwrap_or(bytes.len());
                }
                _ => {}
            }
            j += 1;
        };
        let item = code[attribute_end..end].split_whitespace().collect::<Vec<_>>();
        if let [.., "mod", name] = item.as_slice() {
            modules.push(name.trim_end_matches(';').to_string());
        } else if let [.., "mod", name, ";"] = item.as_slice() {
            modules.push((*name).to_string());
        }
        ranges.push((at, end));
        search = end.max(search);
    }
    (ranges, modules)
}

/// Every `.rs` file under `dir`.
fn walk(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(|entry| entry.ok().map(|entry| entry.path()))
                .flat_map(|path| {
                    if path.is_dir() {
                        walk(&path)
                    } else if path.extension().is_some_and(|ext| ext == "rs") {
                        vec![path]
                    } else {
                        Vec::new()
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Whether a path names a test-only file by convention.
fn test_path(relative: &str) -> bool {
    relative.split('/').any(|part| {
        matches!(
            part,
            "tests" | "fixtures" | "tests.rs" | "test_support.rs" | "test_support"
        ) || part.ends_with("_tests.rs")
    })
}

/// The directory holding a module file's children.
fn child_directory(relative: &str) -> String {
    let (parent, file) = relative.rsplit_once('/').unwrap_or(("", relative));
    match file {
        "lib.rs" | "main.rs" | "mod.rs" => format!("{parent}/"),
        _ => format!("{parent}/{}/", file.trim_end_matches(".rs")),
    }
}

/// All non-test workspace sources: `src/` and each `crates/*/src/`.
fn workspace() -> Vec<Source> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let crates = std::fs::read_dir(root.join("crates")).expect("crates directory is readable");
    let mut files = walk(&root.join("src"));
    files.extend(
        crates
            .filter_map(|entry| entry.ok())
            .flat_map(|entry| walk(&entry.path().join("src"))),
    );
    let mut gated = BTreeSet::new();
    let mut sources = files
        .into_iter()
        .filter_map(|path| {
            let relative = path.strip_prefix(root).ok()?.to_string_lossy().replace('\\', "/");
            if test_path(&relative) {
                return None;
            }
            let text = std::fs::read_to_string(&path).expect("source is readable");
            let (code, strings) = lex(&text);
            let (ranges, modules) = test_items(&code, &strings);
            let directory = child_directory(&relative);
            modules.iter().for_each(|module| {
                gated.insert(format!("{directory}{module}.rs"));
                gated.insert(format!("{directory}{module}/"));
            });
            let kept = |offset: usize| !ranges.iter().any(|&(start, end)| (start..end).contains(&offset));
            // Ranges are ascending and disjoint; keep the gaps between them.
            let (code_kept, last) = ranges
                .iter()
                .fold((String::new(), 0), |(mut kept, from), &(start, end)| {
                    kept.push_str(&code[from..start]);
                    kept.push('\n');
                    (kept, end)
                });
            let code_kept = code_kept + &code[last..];
            let strings = strings
                .into_iter()
                .filter(|(offset, _)| kept(*offset))
                .map(|(_, text)| text)
                .collect();
            Some(Source {
                path: relative,
                code: code_kept,
                strings,
            })
        })
        .collect::<Vec<_>>();
    sources.retain(|source| {
        !gated
            .iter()
            .any(|prefix| source.path == *prefix || source.path.starts_with(prefix.as_str()))
    });
    sources.sort_by(|a, b| a.path.cmp(&b.path));
    sources
}

#[test]
fn coupling_does_not_rise_and_ceilings_follow_falls() {
    let sources = workspace();
    assert!(sources.len() > 100, "the walk found too few sources: {}", sources.len());
    let ceilings = CEILINGS.iter().copied().collect::<BTreeMap<_, _>>();
    assert_eq!(ceilings.len(), METRICS.len(), "every metric has exactly one ceiling");
    let failures = METRICS
        .iter()
        .filter_map(|metric| {
            let per_file = sources
                .iter()
                .map(|source| (source.path.as_str(), (metric.count)(source)))
                .filter(|(_, count)| *count > 0)
                .collect::<Vec<_>>();
            let total = per_file.iter().map(|(_, count)| count).sum::<usize>();
            let ceiling = *ceilings.get(metric.name).expect("metric has a ceiling");
            match total.cmp(&ceiling) {
                std::cmp::Ordering::Equal => None,
                std::cmp::Ordering::Greater => {
                    let mut files = per_file.clone();
                    files.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
                    let files = files
                        .iter()
                        .map(|(path, count)| format!("    {count:4} {path}"))
                        .collect::<Vec<_>>();
                    Some(format!(
                        "coupling rose: `{}` is {total}, ceiling {ceiling} ({}).\n  \
                         Remove the new coupling rather than raising the ceiling. Counts per file \
                         (compare with main to find the change):\n{}",
                        metric.name,
                        metric.what,
                        files.join("\n")
                    ))
                }
                std::cmp::Ordering::Less => Some(format!(
                    "coupling fell: `{}` is {total}, ceiling {ceiling}. Ratchet it down: set \
                     (\"{}\", {total}) in CEILINGS in tests/coupling_ratchet.rs.",
                    metric.name, metric.name
                )),
            }
        })
        .collect::<Vec<_>>();
    assert!(failures.is_empty(), "\n{}\n", failures.join("\n\n"));
}

#[test]
fn the_matchers_find_each_spelling() {
    let code = |text: &str| lex(text).0;
    assert_eq!(signatures(&code("fn a(state: &State) {}"), "State"), 1);
    assert_eq!(
        signatures(&code("fn a(x: u8,\n    state: &'a mut crate::State) -> bool;"), "State"),
        1
    );
    assert_eq!(
        signatures(&code("fn a(state: &StateFile, s: &Store<B>) -> &State {}"), "State"),
        0
    );
    assert_eq!(signatures(&code("fn a(s: &Store<B>) {}"), "Store"), 0);
    assert_eq!(signatures(&code("fn a(shared: &crate::store::Store) {}"), "Store"), 1);
    assert_eq!(
        tokens(
            &code("std::thread::spawn(f); // thread::spawn\n\"thread::spawn\""),
            "thread::spawn"
        ),
        1
    );
    assert_eq!(
        statics(&code(
            "static A: AtomicU64 = AtomicU64::new(0);\nstatic B: &str = \"\";"
        )),
        1
    );
    assert_eq!(
        statics(&code("fn f() -> &'static Mutex<u8> {}\nstatic mut C: u8 = 0;")),
        1
    );
    assert_eq!(
        helper_calls(&code(
            "fn now() -> u64 {}\nInstant::now(); services::now(); now_ms(); clock.now();"
        )),
        2
    );
    assert!(markup("<div class=\"x\">") && markup("</p>") && markup("<br/>"));
    assert!(!markup("Vec<String>") && !markup("<id>") && !markup("a < b"));
    let (stripped, strings) = lex("let s = r#\"a \"quoted\" <p>\"#; let c = '{'; fn f<'a>() {}");
    assert_eq!(strings.len(), 1);
    assert!(strings[0].1.contains("<p>") && stripped.contains("fn f<'a>()") && stripped.contains("let c = ' ';"));
    let text = "fn a() {}\n#[cfg(test)]\nmod tests;\n#[cfg(test)]\nmod inline { fn b() {} }\n\
                #[cfg(feature = \"fixture\")]\nmod fixture;\n#[cfg(not(test))]\nfn c() {}";
    let (stripped, strings) = lex(text);
    let (ranges, modules) = test_items(&stripped, &strings);
    assert_eq!(modules, ["tests", "fixture"]);
    assert_eq!(ranges.len(), 3);
    assert!(stream_handlers(&code("pub fn http(stream: &mut impl Write, m: &str) -> bool {}")) == 1);
}
