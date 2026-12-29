//! Data written by earlier releases.
use super::*;

/// Copy a release's data folder into the sandbox.
fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let to = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &to);
        } else {
            std::fs::copy(entry.path(), to).unwrap();
        }
    }
}

/// Wait for the upgrade a lookup started in the background: its results, then its lock.
fn wait_for_upgrade(s: &Sandbox, release: &str) {
    let done = (0..1000).any(|_| {
        std::thread::sleep(std::time::Duration::from_millis(10));
        titles(&s.json(&["lookup", "glimmerwick"])) == ["glimmerwick"]
            && std::fs::File::open(s.path("data/migrate.lock")).is_ok_and(|f| f.try_lock().is_ok())
    });
    let last = || s.json(&["lookup", "glimmerwick"]);
    assert!(done, "{release}: the upgrade did not finish: {}", last());
}

/// Data written by real earlier releases (see `testdata/releases/README.md`), not by this code.
#[test]
fn data_written_by_earlier_releases_is_searched_and_reimported() {
    const ID: &str = "com-example-betterdict-madeup";
    let bundle = format!("{RELEASES}/MadeUp.dictionary");
    let file = |s: &Sandbox, name: &str| std::fs::read(s.path("data").join(name)).unwrap();
    let (pack, index) = (format!("{ID}/defs.pack"), format!("{ID}/index.bin"));
    let fresh = Sandbox::new();
    assert!(fresh.bd(&["import", &bundle]).status.success());

    // whether the first lookup has to rebuild the index, and leaves the pack as a fresh one
    for (release, rebuilds, converts) in [
        ("0.9.0", true, true), // one gzip member per definition, BDIDX002, no `source`
        ("0.10.0", true, false), // a pack with no generation id, BDIDX005
        ("0.12.0", true, false), // BDIDX006 without a checksum trailer or a pack generation id
        ("0.12.1", true, false), // BDIDX006 with both
    ] {
        let s = Sandbox::new();
        let old = Path::new(RELEASES).join(release);
        copy_tree(&old, &s.path("data"));
        let original = |name: &str| std::fs::read(old.join(name)).unwrap();

        if rebuilds {
            let first = s.json(&["lookup", "glimmerwick"]);
            assert!(
                titles(&first)[0].starts_with("Upgrading your"),
                "{release}: {first}"
            );
            wait_for_upgrade(&s, release);
        }
        // an exact title and an inflected form
        for (query, title, text) in [
            ("glimmerwick", "glimmerwick", "only shines on Tuesdays"),
            ("snorbitted", "snorbit", "fold a map"),
        ] {
            let out = s.json(&["lookup", query]);
            assert_eq!(titles(&out), [title], "{release}");
            let row = &out["items"][0];
            assert!(row["subtitle"].as_str().unwrap().contains(text), "{row}");
            let shown = row["arg"].as_str().unwrap();
            // not the page 0.9.0 left loose in `cache/<id>/`
            let pages = s.path("data/cache").join(ID);
            assert_ne!(Path::new(shown).parent(), Some(pages.as_path()), "{row}");
            let page = std::fs::read_to_string(shown).unwrap();
            assert!(page.contains(text), "{release}: {page}");
        }
        let expected = |converted: bool, name: &str| {
            if converted {
                file(&fresh, name)
            } else {
                original(name)
            }
        };
        assert_eq!(file(&s, &pack), expected(converts, &pack), "{release}");
        if converts || !rebuilds {
            assert_eq!(file(&s, &index), expected(converts, &index), "{release}");
        } else {
            assert_ne!(file(&s, &index), original(&index), "{release}");
        }

        // nothing is rebuilt a second time
        let inode = || {
            std::fs::metadata(s.path("data").join(&index))
                .unwrap()
                .ino()
        };
        let before = inode();
        let again = s.json(&["lookup", "glimmerwick"]);
        assert_eq!(titles(&again), ["glimmerwick"], "{release}: {again}");
        assert_eq!(inode(), before, "{release}");

        // the pack's generation id still vouches for it when its index has to be rebuilt
        if release == "0.12.1" {
            std::fs::remove_file(s.path("data").join(&index)).unwrap();
            let out = s.bd(&["migrate"]);
            assert!(out.status.success(), "{out:?}");
            assert!(s.path("data").join(&index).exists(), "{out:?}");
            assert_eq!(file(&s, &pack), original(&pack));
            assert!(!s.path("data").join(ID).join("defs.pack.damaged").exists());
            let out = s.json(&["lookup", "snorbitted"]);
            assert_eq!(titles(&out), ["snorbit"], "{out}");
            let subtitle = out["items"][0]["subtitle"].as_str().unwrap();
            assert!(subtitle.contains("fold a map"), "{out}");
        }

        let out = s.bd(&["import", &bundle]);
        assert!(out.status.success(), "{release}: {out:?}");
        for name in [&pack, &index, &"imported.json".to_string()] {
            assert_eq!(file(&s, name), file(&fresh, name), "{release}: {name}");
        }
    }
}
