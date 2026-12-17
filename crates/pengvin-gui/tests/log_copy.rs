//! The log panes' Copy puts every line shown on the clipboard, and the text itself selects for Ctrl+C.

use pengvin_gui::slint::platform::{Key, PointerEventButton, WindowEvent};
use pengvin_gui::slint::{ComponentHandle, LogicalPosition, SharedString};
use pengvin_gui::{App, AppWindow, Ink, Offscreen, Page};

const OUTPUT: &str = "2026-12-10T19:09:12.000000Z INFO setup: first step\nsecond line\n2026-12-10T19:09:13.000000Z ERROR boom";
// On the Setup page of a 1280 x 800 window, its log shown: the header's Show log, the pane's Copy, the word
// "second" on the output's second line, a point in the text that a long output fills, and a spot on the page
// outside the pane.
const SHOW_LOG: (f32, f32) = (1080.0, 117.0);
const COPY: (f32, f32) = (1185.0, 186.0);
const SECOND: (f32, f32) = (630.0, 252.0);
const MIDDLE: (f32, f32) = (630.0, 500.0);
const OUTSIDE: (f32, f32) = (300.0, 600.0);

/// The Setup page with `setup`'s output, and its log opened from the header.
fn opened(setup: impl FnOnce(&App)) -> (Offscreen, AppWindow) {
    let surface = Offscreen::new(1280, 800).expect("offscreen window");
    let ui = AppWindow::new().expect("window");
    setup(&ui.global::<App>());
    ui.global::<App>().set_page(Page::Setup);
    ui.show().expect("show");
    ui.global::<Ink>().set_motion(false);
    ui.invoke_play_intro();
    surface.frame();
    press(&ui, SHOW_LOG);
    surface.frame();
    (surface, ui)
}

fn press(ui: &AppWindow, (x, y): (f32, f32)) {
    let position = LogicalPosition::new(x, y);
    let window = ui.window();
    window.dispatch_event(WindowEvent::PointerMoved { position });
    window.dispatch_event(WindowEvent::PointerPressed { position, button: PointerEventButton::Left });
    window.dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Left });
}

fn key(ui: &AppWindow, text: SharedString, pressed: bool) {
    let event = if pressed { WindowEvent::KeyPressed { text } } else { WindowEvent::KeyReleased { text } };
    ui.window().dispatch_event(event);
}

fn ctrl(ui: &AppWindow, letter: &str) {
    let control: SharedString = Key::Control.into();
    key(ui, control.clone(), true);
    key(ui, letter.into(), true);
    key(ui, letter.into(), false);
    key(ui, control, false);
}

fn ctrl_c(ui: &AppWindow) {
    ctrl(ui, "c");
}

/// Everything the focused text shows, through Ctrl+A and Ctrl+C.
fn all_shown(surface: &Offscreen, ui: &AppWindow) -> String {
    ctrl(ui, "a");
    ctrl_c(ui);
    surface.clipboard()
}

/// Selects the word under `point` with a double click and copies it.
fn word_at(surface: &Offscreen, ui: &AppWindow, point: (f32, f32)) -> String {
    press(ui, point);
    press(ui, point);
    ctrl_c(ui);
    surface.clipboard()
}

fn setup_output(app: &App) {
    app.set_output(OUTPUT.into());
    app.set_output_name("pengvin setup".into());
}

/// `line000`, `line001`, … with `digits` digits each, one per text line.
fn numbered(lines: std::ops::Range<u32>, digits: usize) -> String {
    lines.map(|line| format!("line{line:0digits$}")).collect::<Vec<_>>().join("\n")
}

fn number(word: &str) -> u32 {
    word.trim_start_matches("line").parse().expect(word)
}

/// The Setup page on an output longer than the pane, which starts at its end.
fn opened_on(output: String) -> (Offscreen, AppWindow) {
    opened(|app| {
        app.set_output(output.into());
        app.set_output_name("pengvin setup".into());
    })
}

/// A single click elsewhere in the text drops the selection. It leaves the (hidden) cursor on that line.
fn click_elsewhere_in_the_text(ui: &AppWindow) {
    press(ui, (MIDDLE.0 + 80.0, MIDDLE.1 - 100.0));
}

/// The word under MIDDLE, read with a fresh double click: a press away first, so the presses before don't count.
fn word_now_at_middle(surface: &Offscreen, ui: &AppWindow) -> String {
    surface.frame();
    press(ui, OUTSIDE);
    word_at(surface, ui, MIDDLE)
}

