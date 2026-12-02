use super::Folder;

#[test]
fn unicode_and_punctuation_preserve_case() {
    let path = "研究/Équipe 東京/Ideas & plans: v2.0 (draft)!";
    assert_eq!(Folder::of(path).unwrap().as_str(), path);
    assert_ne!(Folder::of("Ideas"), Folder::of("ideas"));
}

#[test]
fn whitespace_is_canonical_per_component() {
    let folder = Folder::of("  Research  /\u{2003}東京\u{a0}/  two  words  ").unwrap();
    assert_eq!(folder.as_str(), "Research/東京/two  words");
    assert_eq!(Folder::of(folder.as_str()), Some(folder));
}

#[test]
fn parents_and_ancestors_follow_tree_order() {
    let folder = Folder::of("研究/東京/Notes").unwrap();
    assert_eq!(
        folder.ancestors().collect::<Vec<_>>(),
        ["研究", "研究/東京", "研究/東京/Notes"]
    );
    let parent = folder.parent().unwrap();
    assert_eq!(parent.as_str(), "研究/東京");
    let root = parent.parent().unwrap();
    assert_eq!(root.as_str(), "研究");
    assert_eq!(root.parent(), None);
    assert_eq!(root.ancestors().collect::<Vec<_>>(), ["研究"]);
}

#[test]
fn rejects_empty_absolute_and_traversal_paths() {
    for path in [
        "",
        "  ",
        "/",
        "/a",
        " /a",
        "a/",
        "a//b",
        "a/ /b",
        ".",
        "..",
        "a/./b",
        "a/ ../b",
        "a\\b",
        "C:\\notes",
    ] {
        assert_eq!(Folder::of(path), None, "accepted {path:?}");
    }
    assert!(Folder::of("a/.../.hidden").is_some());
}

#[test]
fn rejects_controls_before_trimming() {
    for control in ['\0', '\n', '\r', '\t', '\u{7f}', '\u{85}'] {
        for path in [format!("{control}a"), format!("a{control}"), format!("a/{control}b")] {
            assert_eq!(Folder::of(&path), None, "accepted {path:?}");
        }
    }
}

#[test]
fn component_limit_counts_characters_after_trimming() {
    assert!(Folder::of(&format!("  {}  ", "界".repeat(80))).is_some());
    assert!(Folder::of(&"界".repeat(81)).is_none());
}

#[test]
fn total_limit_includes_separators() {
    let path = format!("{}/{}/{}", "界".repeat(80), "é".repeat(80), "a".repeat(78));
    assert_eq!(path.chars().count(), 240);
    assert!(Folder::of(&path).is_some());
    assert!(Folder::of(&(path + "a")).is_none());
}

#[test]
fn depth_is_bounded() {
    assert!(Folder::of(&["a"; 8].join("/")).is_some());
    assert!(Folder::of(&["a"; 9].join("/")).is_none());
}
