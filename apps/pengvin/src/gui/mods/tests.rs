use pengvin_loader::mods::LastLoad;

use super::library::{Entry, Metadata};
use super::matches;

fn entry(file: &str, name: &str, author: &str, version: &str) -> Entry {
    Entry {
        file: file.into(),
        label: "PengVIn Native",
        meta: Metadata { name: name.into(), author: author.into(), version: version.into(), description: String::new() },
        problem: String::new(),
        enabled: true,
        switchable: true,
        last: None,
        kerosene: None,
        readme: None,
        data: None,
        network: false,
        icon: None,
    }
}

/// Puts a package `id` with the library `name` into the mods folder `root`, as a build of it would.
fn package(root: &std::path::Path, id: &str, name: &str) -> String {
    let folder = root.join(id);
    std::fs::create_dir_all(&folder).unwrap();
    let library = format!("lib{}.so", id.replace('-', "_"));
    std::fs::write(folder.join("mod.toml"), format!("name = '{name}'\nlibrary = '{library}'\nenabled = false\n")).unwrap();
    std::fs::write(folder.join(&library), super::kerosene::tests::library(name, "PengVIn")).unwrap();
    format!("{id}/{library}")
}

/// Records the package `id` in the mods folder `root` as one Browse installed.
fn installed_from_browse(root: &std::path::Path, id: &str) {
    let record = crate::mod_browser::InstalledRecord {
        id: id.into(),
        version: "0.1.1".into(),
        commit: String::new(),
        source_tree: String::new(),
        source: crate::mod_browser::SourceKind::Radicle,
        requires: Vec::new(),
        method: crate::mod_browser::InstallMethod::Source,
        prebuilt_sha256: String::new(),
        assets_sha256: Vec::new(),
        origin: String::new(),
    };
    std::fs::write(root.join(id).join(".pengvin-browser.json"), serde_json::to_string(&record).unwrap()).unwrap();
}

/// A square SVG `side` pixels wide.
fn svg(side: u32) -> String {
    format!("<svg xmlns='http://www.w3.org/2000/svg' width='{side}' height='{side}'><rect width='{side}' height='{side}' fill='#d11430'/></svg>")
}

#[test]
fn a_package_row_shows_its_icon_else_the_one_pengvin_keeps_for_it_else_its_initial() {
    // What each package folder holds besides its mod.toml and library, and the width of the tile's
    // picture (none: 0).
    let png = |side: u32| {
        let mut bytes = std::io::Cursor::new(Vec::new());
        image::RgbaImage::new(side, side).write_to(&mut bytes, image::ImageFormat::Png).unwrap();
        bytes.into_inner()
    };
    let too_big = svg(16).replace("<rect", &format!("<!--{}--><rect", " ".repeat(1 << 20)));
    let cases: [(&str, &[(&str, Vec<u8>)], f32); 8] = [
        ("an-svg", &[("icon.svg", svg(16).into_bytes())], 16.0),
        ("a-png", &[("icon.png", png(8))], 8.0),
        ("both", &[("icon.svg", svg(16).into_bytes()), ("icon.png", png(8))], 16.0),
        ("none", &[], 0.0),
        ("broken", &[("icon.png", b"\x89PNG\r\n\x1a\nnot a picture".to_vec())], 0.0),
        ("too-big", &[("icon.svg", too_big.into_bytes())], 0.0),
        ("linked", &[], 0.0),
        // PengVIn's own build from before its icon came with it: the 48-pixel one PengVIn keeps.
        ("cheat-menu", &[], 48.0),
    ];
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("mods");
    let outside = home.path().join("icon.svg");
    std::fs::write(&outside, svg(16)).unwrap();
    for (id, files, _) in &cases {
        package(&root, id, &id.replace('-', " "));
        for (name, bytes) in *files {
            std::fs::write(root.join(id).join(name), bytes).unwrap();
        }
    }
    std::os::unix::fs::symlink(&outside, root.join("linked/icon.svg")).unwrap();

    let rows: Vec<_> = super::library::list(&root).unwrap().entries.into_iter().map(Entry::row).collect();
    for (id, _, want) in cases {
        let row = rows.iter().find(|row| row.file.starts_with(&format!("{id}/"))).unwrap_or_else(|| panic!("no {id} row"));
        assert_eq!(row.icon.size().width as f32, want, "{id}");
        assert!(!row.wordmark, "{id}");
        assert_eq!(row.initial.as_str(), id[..1].to_uppercase(), "{id}");
    }
}

#[test]
fn a_tile_without_a_picture_shows_an_initial_on_a_tint_that_its_name_keeps() {
    use pengvin_gui::slint::{ComponentHandle, Model};

    let cases = [("Photo Mode", "P"), ("  über menu", "Ü"), ("3D Radar", "3"), ("[ES] Traductor", "E"), ("!!!", "")];
    for (title, want) in cases {
        assert_eq!(super::icon::initial(title), want, "{title:?}");
    }

    let _surface = pengvin_gui::Offscreen::new(64, 64).expect("offscreen window");
    let window = super::super::AppWindow::new().unwrap();
    let tints = window.global::<pengvin_gui::Ink>().get_tints().row_count();
    let titles: Vec<String> = (0..64).map(|i| format!("Mod {i}")).collect();
    let picked: std::collections::HashSet<_> = titles.iter().map(|title| super::icon::tint(title)).collect();
    assert!(picked.iter().all(|&tint| usize::try_from(tint).is_ok_and(|tint| tint < tints)), "{picked:?} of {tints}");
    assert_eq!(picked.len(), tints, "64 names leave a tint unused");
    assert_eq!(super::icon::tint("PHOTO MODE"), super::icon::tint("photo mode"));
}

#[test]
fn a_row_is_titled_by_its_metadata_or_by_the_file_without_switch_marks() {
    let cases = [
        (entry("SixM.so", "SixM Linux", "SixM / PengVIn", "0.2.0"), "SixM Linux", "SixM / PengVIn  /  0.2.0"),
        (entry("SixM.so.disabled", "", "", ""), "SixM", ""),
        (entry("plugins/_Menu.asi", "", "", "1.1"), "Menu", "1.1"),
        (entry("plugins/Trainer.v2.asi", "", "Ann", ""), "Trainer.v2", "Ann"),
    ];
    for (entry, title, byline) in cases {
        let file = entry.file.clone();
        let row = entry.row();
        assert_eq!((row.title.as_str(), row.byline.as_str()), (title, byline), "{file}");
        assert_eq!(row.file.as_str(), file);
    }
}

