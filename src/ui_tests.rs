//! Clicks through the window off screen. Needs a vault with photos in it:
//! `SPOTLIGHT_TEST_VAULT=<copy of a vault> SPOTLIGHT_SHOTS=<folder> cargo test --release ui_tests -- --ignored`

use crate::ui::{App, style};
use eframe::egui::accesskit::Role;
use eframe::egui::{Context, Event, Key, PointerButton, Pos2, RawInput, pos2};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

type Window = Harness<'static, App>;

fn open(root: &str, size: [f32; 2]) -> Window {
    let root = PathBuf::from(root);
    let mut window = Harness::builder().with_size(size).wgpu().build_eframe(|cc| {
        style(&cc.egui_ctx);
        App::new(&cc.egui_ctx, root).unwrap()
    });
    settle(&mut window);
    window
}

/// Gives the background threads time to load images.
fn settle(window: &mut Window) {
    for _ in 0..12 {
        std::thread::sleep(Duration::from_millis(60));
        window.step();
    }
}

/// The harness skips `raw_input_hook`, so the keys go through it here.
fn press(window: &mut Window, key: Key) {
    let mut input = RawInput::default();
    for pressed in [true, false] {
        input.events.push(Event::Key {
            key,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: Default::default(),
        });
    }
    let ctx: Context = window.ctx.clone();
    eframe::App::raw_input_hook(window.state_mut(), &ctx, &mut input);
    for event in input.events {
        window.event(event);
    }
    settle(window);
}

fn click_at(window: &mut Window, pos: Pos2) {
    window.hover_at(pos);
    window.step();
    for pressed in [true, false] {
        window.event(Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        });
        window.step();
    }
    settle(window);
}

fn click(window: &mut Window, label: &str) {
    window.get_by_label(label).click();
    settle(window);
}

fn shot(window: &mut Window, name: &str) {
    let dir = std::env::var("SPOTLIGHT_SHOTS").expect("SPOTLIGHT_SHOTS");
    window.render().unwrap().save(PathBuf::from(dir).join(format!("{name}.png"))).unwrap();
}

fn grid_label(window: &Window) -> String {
    window.get_by_label_contains("Photo grid").accesskit_node().label().unwrap()
}

#[test]
#[ignore = "needs a vault with photos"]
fn click_through() {
    let vault = std::env::var("SPOTLIGHT_TEST_VAULT").expect("SPOTLIGHT_TEST_VAULT");
    let mut w = open(&vault, [1200.0, 760.0]);
    assert!(grid_label(&w).contains("1 of "));
    let total = format!(" of {} selected", w.state().count());
    shot(&mut w, "1-grid");

    press(&mut w, Key::ArrowRight);
    press(&mut w, Key::ArrowDown);
    assert!(grid_label(&w).contains("6 of "), "{}", grid_label(&w));
    press(&mut w, Key::End);
    shot(&mut w, "2-grid-end");
    press(&mut w, Key::Home);
    press(&mut w, Key::Enter);
    assert!(w.query_by_label("Set as wallpaper").is_some(), "Enter opens the photo");
    std::thread::sleep(Duration::from_secs(4));
    settle(&mut w);
    shot(&mut w, "3-photo");

    press(&mut w, Key::ArrowRight);
    assert!(w.query_by_label_contains("2 of ").is_some(), "the right arrow moves on");
    click(&mut w, "Next");
    assert!(w.query_by_label_contains("3 of ").is_some());
    click(&mut w, "Previous");
    click(&mut w, "Add to favorites");
    assert!(w.query_by_label("Remove from favorites").is_some());
    press(&mut w, Key::Escape);
    assert!(w.query_by_label("Set as wallpaper").is_none(), "Escape closes the photo");

    click(&mut w, "Favorites");
    assert!(grid_label(&w).contains("1 of 1 "), "{}", grid_label(&w));
    shot(&mut w, "4-favorites");
    click_at(&mut w, pos2(100.0, 120.0));
    assert!(w.query_by_label("Remove from favorites").is_some(), "a mouse click opens the photo");
    click(&mut w, "Remove from favorites");
    click(&mut w, "Back to grid");
    assert!(w.query_by_label("No favorites yet").is_some());
    shot(&mut w, "5-no-favorites");
    click(&mut w, "Show all photos");

    click(&mut w, "New");
    assert!(w.query_by_label_contains("Nothing new").is_some());
    click(&mut w, "All");

    w.get_by_label("Search").focus();
    w.step();
    w.get_by_label("Search").type_text("zzzz");
    settle(&mut w);
    assert!(w.query_by_label("Nothing matches \"zzzz\"").is_some());
    shot(&mut w, "6-no-match");
    click(&mut w, "Clear search");
    w.get_by_label("Search").focus();
    w.step();
    w.get_by_label("Search").type_text("mexico");
    settle(&mut w);
    shot(&mut w, "7-search");
    assert!(!grid_label(&w).contains(&total));
    press(&mut w, Key::Escape);
    assert!(grid_label(&w).contains(&total), "Escape clears the search");

    let mut small = open(&vault, [760.0, 480.0]);
    shot(&mut small, "8-small-grid");
    press(&mut small, Key::Enter);
    shot(&mut small, "9-small-photo");
}

