use super::*;

#[test]
fn escape_and_decode_round_trip_special_characters() {
    assert_eq!(escape("<script>'\"&"), "&lt;script&gt;&#39;&quot;&amp;");
    assert_eq!(decode("hello+world%21%20%2Fdm%2Fc-1"), "hello world! /dm/c-1");
    let parsed = fields("a=1+2&b=%3Cok%3E");
    assert_eq!(parsed.get("a").map(String::as_str), Some("1 2"));
    assert_eq!(parsed.get("b").map(String::as_str), Some("<ok>"));
}

#[test]
fn error_page_escapes_message_and_back_link() {
    let html = error_page("Bad <input>", "/dm/c-1?x='1'");
    assert!(html.contains("Bad &lt;input&gt;"));
    assert!(html.contains("href='/dm/c-1?x=&#39;1&#39;'"));
}