#[test]
fn a_row_is_captioned_by_its_author_or_else_by_its_kind() {
    let cases = [
        ("an author", entry("PengTube/pengtube.so", "PengTube", "ę", "1.0.0"), "", "ę"),
        ("no author", entry("SixM.so", "SixM", "", "0.2.0"), "", "PengVIn Native"),
        ("a problem", entry("Broken.so", "Broken", "Ann", "1"), "Rename this file.", "PengVIn Native"),
    ];
    for (name, mut entry, problem, want) in cases {
        entry.problem = problem.into();
        assert_eq!(entry.row().caption.as_str(), want, "{name}");
    }
}

#[test]
fn a_row_states_the_last_load_and_its_error_only_for_a_time_it_can_place() {
    let cases = [
        (1_765_749_600, None, (false, true)),
        (1_765_749_600, Some("refused"), (false, false)),
        (u64::MAX, Some("refused"), (true, true)),
    ];
    for (at, error, want) in cases {
        let mut entry = entry("SixM.so", "", "", "");
        entry.last = Some(LastLoad { file: entry.file.clone(), at, error: error.map(Into::into) });
        let row = entry.row();
        assert_eq!((row.last_load.is_empty(), row.load_error.is_empty()), want, "{at} {error:?}");
    }
}

#[test]
fn a_row_says_its_mod_uses_the_internet_only_when_its_package_asks_and_can_load() {
    let cases = [
        ("asks", "network = true\n", true, true),
        ("declines", "network = false\n", true, false),
        ("says-nothing", "", true, false),
        ("asks-but-its-library-is-missing", "network = true\n", false, false),
    ];
    for (id, line, library, want) in cases {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join(id);
        std::fs::create_dir_all(&folder).unwrap();
        let named = if library { "lib.so" } else { "missing.so" };
        std::fs::write(folder.join("mod.toml"), format!("name = '{id}'\nlibrary = '{named}'\nenabled = false\n{line}")).unwrap();
        std::fs::write(folder.join("lib.so"), super::kerosene::tests::library(id, "PengVIn")).unwrap();
        let listing = super::library::list(root.path()).unwrap();
        let rows: Vec<_> = listing.entries.into_iter().map(|entry| entry.row()).collect();
        assert_eq!(rows.len(), 1, "{id}");
        assert_eq!(rows[0].network, want, "{id}");
    }
}

#[test]
fn the_search_matches_title_byline_kind_and_file_in_lower_case() {
    let row = entry("Kerosene.so", "Vice Menu", "Ann", "1.1").row();
    let cases = [("", true), ("vice", true), ("ann", true), ("pengvin native", true), ("kerosene.so", true), ("sixm", false)];
    for (query, want) in cases {
        assert_eq!(matches(&row, query), want, "{query:?}");
    }
}

#[test]
fn a_mod_pengvin_builds_is_offered_in_the_listed_folder_until_it_is_there_then_switched_like_any_package() {
    use super::super::{AppWindow, Preferences, Snapshot, assemble};
    use pengvin_gui::slint::Model;
    use pengvin_loader::mods::{discover_packages, switched_on};

    let _surface = pengvin_gui::Offscreen::new(800, 600).expect("offscreen window");
    let home = tempfile::tempdir().unwrap();
    let file = home.path().join("config.toml");
    let fallback = home.path().join("mods");
    let chosen = home.path().join("chosen");
    std::fs::create_dir_all(&fallback).unwrap();
    std::fs::create_dir_all(&chosen).unwrap();
    let app = assemble(AppWindow::new().unwrap(), Preferences::fresh(home.path().join("gui.json")), None, None, None);
    app.state.borrow_mut().config = Some(file.clone());
    app.mods.borrow_mut().fallback = fallback.clone();
    let row = |key: &str| app.mods_ui().get_items().iter().find(|row| row.file == key);
    let loads = |root: &std::path::Path| {
        let plan = discover_packages(root);
        plan.load_order.iter().map(|&i| plan.all[i].id.clone()).collect::<Vec<_>>()
    };
    let names = |folder: &std::path::Path| format!("[title]\nmods = '{}'\n", folder.display());
    for (case, config, root) in [("default folder", names(&fallback), &fallback), ("named folder", names(&chosen), &chosen)] {
        std::fs::write(&file, &config).unwrap();
        app.state.borrow_mut().snapshot = Some(Snapshot::read_from(Some(&file), None));

        // Without a source, each says why and none can be switched on.
        app.mods.borrow_mut().source = Some(Err("No source here.".into()));
        app.fill_mods_now();
        for key in ["/cheat-menu", "/villain-wear", "/spotify-radio", "/wasted-extender", "/radio-volume", "/kerosene"] {
            let offer = row(key).unwrap_or_else(|| panic!("{case}: no {key} row"));
            assert!(offer.offered && !offer.switchable && offer.problem == "No source here.", "{case}: {offer:?}");
        }
        app.toggle_mod("/cheat-menu", true);
        assert!(!app.mods_ui().get_build_busy(), "{case}: a build started without a source");

        app.mods.borrow_mut().source = Some(Ok(()));
        app.fill_mods_now();
        let offer = row("/cheat-menu").unwrap();
        assert!(offer.switchable && !offer.enabled && offer.folder.is_empty(), "{case}: {offer:?}");

        // Built into the folder: a package like any other, and offered no more.
        let built = package(root, "cheat-menu", "Cheat Menu");
        app.fill_mods_now();
        assert!(row("/cheat-menu").is_none(), "{case}");
        assert!(row("/villain-wear").is_some(), "{case}");
        let menu = row(&built).unwrap_or_else(|| panic!("{case}: no package row"));
        assert!(!menu.offered && !menu.enabled && menu.switchable, "{case}: {menu:?}");
        assert_eq!(menu.folder.as_str(), root.join(".pengvin/data/cheat-menu").to_str().unwrap(), "{case}");

        app.toggle_mod(&built, true);
        assert_eq!(loads(root), ["cheat-menu"], "{case}");
        assert!(switched_on(root, "cheat-menu"), "{case}");
        app.toggle_mod(&built, false);
        assert!(loads(root).is_empty(), "{case}: still on");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), config, "{case}: the profile changed");
    }
}