#[test]
#[ignore = "needs a vault with photos, and asks Microsoft's server for their dates"]
fn sorts_by_upload_date() {
    let vault = std::env::var("SPOTLIGHT_TEST_VAULT").expect("SPOTLIGHT_TEST_VAULT");
    let mut w = open(&vault, [1200.0, 760.0]);
    let arrival = w.state().first().id.clone();
    let choose = |w: &mut Window, name: &str| {
        w.get_by_role(Role::ComboBox).click();
        settle(w);
        shot(w, "14-sort-menu");
        click(w, name);
    };

    choose(&mut w, "Newest first");
    for _ in 0..40 {
        if w.state().upload_dates().iter().all(Option::is_some) {
            break;
        }
        settle(&mut w);
    }
    let newest = w.state().upload_dates();
    assert!(newest.iter().all(Option::is_some), "every photo got a date");
    assert!(newest.is_sorted_by(|a, b| a >= b) && newest.first() != newest.last(), "{newest:?}");
    assert!(grid_label(&w).contains("1 of "));
    shot(&mut w, "15-newest");
    press(&mut w, Key::Enter);
    assert!(w.query_by_label_contains("Uploaded by Microsoft on ").is_some());
    shot(&mut w, "16-date");
    press(&mut w, Key::Escape);

    let mut small = open(&vault, [760.0, 480.0]);
    assert_eq!(small.state().upload_dates(), newest, "the sort order is remembered");
    shot(&mut small, "17-small-sorted");

    choose(&mut w, "Oldest first");
    assert!(w.state().upload_dates().is_sorted());
    choose(&mut w, "Default order");
    assert_eq!(w.state().first().id, arrival);
}

#[test]
#[ignore = "writes the README screenshots"]
fn readme_shots() {
    let vault = std::env::var("SPOTLIGHT_DEMO_VAULT").expect("SPOTLIGHT_DEMO_VAULT");
    // The size is in pixels: 1200 by 760 points, drawn 1.5 times as sharp.
    let mut w = open(&vault, [1800.0, 1140.0]);
    w.set_pixels_per_point(1.5);
    press(&mut w, Key::ArrowDown);
    press(&mut w, Key::ArrowRight);
    shot(&mut w, "grid");
    press(&mut w, Key::Enter);
    std::thread::sleep(Duration::from_secs(3));
    settle(&mut w);
    shot(&mut w, "photo");
}