#[test]
fn copy_puts_every_line_shown_on_the_clipboard() {
    let (surface, ui) = opened(setup_output);
    // A word selected first: Copy takes every line, not the selection.
    assert_eq!(word_at(&surface, &ui, SECOND), "second");
    press(&ui, COPY);
    assert_eq!(surface.clipboard(), OUTPUT);
}

#[test]
fn new_lines_move_the_text_up_to_follow_the_end() {
    let (surface, ui) = opened_on(numbered(0..80, 3));
    let before = word_at(&surface, &ui, MIDDLE);
    // The 40 new lines, more than the pane holds, push the cursor this leaves out of view.
    click_elsewhere_in_the_text(&ui);
    ui.global::<App>().set_output(numbered(0..120, 3).into());
    assert_eq!(number(&word_now_at_middle(&surface, &ui)), number(&before) + 40);
}

#[test]
fn a_selection_keeps_its_text_while_output_arrives() {
    // Lines added; and the output at its 300-line cap, where ten new lines drop the ten oldest and every line's
    // byte offsets change, with new lines as long as the old ones and longer.
    let cases = [
        ("lines only added", 0..80, 0..120, 3),
        ("capped, same length", 0..300, 10..310, 3),
        ("capped, longer lines", 0..300, 10..310, 4),
    ];
    // Each case on its own thread, as an offscreen window's platform is set once per thread; all at once.
    let runs: Vec<_> = cases.map(|(name, before, after, digits)| {
        let run = std::thread::spawn(move || {
            let (surface, ui) = opened_on(numbered(before.clone(), 3));
            let picked = word_at(&surface, &ui, MIDDLE);
            ui.global::<App>().set_output(numbered(after.clone(), digits).into());
            surface.frame();
            ctrl_c(&ui);
            assert_eq!(surface.clipboard(), picked, "case {name}: Ctrl+C after the lines came");
            click_elsewhere_in_the_text(&ui);
            surface.frame();
            assert_eq!(all_shown(&surface, &ui), numbered(after, digits), "case {name}: the latest once nothing is selected");
        });
        (name, run)
    }).into_iter().collect();
    for (name, run) in runs {
        run.join().unwrap_or_else(|_| panic!("case {name}"));
    }
}

#[test]
fn a_double_click_that_ends_a_selection_picks_the_word_under_it() {
    let (surface, ui) = opened_on(numbered(0..80, 3));
    let picked = word_at(&surface, &ui, MIDDLE);
    // More lines than the pane holds come while the word is selected.
    ui.global::<App>().set_output(numbered(0..120, 3).into());
    surface.frame();
    press(&ui, OUTSIDE);
    // The first press clears the selection, so the latest text shows (the app runs a frame between presses);
    // the text under the pointer must stay for the second.
    press(&ui, MIDDLE);
    surface.frame();
    press(&ui, MIDDLE);
    ctrl_c(&ui);
    assert_eq!(surface.clipboard(), picked);
}

#[test]
fn a_double_click_across_a_new_line_stays_at_the_word_clicked() {
    let (surface, ui) = opened_on(numbered(0..80, 3));
    let clicked = word_at(&surface, &ui, MIDDLE);
    click_elsewhere_in_the_text(&ui);
    surface.frame();
    press(&ui, OUTSIDE);
    // A line comes between the two presses. Following the end moves the text under the pointer by that line,
    // and Slint anchors the second press there, so the selection can take in the next line too; it must not
    // reach for the end, where the cursor would be had it followed.
    press(&ui, MIDDLE);
    ui.global::<App>().set_output(numbered(0..81, 3).into());
    surface.frame();
    press(&ui, MIDDLE);
    ctrl_c(&ui);
    let copied = surface.clipboard();
    assert!(copied.starts_with(&clicked) && copied.lines().count() <= 2, "{copied:?}");
}

#[test]
fn output_from_a_new_source_drops_the_selection_and_shows_at_once() {
    let (surface, ui) = opened_on(numbered(0..80, 3));
    let picked = word_at(&surface, &ui, MIDDLE);
    let app = ui.global::<App>();
    // Another job's output, as long, numbered from 1000.
    app.set_output(numbered(1000..1080, 4).into());
    app.set_output_source(app.get_output_source() + 1);
    let shown = word_now_at_middle(&surface, &ui);
    assert_eq!(number(&shown), number(&picked) + 1000);
}