#[test]
fn a_finished_build_is_switched_on_once_and_a_failed_one_says_why() {
    use super::super::{AppWindow, Preferences, assemble};
    use pengvin_loader::mods::{discover_packages, save_enabled_override, switched_on};

    let _surface = pengvin_gui::Offscreen::new(800, 600).expect("offscreen window");
    let home = tempfile::tempdir().unwrap();
    let app = assemble(AppWindow::new().unwrap(), Preferences::fresh(home.path().join("gui.json")), None, None, None);
    let loads = |root: &std::path::Path| {
        let plan = discover_packages(root);
        plan.load_order.iter().map(|&i| plan.all[i].id.clone()).collect::<Vec<_>>()
    };
    let menu = crate::mod_builds::spec("cheat-menu").unwrap();
    let wear = crate::mod_builds::spec("villain-wear").unwrap();
    let root = home.path().join("mods");

    // Failed: nothing is switched on, and the page says why.
    app.mods_ui().set_build_busy(true);
    app.mods_ui().set_working("Building Cheat Menu…".into());
    app.mod_built(menu, &root, Err("Cheat Menu did not build.".into()));
    assert!(!app.mods_ui().get_build_busy());
    assert!(app.mods_ui().get_working().is_empty(), "the page's foot still says it builds");
    assert_eq!(app.app().get_message().as_str(), "Cheat Menu did not build.");
    assert!(!switched_on(&root, "cheat-menu"));

    // Built switched off: switched on.
    package(&root, "cheat-menu", "Cheat Menu");
    app.mods_ui().set_build_busy(true);
    app.mod_built(menu, &root, Ok(()));
    assert!(!app.mods_ui().get_build_busy());
    assert!(app.app().get_message().is_empty(), "{}", app.app().get_message());
    assert!(switched_on(&root, "cheat-menu"));

    // Switched on before it was there: loads as it is.
    save_enabled_override(&root, "villain-wear", true).unwrap();
    package(&root, "villain-wear", "Villain Wear");
    app.mod_built(wear, &root, Ok(()));
    assert!(switched_on(&root, "villain-wear"));
    assert_eq!(loads(&root), ["cheat-menu", "villain-wear"]);
}

#[test]
fn updates_are_read_from_the_checkout_the_kept_answers_came_from() {
    use super::offer::Refusals;
    use crate::mod_builds::{SPECS, Source};

    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("mods");
    let checkout = home.path().join("build");
    // (where this program builds mods from, the checkout updates are read from, whether every mod
    // can be built, when that is known without asking the checkout)
    let cases: [(Result<Option<Source>, String>, Option<&std::path::Path>, Option<bool>); 3] = [
        (Ok(Some(Source::installer(checkout.clone()))), Some(&checkout), None),
        (Ok(None), None, Some(true)),
        (Err("No source here.".into()), None, Some(false)),
    ];
    for (source, want, builds) in cases {
        let refusals = Refusals::of(&root, &source);
        assert_eq!(refusals.checkout(), want, "{:?}", source.as_ref().err());
        if let Some(builds) = builds {
            assert!(SPECS.iter().all(|spec| refusals.builds(spec) == builds), "{:?}", source.as_ref().err());
        }
    }
}

#[test]
fn an_offer_can_be_switched_on_to_build_it_unless_this_program_says_why_not() {
    use super::offer::{Offer, Refusals, read};

    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("mods");
    std::fs::create_dir_all(&root).unwrap();
    let rows = |source: Result<Option<crate::mod_builds::Source>, String>| {
        read(&root, &Refusals::of(&root, &source)).into_iter().map(Offer::row).collect::<Vec<_>>()
    };

    let offered = rows(Ok(None));
    let files: Vec<_> = offered.iter().map(|row| row.file.as_str()).collect();
    assert_eq!(files, ["/cheat-menu", "/villain-wear", "/spotify-radio", "/wasted-extender", "/radio-volume", "/kerosene"]);
    // Nothing is wrong with one that only needs building: it says what switching it on means.
    assert!(offered.iter().all(|row| row.switchable && !row.enabled && row.problem.is_empty() && !row.note.is_empty()), "{offered:?}");

    let another_build = "PengVIn's source checkout holds another build. Update PengVIn, then try again.";
    let refused = rows(Err(another_build.into()));
    assert!(refused.iter().all(|row| !row.switchable && row.problem == another_build && row.note.is_empty()), "{refused:?}");

    // Each shows its own icon before it is built, whether or not it can be; Kerosene its banner's letter.
    for row in offered.iter().chain(&refused) {
        assert!(row.icon.size().width > 0, "{}: no icon", row.file);
        assert_eq!(row.wordmark, row.file == "/kerosene", "{}", row.file);
    }

    // Each in the folder, switched off: offered no more.
    std::fs::create_dir_all(root.join("villain-wear")).unwrap();
    std::fs::write(root.join("Kerosene.so.disabled"), b"").unwrap();
    let files: Vec<_> = rows(Ok(None)).into_iter().map(|row| row.file.to_string()).collect();
    assert_eq!(files, ["/cheat-menu", "/spotify-radio", "/wasted-extender", "/radio-volume"]);

    // One a player built and put there without a package: not offered beside it.
    std::fs::write(root.join("libwasted_extender.so"), b"").unwrap();
    let files: Vec<_> = rows(Ok(None)).into_iter().map(|row| row.file.to_string()).collect();
    assert_eq!(files, ["/cheat-menu", "/spotify-radio", "/radio-volume"]);
}

#[test]
fn the_page_counts_and_names_the_mods_in_the_folder_not_the_ones_it_would_build() {
    use super::super::{AppWindow, Preferences, Snapshot, assemble};
    use pengvin_gui::slint::Model;
    use pengvin_loader::mods::save_enabled_override;

    let _surface = pengvin_gui::Offscreen::new(800, 600).expect("offscreen window");
    let home = tempfile::tempdir().unwrap();
    let file = home.path().join("config.toml");
    let app = assemble(AppWindow::new().unwrap(), Preferences::fresh(home.path().join("gui.json")), None, None, None);
    app.mods.borrow_mut().source = Some(Ok(()));
    // The packages in the folder, the ones switched on -> (installed, on, the one on's title).
    let cases: [(&str, &[(&str, &str)], &[&str], (i32, i32, &str)); 4] = [
        ("an empty folder", &[], &[], (0, 0, "")),
        ("one off", &[("photo", "Photo Mode")], &[], (1, 0, "")),
        ("one on", &[("photo", "Photo Mode"), ("cheat-menu", "Cheat Menu")], &["cheat-menu"], (2, 1, "Cheat Menu")),
        ("two on", &[("photo", "Photo Mode"), ("cheat-menu", "Cheat Menu")], &["photo", "cheat-menu"], (2, 2, "")),
    ];
    for (i, (case, packages, on, want)) in cases.into_iter().enumerate() {
        let root = home.path().join(format!("mods-{i}"));
        std::fs::create_dir_all(&root).unwrap();
        for (id, name) in packages {
            package(&root, id, name);
        }
        for id in on {
            save_enabled_override(&root, id, true).unwrap();
        }
        std::fs::write(&file, format!("[title]\nmods = '{}'\n", root.display())).unwrap();
        app.state.borrow_mut().snapshot = Some(Snapshot::read_from(Some(&file), None));
        app.fill_mods_now();
        let ui = app.mods_ui();
        assert!(ui.get_items().iter().any(|row| row.offered), "{case}: nothing offered");
        assert_eq!((ui.get_installed_count(), ui.get_enabled_count(), ui.get_enabled_name().as_str()), want, "{case}");
    }
}