#[test]
#[ignore = "writes screenshots"]
fn empty_vault() {
    let dir = std::env::temp_dir().join(format!("spotlight-vault-empty-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut w = open(dir.to_str().unwrap(), [1200.0, 760.0]);
    assert!(w.query_by_label("The vault is empty").is_some());
    assert!(w.query_by_label("Start first fill").is_some());
    shot(&mut w, "0-empty");
    drop(w);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Steps the window until `done`, for up to half a minute.
fn wait_for(window: &mut Window, what: &str, done: impl Fn(&Window) -> bool) {
    for _ in 0..40 {
        if done(window) {
            return;
        }
        settle(window);
    }
    panic!("gave up waiting for {what}");
}

fn files(folder: &Path) -> Vec<String> {
    let entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
    entries.map(|e| e.file_name().to_string_lossy().into_owned()).collect()
}

#[test]
#[ignore = "downloads photos into a new vault"]
fn loads_on_scroll_and_saves_4k_on_request() {
    let root = std::env::temp_dir().join(format!("spotlight-vault-scroll-{}", std::process::id()));
    let (images, thumbs) = (root.join("images"), root.join("thumbs"));
    let found = crate::fetch::run(&root, Some(30), &AtomicBool::new(false), &|_| {}).unwrap().added as usize;
    assert!(found >= 30 && files(&images).is_empty() && files(&thumbs).is_empty(), "the fill downloads no photos");

    let mut w = open(root.to_str().unwrap(), [1200.0, 760.0]);
    assert!(w.query_by_label(&format!("{found} photos")).is_some());
    assert!(w.state().upload_dates().iter().all(Option::is_some), "the fill saves the dates");
    wait_for(&mut w, "the tiles on screen", |_| files(&thumbs).len() >= 16);
    std::thread::sleep(Duration::from_secs(2));
    settle(&mut w);
    let on_screen = files(&thumbs).len();
    assert!(on_screen <= 20 && on_screen < found, "{on_screen} of {found}: only what is on screen is downloaded");
    shot(&mut w, "20-scrolled-in");
    press(&mut w, Key::End);
    wait_for(&mut w, "the last tiles", |_| files(&thumbs).len() > on_screen + 4);
    assert!(files(&images).is_empty(), "looking at photos saves no 4K files");

    press(&mut w, Key::Home);
    press(&mut w, Key::Enter);
    settle(&mut w);
    shot(&mut w, "21-preview");
    assert!(w.query_by_label("Show in folder").is_none());
    w.get_by_label("Save in 4K").click();
    w.step();
    w.step();
    assert!(w.query_by_label("Downloading in 4K").is_some());
    shot(&mut w, "22-saving");
    wait_for(&mut w, "the 4K file", |w| w.query_by_label("Show in folder").is_some());
    assert_eq!(files(&images), [w.state().first().file.clone().unwrap()]);
    let size = image::image_dimensions(images.join(&files(&images)[0])).unwrap();
    assert_eq!(size, (3840, 2160));
    settle(&mut w);
    shot(&mut w, "23-saved");
    press(&mut w, Key::Escape);
    assert!(w.query_by_label_contains(", 1 in 4K (").is_some());
    let sizes: Vec<u64> = files(&thumbs).iter().map(|f| thumbs.join(f).metadata().unwrap().len()).collect();
    println!("{} previews, {} bytes on average", sizes.len(), sizes.iter().sum::<u64>() / sizes.len() as u64);
    drop(w);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
#[ignore = "writes screenshots"]
fn explains_a_failed_download() {
    let root = std::env::temp_dir().join(format!("spotlight-vault-offline-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let db = crate::db::Db::open(&root).unwrap();
    let mut photo = crate::api::parse(include_str!("../tests/response.json")).unwrap().remove(0);
    // Nothing listens on this port, so the download fails at once.
    photo.image_url = "https://127.0.0.1:1/photo.jpg".into();
    db.discover(&photo, true).unwrap();
    drop(db);

    let mut w = open(root.to_str().unwrap(), [1200.0, 760.0]);
    std::thread::sleep(Duration::from_secs(3));
    settle(&mut w);
    shot(&mut w, "30-offline-grid");
    press(&mut w, Key::Enter);
    assert!(w.query_by_label("This photo could not be downloaded").is_some());
    click(&mut w, "Save in 4K");
    wait_for(&mut w, "the reason", |w| w.query_by_label_contains("The photo was not saved: ").is_some());
    assert!(w.query_by_label("Save in 4K").is_some() && files(&root.join("images")).is_empty());
    shot(&mut w, "31-offline-photo");
    drop(w);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
#[ignore = "downloads photos into the test vault"]
fn repairs_a_missing_photo_and_pauses() {
    let vault = std::env::var("SPOTLIGHT_TEST_VAULT").expect("SPOTLIGHT_TEST_VAULT");
    let images = PathBuf::from(&vault).join("images");
    std::fs::write(images.join("left over.part"), b"cut off").unwrap();
    let mut w = open(&vault, [1200.0, 760.0]);
    assert!(!images.join("left over.part").exists(), "partial files are removed");
    let victim = images.join(w.state().first().file.clone().unwrap());
    std::fs::remove_file(&victim).unwrap();

    press(&mut w, Key::Enter);
    wait_for(&mut w, "the message", |w| w.query_by_label("This photo cannot be shown").is_some());
    shot(&mut w, "10-missing");
    click(&mut w, "Download again");
    wait_for(&mut w, "the photo to come back", |_| victim.exists());
    wait_for(&mut w, "the photo on screen", |w| w.query_by_label_contains("cannot be shown").is_none());
    settle(&mut w);
    assert!(w.query_by_label_contains("Downloading this photo").is_none());
    shot(&mut w, "11-repaired");

    click(&mut w, "Continue first fill");
    click(&mut w, "Pause");
    wait_for(&mut w, "the pause", |w| w.query_by_label("Continue first fill").is_some());
    assert!(w.query_by_label_contains("Paused.").is_some());
    shot(&mut w, "12-paused");
}

#[test]
#[ignore = "downloads photos into the test vault"]
fn shows_and_pauses_a_fetch_from_another_process() {
    let vault = std::env::var("SPOTLIGHT_TEST_VAULT").expect("SPOTLIGHT_TEST_VAULT");
    let root = PathBuf::from(&vault);
    let other = std::thread::spawn(move || {
        crate::fetch::run(&root, None, &AtomicBool::new(false), &|_| {}).unwrap()
    });
    std::thread::sleep(Duration::from_secs(2));
    let mut w = open(&vault, [1200.0, 760.0]);
    assert!(w.query_by_label_contains("Fetching in the background").is_some());
    shot(&mut w, "13-background");
    click(&mut w, "Pause");
    assert!(other.join().unwrap().stopped);
    std::thread::sleep(Duration::from_secs(3));
    settle(&mut w);
    assert!(w.query_by_label("Continue first fill").is_some());
}
