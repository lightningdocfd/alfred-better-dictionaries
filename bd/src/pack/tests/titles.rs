//! Titles read from markup, and the cache names made from them.
use super::*;

#[test]
fn cache_names_are_unique_across_titles() {
    let data = tmp_data("names");
    pack_and_index(&data, "dict", colliding_words()).unwrap();
    let names = doc_names(&data);
    let unique: std::collections::HashSet<_> = names.iter().collect();
    assert_eq!(unique.len(), names.len());
    std::fs::remove_dir_all(data.path()).unwrap();
}

#[test]
fn long_titles_get_short_distinct_cache_names() {
    let long = "長".repeat(120);
    let other = format!("{}x", "長".repeat(119));
    let names = [
        entry_name(&long, 0),
        entry_name(&long, 1),
        entry_name(&other, 0),
    ];
    for n in &names {
        assert!(n.len() < 255, "{} bytes", n.len());
    }
    // the 64-bit FNV-1a hash of the title and its number, worked out apart from this code
    assert!(entry_name(&"x".repeat(200), 0).ends_with("-099ea722d03c6474.html"));
    assert_ne!(names[0], names[1]);
    assert_ne!(names[0], names[2]);
    assert_eq!(
        entry_name("X", 3),
        format!("{}.html", item::base16("X\u{1}3"))
    );
}

#[test]
fn entry_names_differ_for_colliding_title_counts() {
    assert_ne!(entry_name("X1", 0), entry_name("X", 10));
    assert_eq!(entry_name("X", 3), entry_name("X", 3));
}

#[test]
fn a_title_is_read_from_the_opening_tag_in_either_quote_style() {
    let title = |d: &str| title_of(d);
    for tag in [
        r#"<d:entry d:title="a b">"#,
        r#"<d:entry d:title='a b'>"#,
        r#"<d:entry id="x>y" d:title = "a b">"#,
        "\n<d:entry xmlns:d=\"u\" d:title\n=\n'a b' class=\"e\">",
    ] {
        assert_eq!(title(tag).as_deref(), Some("a b"), "{tag}");
    }
    assert_eq!(
        title(r#"<d:entry d:title='say "hi"'>"#).as_deref(),
        Some("say &quot;hi&quot;")
    );
    for bad in [
        r#"<d:entry id="1"><span d:title="inner">"#,
        r#"<d:entry d:title="" d:title="y">"#,
        r#"<d:entry d:title="unterminated"#,
        "<d:entry d:title=\"cut\noff\">",
        r#"<d:entry d:titles="x">"#,
        "no title",
    ] {
        assert_eq!(title(bad), None, "{bad}");
    }
}

#[test]
fn a_grouped_title_is_written_where_a_page_check_finds_it() {
    let plain = r#"<d:entry id="1" d:title="ok">x</d:entry>"#.to_string();
    let quoted = r#"<d:entry d:title='alpha'>x</d:entry>"#.to_string();
    let far = format!(
        r#"<d:entry pad="{}" d:title="far">x</d:entry>"#,
        "p".repeat(5000)
    );
    let words = group_by_title(vec![plain.clone(), quoted, far]);
    assert_eq!(words[0].1[0], plain, "left as written");
    assert_eq!(
        words[1].1[0], r#"<d:entry d:title="alpha" >x</d:entry>"#,
        "only the attribute is rewritten"
    );
    for (word, defs) in &words[1..] {
        let head = &defs[0][..defs[0].len().min(4096)];
        assert!(head.contains(&format!("d:title=\"{word}\"")), "{head}");
    }
    assert_eq!(words.len(), 3);
}

#[test]
fn grouping_keeps_first_seen_order_and_drops_untitled_definitions() {
    let groups = group_by_title(vec![
        defn("b", 0),
        "<d:entry>no title</d:entry>".into(),
        defn("a", 0),
        defn("b", 1),
    ]);
    let titles: Vec<_> = groups.iter().map(|g| g.0.as_str()).collect();
    assert_eq!(titles, ["b", "a"]);
    assert_eq!(groups[0].1.len(), 2);
}

#[test]
fn a_title_is_found_after_leading_space_and_after_a_value_ending_in_an_equals_sign() {
    for defn in [
        "\n      <d:entry d:title=\"w\">x</d:entry>",
        "<d:entry id=\"a=\" d:title=\"w\">x</d:entry>",
    ] {
        assert_eq!(title_of(defn).as_deref(), Some("w"), "{defn}");
    }
}