#[test]
fn refresh_waits_for_a_build_and_asks_again_what_a_build_lacks() {
    use super::super::{AppWindow, Preferences, Snapshot, assemble};
    use super::offer::Refusals;
    use pengvin_gui::slint::Model;

    let _surface = pengvin_gui::Offscreen::new(800, 600).expect("offscreen window");
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("mods");
    std::fs::create_dir_all(&root).unwrap();
    let file = home.path().join("config.toml");
    std::fs::write(&file, format!("[title]\nmods = '{}'\n", root.display())).unwrap();
    let app = assemble(AppWindow::new().unwrap(), Preferences::fresh(home.path().join("gui.json")), None, None, None);
    app.state.borrow_mut().config = Some(file.clone());
    app.state.borrow_mut().snapshot = Some(Snapshot::read_from(Some(&file), None));
    let problems = || app.mods_ui().get_items().iter().filter(|row| row.offered).map(|row| row.problem.to_string()).collect::<Vec<_>>();

    // What was asked before is kept: the read asks nothing.
    app.mods.borrow_mut().refusals = Some(Refusals::of(&root, &Err("asked before".into())));
    app.fill_mods_now();
    assert!(problems().iter().all(|why| why == "asked before"), "{:?}", problems());

    // Refresh during a build reads nothing and keeps the answers.
    app.mods_ui().set_build_busy(true);
    app.mods_ui().invoke_refresh();
    assert!(!app.mods_ui().get_busy(), "a read started during a build");
    assert!(app.mods.borrow().refusals.is_some());

    // Refresh after it asks again.
    app.mods_ui().set_build_busy(false);
    app.mods_ui().invoke_refresh();
    assert!(app.mods_ui().get_busy(), "no read started");
    app.fill_mods_now();
    assert!(problems().iter().all(|why| why != "asked before"), "{:?}", problems());
}

#[test]
fn a_start_is_with_mods_only_when_it_loads_more_than_the_defaults() {
    use super::super::{AppWindow, Preferences, Snapshot, assemble};
    use super::kerosene::tests::library;

    let _surface = pengvin_gui::Offscreen::new(800, 600).expect("offscreen window");
    let home = tempfile::tempdir().unwrap();
    let file = home.path().join("config.toml");
    let app = assemble(AppWindow::new().unwrap(), Preferences::fresh(home.path().join("gui.json")), None, None, None);
    app.mods.borrow_mut().source = Some(Ok(()));
    let folder = |name: &str, plugin: &str, enabled: bool| {
        let dir = home.path().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(plugin), library("Menu", "PengVIn")).unwrap();
        if enabled {
            pengvin_loader::mods::save_enabled_override(&dir, "Menu", true).unwrap();
        }
        dir
    };
    let (on, off, package_on) = (
        folder("on", "Menu.so", true),
        folder("off", "Menu.so.disabled", false),
        folder("package_on", "Menu.so.disabled", false),
    );
    package(&package_on, "cheat-menu", "Cheat Menu");
    pengvin_loader::mods::save_enabled_override(&package_on, "cheat-menu", true).unwrap();
    // Switched on in the folder, but not in it: nothing to load.
    pengvin_loader::mods::save_enabled_override(&off, "villain-wear", true).unwrap();
    app.mods.borrow_mut().fallback = off.clone();
    let mods = |folder: &std::path::Path| format!("[title]\nmods = '{}'\n", folder.display());
    let cases = [
        ("every mod off in the folder", mods(&off), false),
        ("a mod on in the folder", mods(&on), true),
        ("a package on over a folder with every file off", mods(&package_on), true),
        ("a folder that can't be read", mods(&home.path().join("gone")), true),
    ];
    for (case, config, want) in cases {
        std::fs::write(&file, config).unwrap();
        app.state.borrow_mut().snapshot = Some(Snapshot::read_from(Some(&file), None));
        app.fill_mods_now();
        assert_eq!(app.mods_ui().get_modded(), want, "{case}");
    }
}

#[test]
fn a_mod_is_switched_in_the_listed_folder_and_the_profile_stays_as_it_was() {
    use super::super::{AppWindow, Preferences, Snapshot, assemble};
    use super::kerosene::tests::library;
    use std::path::Path;

    let _surface = pengvin_gui::Offscreen::new(800, 600).expect("offscreen window");
    let home = tempfile::tempdir().unwrap();
    let file = home.path().join("config.toml");
    let fallback = home.path().join("mods");
    let chosen = home.path().join("chosen");
    let app = assemble(AppWindow::new().unwrap(), Preferences::fresh(home.path().join("gui.json")), None, None, None);
    app.state.borrow_mut().config = Some(file.clone());
    app.mods.borrow_mut().fallback = fallback.clone();
    // The default folder stands in for the one `title.mods` names while the config names no other.
    let default = format!("[title]\nmods = '{}'\n", fallback.display());
    let named = format!("[title]\nmods = '{}'\n", chosen.display());
    // (case, config, folders made, mod file, pre-enabled, switch on) -> (folder listed, named by the config)
    let cases: [(&str, &str, &[&Path], &str, bool, bool, Option<&Path>, bool); 4] = [
        ("on in the default folder", &default, &[&fallback], "Menu.so.disabled", false, true, Some(&fallback), false),
        ("off in the default folder", &default, &[&fallback], "Menu.so", true, false, Some(&fallback), false),
        ("on in a named folder", &named, &[&fallback, &chosen], "Menu.so.disabled", false, true, Some(&chosen), true),
        ("no default folder", &default, &[], "Menu.so.disabled", false, true, None, false),
    ];
    for (case, config, folders, plugin, pre_enabled, on, want_listed, want_named) in cases {
        for folder in [&fallback, &chosen] {
            let _ = std::fs::remove_dir_all(folder);
        }
        for folder in folders {
            std::fs::create_dir_all(folder).unwrap();
            std::fs::write(folder.join(plugin), library("Menu", "PengVIn")).unwrap();
            if pre_enabled {
                pengvin_loader::mods::save_enabled_override(folder, "Menu", true).unwrap();
            }
        }
        std::fs::write(&file, config).unwrap();
        app.state.borrow_mut().snapshot = Some(Snapshot::read_from(Some(&file), None));
        app.fill_mods_now();
        let ui = app.mods_ui();
        let listed = ui.get_folder().to_string();
        assert_eq!(listed, want_listed.map(|p| p.display().to_string()).unwrap_or_default(), "{case}");
        assert_eq!(ui.get_in_profile(), want_named, "{case}");

        app.toggle_mod(plugin, on);

        if let Some(folder) = want_listed {
            let switched = if on { "Menu.so" } else { "Menu.so.disabled" };
            assert!(folder.join(switched).is_file(), "{case}: not switched");
        }
        assert_eq!(std::fs::read_to_string(&file).unwrap(), config, "{case}: the profile changed");
    }
}

