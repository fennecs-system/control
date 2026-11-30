//! Checks the matchers of the advisory coupling report (`examples/coupling`).
//! The report itself never fails a build.
#[path = "../examples/coupling/scan.rs"]
mod scan;

use scan::{helper_calls, lex, markup, signatures, statics, stream_handlers, test_items, tokens};

#[test]
fn the_report_scans_this_checkout() {
    let counts = scan::counts(std::path::Path::new(env!("CARGO_MANIFEST_DIR")));
    assert_eq!(counts.len(), scan::METRICS.len());
    assert!(scan::METRICS.iter().all(|metric| !metric.what.is_empty()));
    assert!(counts.iter().any(|(name, count)| *name == "fn_state" && *count > 0));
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
