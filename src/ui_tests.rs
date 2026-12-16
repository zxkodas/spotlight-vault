//! Clicks through the window off screen. Needs a vault with photos in it:
//! `SPOTLIGHT_TEST_VAULT=<copy of a vault> SPOTLIGHT_SHOTS=<folder> cargo test --release ui_tests -- --ignored`

use crate::ui::{App, style};
use eframe::egui::{Context, Event, Key, PointerButton, Pos2, RawInput, pos2};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use std::path::PathBuf;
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

#[test]
#[ignore = "downloads photos into the test vault"]
fn repairs_a_missing_photo_and_pauses() {
    let vault = std::env::var("SPOTLIGHT_TEST_VAULT").expect("SPOTLIGHT_TEST_VAULT");
    let images = PathBuf::from(&vault).join("images");
    let mut w = open(&vault, [1200.0, 760.0]);
    let victim = images.join(w.state().first_file());
    std::fs::remove_file(&victim).unwrap();
    std::fs::write(images.join("left over.part"), b"cut off").unwrap();

    press(&mut w, Key::Enter);
    std::thread::sleep(Duration::from_secs(1));
    settle(&mut w);
    assert!(w.query_by_label("This photo cannot be shown").is_some());
    shot(&mut w, "10-missing");
    click(&mut w, "Download again");
    for _ in 0..40 {
        settle(&mut w);
        if victim.exists() {
            break;
        }
    }
    assert!(victim.exists(), "the photo came back");
    assert!(!images.join("left over.part").exists(), "partial files are removed");
    shot(&mut w, "11-fetching");
    click(&mut w, "Pause");
    for _ in 0..40 {
        settle(&mut w);
        if w.query_by_label("Continue first fill").is_some() {
            break;
        }
    }
    assert!(w.query_by_label_contains("Paused.").is_some());
    shot(&mut w, "12-paused");
}

#[test]
#[ignore = "downloads photos into the test vault"]
fn shows_and_pauses_a_fetch_from_another_process() {
    let vault = std::env::var("SPOTLIGHT_TEST_VAULT").expect("SPOTLIGHT_TEST_VAULT");
    let root = PathBuf::from(&vault);
    let other = std::thread::spawn(move || {
        crate::fetch::run(&root, None, &std::sync::atomic::AtomicBool::new(false), &|_| {}).unwrap()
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