#[test]
fn the_page_shows_the_chosen_mods_readme_and_keeps_its_place_until_the_file_changes() {
    use super::super::{AppWindow, Preferences, Snapshot, assemble};
    use super::kerosene::tests::library;
    use pengvin_gui::slint::Model;

    let _surface = pengvin_gui::Offscreen::new(800, 600).expect("offscreen window");
    let home = tempfile::tempdir().unwrap();
    let mods = home.path().join("mods");
    std::fs::create_dir_all(&mods).unwrap();
    for (file, name) in [("Menu.so.disabled", "Menu"), ("Other.so", "Other")] {
        std::fs::write(mods.join(file), library(name, "PengVIn")).unwrap();
    }
    let readme = mods.join("Menu.md");
    std::fs::write(&readme, "# Menu\n\none\n\ntwo").unwrap();
    let app = assemble(AppWindow::new().unwrap(), Preferences::fresh(home.path().join("gui.json")), None, None, None);
    let file = home.path().join("config.toml");
    std::fs::write(&file, format!("[title]\nmods = '{}'\n", mods.display())).unwrap();
    app.state.borrow_mut().snapshot = Some(Snapshot::read_from(Some(&file), None));
    let ui = app.mods_ui();
    let choose = |name: &str| {
        ui.set_chosen(app.mods.borrow().all.iter().find(|entry| entry.file.ends_with(name)).unwrap().clone());
        app.show_readme(true);
    };
    let shown = || (ui.get_readme().row_count(), ui.get_scrolled());

    app.fill_mods_now();
    choose("Menu.so.disabled");
    assert_eq!(shown(), (2, 0.0), "without the title it repeats");
    ui.set_scrolled(-40.0);
    std::fs::rename(mods.join("Menu.so.disabled"), mods.join("Menu.so")).unwrap();
    let mut renamed = ui.get_chosen();
    renamed.file = "Menu.so".into();
    ui.set_chosen(renamed);
    app.fill_mods_now();
    assert_eq!(shown(), (2, -40.0), "switched on");
    std::fs::write(&readme, "one\n\ntwo\n\nthree").unwrap();
    app.fill_mods_now();
    assert_eq!(shown(), (3, 0.0), "written again");
    ui.set_scrolled(-40.0);
    choose("Other.so");
    assert_eq!(shown(), (0, 0.0), "a mod without one");
}

#[test]
fn a_mods_own_pictures_show_in_a_row_with_its_readme_and_the_mods_folders_do_not() {
    use super::super::{AppWindow, Preferences, Snapshot, assemble};
    use super::kerosene::tests::library;
    use pengvin_gui::slint::Model;

    let _surface = pengvin_gui::Offscreen::new(800, 600).expect("offscreen window");
    let home = tempfile::tempdir().unwrap();
    let mods = home.path().join("mods");
    let png = |path: std::path::PathBuf, width, height| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        image::GrayImage::new(width, height).save(path).unwrap();
    };
    let shots = package(&mods, "shots", "Shots");
    std::fs::write(mods.join("shots/README.md"), "one").unwrap();
    png(mods.join("shots/images/a.png"), 4, 4);
    png(mods.join("shots/images/b.png"), 2, 4);
    png(mods.join("shots/images/c.png"), 4, 2);
    png(mods.join("shots/images/d.png"), 1, 4);
    let alone = package(&mods, "alone", "Alone");
    std::fs::write(mods.join("alone/README.md"), "one").unwrap();
    png(mods.join("alone/images/a.png"), 3, 2);
    // A README that can't be read.
    let unread = package(&mods, "unread", "Unread");
    std::fs::create_dir(mods.join("unread/README.md")).unwrap();
    png(mods.join("unread/images/a.png"), 1, 1);
    std::fs::write(mods.join("Menu.so"), library("Menu", "PengVIn")).unwrap();
    std::fs::write(mods.join("Menu.md"), "one").unwrap();
    png(mods.join("images/a.png"), 1, 1);
    let app = assemble(AppWindow::new().unwrap(), Preferences::fresh(home.path().join("gui.json")), None, None, None);
    let file = home.path().join("config.toml");
    std::fs::write(&file, format!("[title]\nmods = '{}'\n", mods.display())).unwrap();
    app.state.borrow_mut().snapshot = Some(Snapshot::read_from(Some(&file), None));
    let ui = app.mods_ui();
    app.fill_mods_now();
    // (row, where each picture starts at a height of one, the row's length, the longest two side by side)
    let cases = [
        (shots.as_str(), vec![0.0, 1.0, 1.5, 3.5], 3.75, 2.5),
        (unread.as_str(), vec![], 0.0, 0.0),
        (alone.as_str(), vec![0.0], 1.5, 1.5),
        ("Menu.so", vec![], 0.0, 0.0),
        (shots.as_str(), vec![0.0, 1.0, 1.5, 3.5], 3.75, 2.5),
    ];
    for (row, starts, span, pair) in cases {
        ui.set_zoomed(0);
        ui.set_featured(1);
        ui.set_chosen(app.mods.borrow().all.iter().find(|entry| entry.file == row).unwrap().clone());
        app.show_readme(true);
        let shown: Vec<f32> = ui.get_gallery().iter().map(|picture| picture.start).collect();
        assert_eq!((shown, ui.get_gallery_span(), ui.get_gallery_pair()), (starts, span, pair), "{row}");
        assert_eq!((ui.get_zoomed(), ui.get_featured()), (-1, 0), "{row}: the larger picture closes and the first shows large");
    }
}

#[test]
fn villain_wears_package_row_reports_its_optional_assets_in_its_data_folder() {
    use super::super::{AppWindow, Preferences, Snapshot, assemble};
    use pengvin_gui::slint::Model;

    let _surface = pengvin_gui::Offscreen::new(800, 600).expect("offscreen window");
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("mods");
    let file = home.path().join("config.toml");
    std::fs::write(&file, format!("[title]\nmods = '{}'\n", root.display())).unwrap();
    let wear_file = package(&root, "villain-wear", "Villain Wear");
    let menu_file = package(&root, "cheat-menu", "Cheat Menu");
    let app = assemble(AppWindow::new().unwrap(), Preferences::fresh(home.path().join("gui.json")), None, None, None);
    app.state.borrow_mut().config = Some(file.clone());
    app.state.borrow_mut().snapshot = Some(Snapshot::read_from(Some(&file), None));
    app.mods.borrow_mut().source = Some(Ok(()));
    let row = |key: &str| app.mods_ui().get_items().iter().find(|row| row.file == key).unwrap();

    app.fill_mods_now();
    let wear = row(&wear_file);
    let data = root.join(".pengvin/data/villain-wear");
    assert_eq!(wear.styles, pengvin_gui::StylePack::Missing);
    assert_eq!(wear.folder.as_str(), data.to_str().unwrap());
    assert_eq!(row(&menu_file).styles, pengvin_gui::StylePack::Unavailable);
    assert_eq!(row("/kerosene").styles, pengvin_gui::StylePack::Unavailable);

    app.mods_ui().set_chosen(wear);
    app.show_readme(true);
    assert!(app.mods_ui().get_readme().row_count() > 0, "embedded Villain Wear README should render");

    std::fs::create_dir_all(data.join("villain-wear-meshpatch")).unwrap();
    std::fs::write(data.join("villain-wear-meshpatch/index.tsv"), "ok\n").unwrap();
    std::fs::write(data.join("villain-wear-styles.tsv"), "ok\n").unwrap();
    app.fill_mods_now();
    assert_eq!(row(&wear_file).styles, pengvin_gui::StylePack::Other);
}

#[test]
fn mod_browser_lists_filters_tracks_dependencies_and_jumps_to_required_mods() {
    use super::super::{AppWindow, Preferences, Snapshot, assemble};
    use crate::mod_browser::{Catalog, CatalogSnapshot, SourceKind};
    use pengvin_gui::BrowserStatus;
    use pengvin_gui::slint::ComponentHandle;
    use pengvin_gui::slint::Model;

    let _surface = pengvin_gui::Offscreen::new(800, 600).expect("offscreen window");
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("mods");
    std::fs::create_dir_all(&root).unwrap();
    let file = home.path().join("config.toml");
    std::fs::write(&file, format!("[title]\nmods = '{}'\n", root.display())).unwrap();
    let app = assemble(AppWindow::new().unwrap(), Preferences::fresh(home.path().join("gui.json")), None, None, None);
    app.state.borrow_mut().config = Some(file.clone());
    app.state.borrow_mut().snapshot = Some(Snapshot::read_from(Some(&file), None));
    app.mods.borrow_mut().source = Some(Ok(()));
    app.fill_mods_now();

    let catalog = Catalog::parse(&r#"{
        "schema": 1,
        "branch": "mods",
        "updated": "2026-12-16",
        "mods": [
            {
                "id": "vise",
                "name": "VISE",
                "version": "1.0.0",
                "author": "letilav0",
                "category": "Framework",
                "summary": "Phone UI framework.",
                "description": "Provides phone apps.",
                "library": "libvise.so",
                "path": "vise",
                "workspace": true,
                "requires": []
            },
            {
                "id": "palmshift",
                "name": "Palmshift",
                "version": "0.1.1",
                "author": "Piixell",
                "category": "Phone App",
                "summary": "Vehicle dealership phone app.",
                "description": "Order cars on the phone.",
                "library": "libpalmshift.so",
                "path": "palmshift",
                "workspace": false,
                "requires": ["vise"],
                "icon": "ICON",
                "prebuilt": {
                    "repo": "Piixell/Palmshift",
                    "tag": "v0.1.1",
                    "asset": "palmshift-linux-x86_64.tar.gz",
                    "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "size": 1572864
                }
            }
        ]
    }"#.replace("ICON", &svg(24))).unwrap();

    let snapshot = CatalogSnapshot::builtin(
        SourceKind::Radicle,
        "1234567890abcdef1234567890abcdef12345678".into(),
        catalog,
    );

    app.mods.borrow_mut().browser.loading_id = 1;
    app.browser_loaded(1, snapshot, String::new());

    let ui = app.mods_ui();
    assert_eq!(ui.get_browser_source().as_str(), "Radicle");
    assert_eq!(ui.get_browser_commit().as_str(), "123456789");
    assert_eq!(ui.get_browser_items().row_count(), 2);

    // Filter to Phone App category -> only Palmshift shows, marking VISE as missing dependency.
    let phone_cat = app.mods.borrow().browser.categories.iter().position(|c| c == "Phone App").unwrap() as i32;
    ui.set_browser_category(phone_cat);
    app.show_browser(None);
    assert_eq!(ui.get_browser_items().row_count(), 1);
    let chosen = ui.get_browser_chosen();
    assert_eq!(chosen.id.as_str(), "palmshift");
    assert_eq!(chosen.status, BrowserStatus::Available);
    assert_eq!(chosen.missing_deps_count, 1);
    assert_eq!(chosen.requires_summary.as_str(), "VISE");
    assert!(chosen.has_source);
    assert!(chosen.has_prebuilt);
    assert!(chosen.prebuilt_info.as_str().contains("github.com/Piixell/Palmshift"));
    assert!(chosen.prebuilt_info.as_str().contains("1.5 MB"));
    assert_eq!(ui.get_browser_deps().row_count(), 1);
    let dep = ui.get_browser_deps().row_data(0).unwrap();
    assert_eq!((dep.id.as_str(), dep.installed), ("vise", false));

    // Clicking dependency VISE clears the restrictive category filter and selects VISE.
    app.browser_select_id("vise");
    assert_eq!(ui.get_browser_category(), 0);
    assert_eq!(ui.get_browser_chosen().id.as_str(), "vise");
    assert_eq!(ui.get_browser_required_by().row_count(), 1);
    assert!(!ui.get_browser_has_installed_dependents());

    // VISE put in the folder by hand, Palmshift installed from Browse: both installed, and the
    // dependent's warning shows.
    package(&root, "vise", "VISE");
    package(&root, "palmshift", "Palmshift");
    installed_from_browse(&root, "palmshift");
    app.refresh_browser_statuses();
    app.show_browser(Some("vise".into()));
    assert_eq!(ui.get_browser_chosen().status, BrowserStatus::Installed);
    assert!(ui.get_browser_has_installed_dependents());

    // Browse offers to remove only what it installed, and asks first.
    app.ui.show().unwrap();
    app.app().set_page(pengvin_gui::Page::Mods);
    ui.set_browsing(true);
    let remove = || pengvin_gui::navigation::activate(&app.ui, "Remove");
    assert!(!ui.get_browser_chosen().managed && remove().is_err(), "Remove offered for a folder put there by hand");
    app.browser_select_id("palmshift");
    assert!(ui.get_browser_chosen().managed);
    remove().unwrap();
    assert!(root.join("palmshift").exists(), "removed without asking");
    remove().unwrap();
    assert!(!root.join("palmshift").exists());
    app.show_browser(Some("vise".into()));
    assert!(!ui.get_browser_has_installed_dependents());
    assert!(root.join("vise").exists());

    // An installed mod has the tile of its row on the Installed list; one that is not, the icon
    // its catalog gives it.
    std::fs::write(root.join("vise/icon.svg"), svg(16)).unwrap();
    app.fill_mods_now();
    let tiles: Vec<_> = ui.get_browser_items().iter().map(|row| (row.id.to_string(), row.icon.size().width, row.initial.to_string())).collect();
    assert_eq!(tiles, [("vise".to_owned(), 16, "V".to_owned()), ("palmshift".to_owned(), 24, "P".to_owned())]);

    // A catalog icon that is missing, too long or no picture leaves the initial.
    let too_long = svg(24).replace("<rect", &format!("<!--{}--><rect", " ".repeat(64 << 10)));
    for (case, icon) in [("none", String::new()), ("too long", too_long), ("not a picture", "<svg".to_owned())] {
        let shown = super::icon::Icon::from_catalog(&icon).map_or(0, |icon| icon.image().size().width);
        assert_eq!(shown, 0, "{case}");
    }
}

#[test]
fn mod_browser_lists_added_sources_beside_the_builtin_catalog() {
    use super::super::{AppWindow, Preferences, Snapshot, assemble};
    use crate::mod_browser::sources::SourceLink;
    use crate::mod_browser::{Catalog, CatalogSnapshot, Origin, SourceKind};
    use pengvin_gui::slint::Model;

    let _surface = pengvin_gui::Offscreen::new(800, 600).expect("offscreen window");
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("mods");
    std::fs::create_dir_all(&root).unwrap();
    let file = home.path().join("config.toml");
    std::fs::write(&file, format!("[title]\nmods = '{}'\n", root.display())).unwrap();
    let app = assemble(AppWindow::new().unwrap(), Preferences::fresh(home.path().join("gui.json")), None, None, None);
    app.state.borrow_mut().config = Some(file.clone());
    app.state.borrow_mut().snapshot = Some(Snapshot::read_from(Some(&file), None));
    app.mods.borrow_mut().source = Some(Ok(()));
    app.mods.borrow_mut().browser.sources_file = Some(home.path().join("mod-sources.toml"));
    app.fill_mods_now();

    let builtin = Catalog::parse(
        r#"{"schema": 1, "mods": [{"id": "vise", "name": "VISE", "library": "libvise.so", "path": "vise"}]}"#,
    )
    .unwrap();
    let added = Catalog::parse(
        r#"{"schema": 1, "mods": [
            {"id": "vise", "name": "Fake VISE", "library": "libvise.so", "path": "vise"},
            {"id": "cool-app", "name": "Cool App", "library": "libcool.so", "path": "cool", "requires": ["vise"]}
        ]}"#,
    )
    .unwrap();
    let link = SourceLink::parse("https://github.com/me/stuff").unwrap();
    let broken = SourceLink::parse("rad:z3gqcJUoA1n9HaHKufZs5FCSGazv5").unwrap();
    let mut snapshot = CatalogSnapshot::builtin(SourceKind::Radicle, "a".repeat(40), builtin);
    snapshot.merge(
        Origin {
            label: link.label(),
            link: Some(link.clone()),
            commit: "b".repeat(40),
            root: None,
            single_mod: false,
            listed: 0,
            problem: String::new(),
        },
        added,
    );
    snapshot.add_failed(broken, "could not fetch".into());

    app.mods.borrow_mut().browser.loading_id = 1;
    app.browser_loaded(1, snapshot.clone(), String::new());
    let ui = app.mods_ui();

    // The built-in VISE wins over the added source's copy; the added mod is labelled with its source.
    assert_eq!(ui.get_browser_items().row_count(), 2);
    app.browser_select_id("cool-app");
    assert_eq!(ui.get_browser_chosen().origin.as_str(), "github.com/me/stuff");
    assert_eq!(ui.get_browser_deps().row_count(), 1, "cross-source dependency on the built-in VISE");
    app.browser_select_id("vise");
    assert_eq!(ui.get_browser_chosen().name.as_str(), "VISE");
    assert_eq!(ui.get_browser_chosen().origin.as_str(), "");

    assert_eq!(ui.get_browser_added_count(), 2);
    let rows = ui.get_browser_sources();
    assert_eq!(rows.row_count(), 3);
    let builtin_row = rows.row_data(0).unwrap();
    assert!(builtin_row.builtin);
    let added_row = rows.row_data(1).unwrap();
    assert_eq!(added_row.key.as_str(), "https://github.com/me/stuff");
    assert_eq!(added_row.detail.as_str(), "Catalog · 1 mod · bbbbbbbbb");
    assert!(added_row.problem.contains("vise"), "duplicate id is reported: {}", added_row.problem);
    assert_eq!(rows.row_data(2).unwrap().problem.as_str(), "could not fetch");
    assert_eq!(ui.get_browser_error().as_str(), "", "mods are listed, so no catalog error");

    // A bad link is refused without saving anything.
    app.browser_add_source("https://gitlab.com/a/b");
    assert!(ui.get_browser_source_problem().contains("GitHub, GTAHub and Radicle"));
    assert!(!home.path().join("mod-sources.toml").exists());

    // A load leaves that problem as it is. A sources file that cannot be read is reported until a
    // load reads it again.
    let load = |id: u64, file_problem: &str| {
        app.mods.borrow_mut().browser.loading_id = id;
        app.browser_loaded(id, snapshot.clone(), file_problem.to_owned());
        ui.get_browser_source_problem().to_string()
    };
    assert!(load(2, "").contains("GitHub, GTAHub and Radicle"));
    assert_eq!(load(3, "mod-sources.toml could not be read"), "mod-sources.toml could not be read");
    assert_eq!(load(4, "mod-sources.toml could not be read"), "mod-sources.toml could not be read");
    assert_eq!(load(5, ""), "", "the file reads again");
}

#[test]
fn a_load_lists_its_sources_at_once_and_keeps_checkouts_unless_the_whole_file_is_read() {
    use super::super::{AppWindow, Preferences, Snapshot, assemble};
    use crate::mod_browser::{Catalog, CatalogSnapshot, InstallMode, SourceKind};
    use pengvin_gui::slint::Model;
    use std::sync::atomic::Ordering;

    let _surface = pengvin_gui::Offscreen::new(800, 600).expect("offscreen window");
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("mods");
    std::fs::create_dir_all(&root).unwrap();
    let file = home.path().join("config.toml");
    std::fs::write(&file, format!("[title]\nmods = '{}'\n", root.display())).unwrap();
    let app = assemble(AppWindow::new().unwrap(), Preferences::fresh(home.path().join("gui.json")), None, None, None);
    app.state.borrow_mut().config = Some(file.clone());
    app.state.borrow_mut().snapshot = Some(Snapshot::read_from(Some(&file), None));
    app.mods.borrow_mut().source = Some(Ok(()));
    let sources = home.path().join("mod-sources.toml");
    app.mods.borrow_mut().browser.sources_file = Some(sources.clone());
    app.fill_mods_now();
    let ui = app.mods_ui();

    // A line saved by a PengVIn that still took private seeds no longer parses.
    std::fs::write(
        &sources,
        "sources = ['https://github.com/a/b', 'https://192.168.1.2/z3gqcJUoA1n9HaHKufZs5FCSGazv5.git']\n",
    )
    .unwrap();
    let first = app.browser_start_load(SourceKind::GitHub);
    assert_eq!(first.links.len(), 1);
    assert!(!first.prune, "the left-out line's checkout is kept");
    assert!(first.file_problem.contains("192.168.1.2"), "{}", first.file_problem);
    // The source's row is there to remove before the load ends.
    let rows = ui.get_browser_sources();
    assert_eq!(rows.row_count(), 2);
    assert_eq!(rows.row_data(1).unwrap().key.as_str(), "https://github.com/a/b");
    assert_eq!(ui.get_browser_added_count(), 1);

    std::fs::write(&sources, "sources = [\n").unwrap();
    let broken = app.browser_start_load(SourceKind::GitHub);
    assert!(first.cancel.load(Ordering::Relaxed), "the replaced load stops its fetches");
    assert!(!broken.cancel.load(Ordering::Relaxed));
    assert!(broken.links.is_empty() && !broken.prune && !broken.file_problem.is_empty());

    std::fs::write(&sources, "sources = ['https://github.com/a/b']\n").unwrap();
    let whole = app.browser_start_load(SourceKind::GitHub);
    assert!(whole.prune && whole.file_problem.is_empty());

    // No install starts while sources are fetched: it would wait behind them on the build lock.
    assert!(ui.get_browser_loading());
    app.mods.borrow_mut().browser.snapshot =
        Some(CatalogSnapshot::builtin(SourceKind::GitHub, String::new(), Catalog::default()));
    app.browser_install("not-listed", Some(InstallMode::PrebuiltPreferred));
    assert!(!ui.get_build_busy());
}

#[test]
fn embedded_names_survive_package_fallbacks_but_explicit_names_take_precedence() {
    use super::kerosene::tests::library;
    let tmp = tempfile::tempdir().unwrap();
    let bytes = library("Spotify Radio", "Dot");
    for (folder, manifest, expected) in [
        ("", None, "Spotify Radio"),
        ("spotify-radio", None, "Spotify Radio"),
        ("spotify-radio", Some("library = 'spotify-radio.so'\n"), "Spotify Radio"),
        ("spotify-radio", Some("name = 'My Radio'\nlibrary = 'spotify-radio.so'\n"), "My Radio"),
        ("spotify-radio", Some("name = 'spotify-radio'\nlibrary = 'spotify-radio.so'\n"), "spotify-radio"),
    ] {
        let root = tempfile::tempdir_in(tmp.path()).unwrap();
        let package = root.path().join(folder);
        std::fs::create_dir_all(&package).unwrap();
        std::fs::write(package.join("spotify-radio.so"), &bytes).unwrap();
        if let Some(manifest) = manifest {
            std::fs::write(package.join("mod.toml"), manifest).unwrap();
        }
        let mut entries = super::library::list(root.path()).unwrap().entries;
        assert_eq!(entries.len(), 1);
        let row = entries.remove(0).row();
        assert_eq!(row.title.as_str(), expected);
        assert!(row.problem.is_empty() && row.switchable && !row.enabled);
    }
}


#[test]
fn spotify_uses_the_shared_offer_and_switches_the_selected_package_with_its_controls() {
    use super::super::{AppWindow, Preferences, Snapshot, assemble};
    use pengvin_gui::slint::Model;
    use pengvin_loader::mods::switched_on;
    let _surface = pengvin_gui::Offscreen::new(800, 600).expect("offscreen window");
    let home = tempfile::tempdir().unwrap();
    let config = home.path().join("config.toml");
    let root = home.path().join("selected");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(&config, format!("[title]\nmods = '{}'\n", root.display())).unwrap();
    let app = assemble(AppWindow::new().unwrap(), Preferences::fresh(home.path().join("gui.json")), None, None, None);
    app.state.borrow_mut().config = Some(config.clone());
    app.state.borrow_mut().snapshot = Some(Snapshot::read_from(Some(&config), None));
    app.mods.borrow_mut().source = Some(Err("No source here.".into()));
    app.fill_mods_now();
    let row = |file: &str| app.mods_ui().get_items().iter().find(|row| row.file == file).unwrap();
    let offer = row("/spotify-radio");
    assert!(offer.offered && !offer.enabled && !offer.switchable);
    app.mods_ui().set_chosen(offer);
    app.show_readme(true);
    assert!(app.mods_ui().get_readme().row_count() > 0);
    app.toggle_mod("/spotify-radio", true);
    assert!(!app.mods_ui().get_build_busy());

    let package = root.join("spotify-radio");
    std::fs::create_dir_all(&package).unwrap();
    std::fs::write(package.join("mod.toml"), include_str!("../../../../../mods/spotify-radio/mod.toml")).unwrap();
    std::fs::write(package.join("spotify-radio.so"), super::kerosene::tests::library("Spotify Radio", "Dot")).unwrap();
    app.fill_mods_now();
    assert!(app.mods_ui().get_items().iter().all(|row| row.file != "/spotify-radio"));
    let installed = row("spotify-radio/spotify-radio.so");
    assert!(!installed.offered && !installed.enabled && installed.switchable);
    assert_eq!(installed.folder.as_str(), root.join(".pengvin/data/spotify-radio").to_str().unwrap());
    assert!(installed.byline.starts_with("Dot"));
    app.mods_ui().set_chosen(installed);
    app.show_readme(true);
    assert!(app.mods_ui().get_readme().row_count() > 0);
    let spec = crate::mod_builds::spec("spotify-radio").unwrap();
    app.mod_built(spec, &root, Ok(()));
    assert!(switched_on(&root, "spotify-radio"));
    app.toggle_mod("spotify-radio/spotify-radio.so", false);
    assert!(!switched_on(&root, "spotify-radio"));
}
