//! Window and renderer tests. SDL runs on the dummy video driver with a
//! software renderer, and SDL may only be initialised on one thread at a
//! time, so every test here is `#[serial]`. Run with `--test-threads=1`.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Mutex;

use serial_test::serial;
use vnc_client::input::{Action, InputEvent, InputTarget, InputTranslator};
use vnc_client::protocol::framebuffer::{Framebuffer, RectBody, RectUpdate};
use vnc_client::protocol::pixel::PixelFormat;
use vnc_client::protocol::Rect;
use vnc_client::shortcuts::ShortcutBlocker;
use vnc_client::ui::geometry::{DesktopLayout, LEFT, RIGHT, SINGLE};
use vnc_client::ui::toolbar::{Toolbar, BAR_BG, COLOURS, FULLSCREEN, KEYS, PASTE, SCREEN};
use vnc_client::ui::widgets::BUTTON;
use vnc_client::ui::window::{Window, WindowRequests};

/// Records every D-Bus call it would have made and answers `ok`.
struct FakeBlocker {
    ok: bool,
    calls: Rc<RefCell<Vec<bool>>>,
}

impl ShortcutBlocker for FakeBlocker {
    fn call(&mut self, blocked: bool) -> bool {
        self.calls.borrow_mut().push(blocked);
        self.ok
    }
}

struct Sdl {
    _sdl: sdl2::Sdl,
    video: sdl2::VideoSubsystem,
}

fn sdl() -> Sdl {
    sdl2::hint::set("SDL_VIDEODRIVER", "dummy");
    let sdl = sdl2::init().expect("SDL init");
    let video = sdl.video().expect("video subsystem");
    Sdl { _sdl: sdl, video }
}

fn open(s: &Sdl, w: u16, h: u16, colours: u8, screen: &str) -> (Window, Rc<RefCell<Vec<bool>>>) {
    let calls = Rc::new(RefCell::new(Vec::new()));
    let blocker = FakeBlocker { ok: true, calls: calls.clone() };
    let window =
        Window::new_for_test(&s.video, w, h, "window-test", colours, screen.to_string(), Box::new(blocker))
            .expect("window opens");
    (window, calls)
}

/// A framebuffer with one Raw update covering `r`, painted by `colour(x, y)`.
fn paint(fb: &Mutex<Framebuffer>, r: Rect, colour: impl Fn(u16, u16) -> (u8, u8, u8)) {
    let mut data = Vec::new();
    for y in r.y..r.y + r.h {
        for x in r.x..r.x + r.w {
            let (red, green, blue) = colour(x, y);
            data.extend_from_slice(&[blue, green, red, 0]);
        }
    }
    let update = RectUpdate { rect: r, body: RectBody::Raw(data) };
    fb.lock().unwrap().apply(&[update]).expect("raw rect applies");
}

fn framebuffer(w: u16, h: u16) -> Mutex<Framebuffer> {
    Mutex::new(Framebuffer::new(w, h, PixelFormat::for_bits(32).unwrap()))
}

fn centre(r: (i32, i32, i32, i32)) -> (i32, i32) {
    (r.0 + r.2 / 2, r.1 + r.3 / 2)
}

fn click(window: &mut Window, pos: (i32, i32)) {
    let mut translator = InputTranslator::new();
    let (x, y) = pos;
    translator.translate(
        &[
            InputEvent::Button { button: 1, down: true, x, y },
            InputEvent::Button { button: 1, down: false, x, y },
        ],
        window,
    );
}

// --- the renderer ---

#[test]
#[serial]
fn only_dirty_rects_are_uploaded() {
    let s = sdl();
    let (mut window, _) = open(&s, 64, 48, 32, SINGLE);
    let fb = framebuffer(64, 48);
    window.draw(&fb);
    let before = window.uploads();

    paint(&fb, Rect { x: 5, y: 5, w: 10, h: 10 }, |_, _| (255, 0, 0));
    window.draw(&fb);
    assert_eq!(window.uploads(), before + 1, "one dirty rect, one upload");

    window.draw(&fb);
    assert_eq!(window.uploads(), before + 1, "nothing changed, nothing uploaded");

    paint(&fb, Rect { x: 0, y: 0, w: 1, h: 1 }, |_, _| (0, 255, 0));
    paint(&fb, Rect { x: 63, y: 47, w: 1, h: 1 }, |_, _| (0, 0, 255));
    window.draw(&fb);
    assert_eq!(window.uploads(), before + 3, "two dirty rects, two uploads");
}

#[test]
#[serial]
fn zero_height_window_draws_without_panicking() {
    let s = sdl();
    let (mut window, _) = open(&s, 64, 48, 32, SINGLE);
    let fb = framebuffer(64, 48);
    paint(&fb, Rect { x: 0, y: 0, w: 64, h: 48 }, |_, _| (9, 9, 9));
    window.resize(800, 0);
    assert_eq!(window.viewport(), (0, 0, 0, 0));
    window.draw(&fb);
    window.resize(0, 0);
    window.draw(&fb);
}

#[test]
#[serial]
fn halving_averages_2x2_blocks() {
    let s = sdl();
    let (mut window, _) = open(&s, 4, 4, 32, SINGLE);
    let fb = framebuffer(4, 4);
    paint(&fb, Rect { x: 0, y: 0, w: 4, h: 4 }, |x, y| {
        if (x + y) % 2 == 0 {
            (0, 0, 0)
        } else {
            (255, 255, 255)
        }
    });
    // A 1x1 viewport under the toolbar: a quarter of the remote, one halving.
    window.resize(1, Toolbar::HEIGHT + 1);
    assert_eq!(window.viewport(), (0, Toolbar::HEIGHT, 1, 1));
    window.draw(&fb);

    let (w, h, rgba) = window.read_downscaled().expect("a halving pass ran");
    assert_eq!((w, h), (2, 2));
    for (i, px) in rgba.chunks(4).enumerate() {
        for &channel in &px[..3] {
            assert!((100..=155).contains(&channel), "pixel {i}: {px:?}");
        }
    }
}

#[test]
#[serial]
fn draw_shows_the_frame_under_the_toolbar_and_its_tooltip() {
    let s = sdl();
    let (mut window, _) = open(&s, 640, 480, 32, SINGLE);
    let fb = framebuffer(640, 480);
    paint(&fb, Rect { x: 0, y: 0, w: 640, h: 480 }, |x, _| if x < 320 { (200, 10, 10) } else { (10, 10, 200) });
    let paste = window.toolbar().buttons()[PASTE].rect;
    window.pointer_moved(centre(paste));
    assert_eq!(window.toolbar().hovered(), Some(PASTE));
    window.draw(&fb);

    let top = Toolbar::HEIGHT;
    assert_eq!(window.viewport(), (0, top, 640, 480));
    assert_eq!(window.read_pixel(100, top + 200), Some((200, 10, 10)));
    assert_eq!(window.read_pixel(500, top + 200), Some((10, 10, 200)));
    // Empty bar space, right of the buttons.
    assert_eq!(window.read_pixel(600, 5), Some(BAR_BG));
    // The tooltip box hangs below the bar in the button colour.
    let tip_y = paste.1 + paste.3 + 4 + 2;
    assert_eq!(window.read_pixel(paste.0 + 3, tip_y), Some(BUTTON));
    // Some of its text is drawn in TEXT colour (antialiased, so near it).
    let near_text = (paste.0..paste.0 + 60)
        .flat_map(|x| (tip_y..tip_y + 16).map(move |y| (x, y)))
        .filter_map(|(x, y)| window.read_pixel(x, y))
        .any(|(r, g, b)| r > 180 && g > 180 && b > 180);
    assert!(near_text, "tooltip text not drawn");
}

#[test]
#[serial]
fn the_halving_chain_rerenders_only_after_an_upload() {
    let s = sdl();
    let (mut window, _) = open(&s, 640, 480, 32, SINGLE);
    let fb = framebuffer(640, 480);
    // 200x150 is below half of 640x480: one halving pass.
    window.resize(200, Toolbar::HEIGHT + 150);
    window.draw(&fb);
    assert_eq!(window.chain_renders(), 1, "built and rendered once");

    window.draw(&fb);
    assert_eq!(window.chain_renders(), 1, "nothing changed, no re-render");

    paint(&fb, Rect { x: 10, y: 10, w: 4, h: 4 }, |_, _| (255, 255, 255));
    window.draw(&fb);
    assert_eq!(window.chain_renders(), 2, "a dirty upload re-renders the chain");

    // A resize that keeps the same chain sizes re-renders nothing.
    window.resize(202, Toolbar::HEIGHT + 151);
    window.draw(&fb);
    assert_eq!(window.chain_renders(), 2);

    window.invalidate();
    window.draw(&fb);
    assert_eq!(window.chain_renders(), 3, "invalidate re-renders");
}

#[test]
#[serial]
fn invalidate_reuploads_the_whole_frame_once() {
    let s = sdl();
    let (mut window, _) = open(&s, 64, 48, 32, SINGLE);
    let fb = framebuffer(64, 48);
    window.draw(&fb);
    let before = window.uploads();
    window.invalidate();
    assert!(window.needs_redraw());
    window.draw(&fb);
    assert_eq!(window.uploads(), before + 1);
    window.draw(&fb);
    assert_eq!(window.uploads(), before + 1);
}

#[test]
#[serial]
fn many_or_covering_dirty_rects_upload_the_frame_once() {
    let s = sdl();
    let (mut window, _) = open(&s, 64, 48, 32, SINGLE);
    let fb = framebuffer(64, 48);
    window.draw(&fb);
    let before = window.uploads();

    // Two halves cover the frame's area: one upload, not two.
    paint(&fb, Rect { x: 0, y: 0, w: 32, h: 48 }, |_, _| (1, 2, 3));
    paint(&fb, Rect { x: 32, y: 0, w: 32, h: 48 }, |_, _| (1, 2, 3));
    window.draw(&fb);
    assert_eq!(window.uploads(), before + 1);

    // More than COALESCE_RECTS tiny rects: one upload.
    for i in 0..300u16 {
        paint(&fb, Rect { x: i % 64, y: i / 64, w: 1, h: 1 }, |_, _| (9, 9, 9));
    }
    window.draw(&fb);
    assert_eq!(window.uploads(), before + 2);
    assert_eq!(window.read_pixel(5, Toolbar::HEIGHT), Some((9, 9, 9)));
}

#[test]
#[serial]
fn needs_redraw_follows_ui_changes_and_clears_on_draw() {
    let s = sdl();
    let (mut window, _) = open(&s, 640, 480, 32, SINGLE);
    let fb = framebuffer(640, 480);
    assert!(window.needs_redraw(), "a new window has never been drawn");
    window.draw(&fb);
    assert!(!window.needs_redraw());

    // Motion over the image changes nothing on screen.
    window.pointer_moved((300, 300));
    assert!(!window.needs_redraw());
    // Hovering a button shows its tooltip.
    let paste = window.toolbar().buttons()[PASTE].rect;
    window.pointer_moved(centre(paste));
    assert!(window.needs_redraw());
    window.draw(&fb);
    window.pointer_left();
    assert!(window.needs_redraw(), "the tooltip goes");
    window.draw(&fb);

    window.resize(500, 400);
    assert!(window.needs_redraw());
    window.draw(&fb);
    window.act(Action::Colours);
    assert!(window.needs_redraw());
    window.draw(&fb);
    window.act(Action::Refresh);
    assert!(!window.needs_redraw(), "a refresh request draws nothing by itself");
    window.toggle_fullscreen();
    assert!(window.needs_redraw());
}

#[test]
#[serial]
fn the_test_window_reports_its_software_renderer() {
    let s = sdl();
    let (window, _) = open(&s, 64, 48, 32, SINGLE);
    assert_eq!(window.renderer_name(), "software");
}

// --- pointer mapping ---

#[test]
#[serial]
fn to_remote_applies_the_screen_layout() {
    let s = sdl();
    let (mut window, _) = open(&s, 64, 48, 32, SINGLE);
    // 1:1 under the toolbar.
    assert_eq!(window.viewport(), (0, Toolbar::HEIGHT, 64, 48));
    let pos = (32, Toolbar::HEIGHT + 24);
    assert_eq!(window.to_remote(pos), Some((32, 24)));

    window.act(Action::Screen);
    assert_eq!(window.screen(), LEFT);
    let left = DesktopLayout::new(128, 48, 0, 0);
    assert_eq!(window.to_remote(pos), Some(left.place((32, 24), 64, 48)));
    assert_eq!(window.to_remote(pos), Some((16, 24)));

    window.act(Action::Screen);
    assert_eq!(window.screen(), RIGHT);
    assert_eq!(window.to_remote(pos), Some((48, 24)));

    window.act(Action::Screen);
    assert_eq!(window.to_remote(pos), Some((32, 24)));
    // Letterbox and toolbar map to nothing.
    assert_eq!(window.to_remote((32, 5)), None);
}

#[test]
#[serial]
fn to_remote_clamped_moves_onto_the_image_and_applies_the_screen_layout() {
    let s = sdl();
    let (mut window, _) = open(&s, 64, 48, 32, SINGLE);
    // Over the toolbar, and outside the window on each side.
    assert_eq!(window.to_remote_clamped((32, 5)), Some((32, 0)));
    assert_eq!(window.to_remote_clamped((-40, Toolbar::HEIGHT + 24)), Some((0, 24)));
    assert_eq!(window.to_remote_clamped((500, 900)), Some((63, 47)));
    assert_eq!(window.to_remote_clamped((32, Toolbar::HEIGHT + 24)), window.to_remote((32, Toolbar::HEIGHT + 24)));
    window.act(Action::Screen);
    assert_eq!(window.screen(), LEFT);
    assert_eq!(window.to_remote_clamped((500, 5)), Some(DesktopLayout::new(128, 48, 0, 0).place((63, 0), 64, 48)));
}

/// A drag that starts on the remote and ends over the toolbar must still let
/// the button go on the remote.
#[test]
#[serial]
fn a_drag_released_over_the_toolbar_releases_the_remote_button() {
    let s = sdl();
    let (mut window, _) = open(&s, 64, 48, 32, SINGLE);
    let mut translator = InputTranslator::new();
    let on_image = (32, Toolbar::HEIGHT + 24);
    translator.translate(&[InputEvent::Button { button: 1, down: true, x: on_image.0, y: on_image.1 }], &mut window);
    let batch = translator.translate(&[InputEvent::Button { button: 1, down: false, x: 32, y: 5 }], &mut window);
    assert_eq!(batch.payload, vnc_client::protocol::messages::pointer_event(0, 32, 0).to_vec());
}

// --- toolbar actions ---

#[test]
#[serial]
fn the_colours_action_cycles_and_is_reported_once() {
    let s = sdl();
    // Wide enough that the whole toolbar fits.
    let (mut window, _) = open(&s, 640, 480, 32, SINGLE);
    assert_eq!(window.colours(), 32);
    assert_eq!(window.take_requests(), WindowRequests::default());

    // Through the toolbar button, as a click would.
    let button = window.toolbar().buttons()[COLOURS].rect;
    click(&mut window, centre(button));
    assert_eq!(window.colours(), 16);
    assert_eq!(window.toolbar().buttons()[COLOURS].label, "Colour: 16");
    assert_eq!(window.take_requests(), WindowRequests { colours: Some(16), ..Default::default() });
    assert_eq!(window.take_requests(), WindowRequests::default(), "reported once");

    window.act(Action::Colours);
    assert_eq!(window.take_requests().colours, Some(8));
    window.act(Action::Colours);
    assert_eq!(window.take_requests().colours, Some(32));
    assert_eq!(window.colours(), 32);
}

#[test]
#[serial]
fn toggle_fullscreen_updates_the_toolbar_and_the_grab() {
    let s = sdl();
    let (mut window, calls) = open(&s, 64, 48, 32, SINGLE);
    let windowed = window.size();
    assert!(!window.is_fullscreen());
    assert_eq!(window.toolbar().buttons()[KEYS].label, "Keys: local");

    window.toggle_fullscreen();
    assert!(window.is_fullscreen());
    assert_eq!(window.toolbar().buttons()[FULLSCREEN].label, "Windowed");
    assert!(!window.toolbar().visible(), "the bar hides until revealed");
    assert!(window.keyboard_grabbed());
    assert_eq!(window.toolbar().buttons()[KEYS].label, "Keys: remote");
    assert_eq!(*calls.borrow(), [true], "shortcuts blocked, not grabbed");

    // Losing focus hands the keyboard back, and the label follows.
    window.set_focused(false);
    assert!(!window.keyboard_grabbed());
    assert_eq!(window.toolbar().buttons()[KEYS].label, "Keys: local");
    window.set_focused(true);
    assert!(window.keyboard_grabbed());

    window.toggle_fullscreen();
    assert!(!window.is_fullscreen());
    assert_eq!(window.toolbar().buttons()[FULLSCREEN].label, "Fullscreen");
    assert!(window.toolbar().visible());
    assert!(!window.keyboard_grabbed());
    assert_eq!(window.toolbar().buttons()[KEYS].label, "Keys: local");
    assert_eq!(window.size(), windowed, "leaving restores the windowed size");
    assert_eq!(*calls.borrow(), [true, false, true, false]);
}

#[test]
#[serial]
fn the_keyboard_action_toggles_the_grab() {
    let s = sdl();
    let (mut window, calls) = open(&s, 64, 48, 32, SINGLE);
    window.act(Action::Keyboard);
    assert!(window.keyboard_grabbed());
    assert_eq!(window.toolbar().buttons()[KEYS].label, "Keys: remote");
    window.act(Action::Keyboard);
    assert!(!window.keyboard_grabbed());
    assert_eq!(*calls.borrow(), [true, false]);
}

#[test]
#[serial]
fn release_keyboard_hands_the_shortcuts_back() {
    let s = sdl();
    let (mut window, calls) = open(&s, 64, 48, 32, SINGLE);
    window.release_keyboard();
    window.release_keyboard();
    assert_eq!(*calls.borrow(), [false, false], "unconditional, safe to repeat");
}

#[test]
#[serial]
fn refresh_paste_and_disconnect_are_reported() {
    let s = sdl();
    let (mut window, _) = open(&s, 64, 48, 32, SINGLE);
    window.act(Action::Refresh);
    window.act(Action::Paste);
    window.act(Action::Disconnect);
    assert_eq!(
        window.take_requests(),
        WindowRequests { refresh: true, paste: true, disconnect: true, ..Default::default() }
    );
    assert_eq!(window.take_requests(), WindowRequests::default());
}

// --- ported from tests/test_toolbar.py (Window cases) ---

#[test]
#[serial]
fn the_window_cycles_the_depth_and_reports_it() {
    let s = sdl();
    let (mut window, _) = open(&s, 64, 48, 32, SINGLE);
    assert_eq!(window.colours(), 32);
    window.act(Action::Colours);
    assert_eq!(window.colours(), 16);
    assert_eq!(window.take_requests().colours, Some(16));
    assert!(window.toolbar().buttons()[COLOURS].label.contains("16"));
}

#[test]
#[serial]
fn the_window_starts_at_the_depth_it_is_given() {
    let s = sdl();
    let (window, _) = open(&s, 64, 48, 8, SINGLE);
    assert_eq!(window.colours(), 8);
    assert!(window.toolbar().buttons()[COLOURS].label.contains("256"));
}

#[test]
#[serial]
fn the_window_passes_a_refresh_on_to_the_session() {
    let s = sdl();
    let (mut window, _) = open(&s, 64, 48, 32, SINGLE);
    window.act(Action::Refresh);
    assert!(window.take_requests().refresh);
}

#[test]
#[serial]
fn the_window_cycles_the_screen_and_reports_it() {
    let s = sdl();
    let (mut window, _) = open(&s, 64, 48, 32, SINGLE);
    assert_eq!(window.screen(), SINGLE);
    assert_eq!(window.desktop_layout(), None);
    let mut seen = Vec::new();

    window.act(Action::Screen);
    assert_eq!(window.screen(), LEFT);
    assert_eq!(window.desktop_layout(), Some(DesktopLayout::new(128, 48, 0, 0)));
    assert!(window.toolbar().buttons()[SCREEN].label.to_lowercase().contains("left"));
    seen.extend(window.take_requests().screen);
    window.act(Action::Screen);
    seen.extend(window.take_requests().screen);
    window.act(Action::Screen);
    seen.extend(window.take_requests().screen);
    assert_eq!(window.screen(), SINGLE);
    assert_eq!(window.desktop_layout(), None);
    assert_eq!(seen, [LEFT, RIGHT, SINGLE]);
}

#[test]
#[serial]
fn the_window_starts_on_the_screen_it_is_given() {
    let s = sdl();
    let (window, _) = open(&s, 64, 48, 32, RIGHT);
    assert_eq!(window.desktop_layout(), Some(DesktopLayout::new(128, 48, 64, 0)));
    assert!(window.toolbar().buttons()[SCREEN].label.to_lowercase().contains("right"));
}

fn trust_info() -> vnc_client::security::tls::CertInfo {
    use std::time::{Duration, SystemTime};
    let now = SystemTime::now();
    vnc_client::security::tls::CertInfo {
        fingerprint: "ab".repeat(32),
        subject: "CN=host".into(),
        issuer: "CN=host".into(),
        self_signed: true,
        not_before: now - Duration::from_secs(86400),
        not_after: now + Duration::from_secs(86400),
    }
}

fn key_down(key: sdl2::keyboard::Keycode) -> sdl2::event::Event {
    sdl2::event::Event::KeyDown {
        timestamp: 0,
        window_id: 0,
        keycode: Some(key),
        scancode: None,
        keymod: sdl2::keyboard::Mod::empty(),
        repeat: false,
    }
}

#[test]
#[serial]
fn trust_dialog_run_returns_an_outcome_and_releases_its_event_pump() {
    use vnc_client::ui::dialogs::{run, Outcome, TrustDialog};
    let s = sdl();
    let events = s._sdl.event().expect("event subsystem");
    // An unknown user event first: run must ignore it, as it must the session's wake events.
    events.register_custom_event::<u32>().ok();
    events.push_custom_event(7u32).ok();
    events.push_event(key_down(sdl2::keyboard::Keycode::Return)).expect("push");
    let mut dialog = TrustDialog::new(trust_info(), "10.0.0.5".into());
    assert_eq!(run(&s._sdl, &s.video, &mut dialog, "Trust"), Outcome::Once);
    // run's pump is gone: a second one can be made.
    let _pump = s._sdl.event_pump().expect("event pump is free again");
}

#[test]
#[serial]
fn trust_dialog_run_answers_a_button_click() {
    use vnc_client::ui::dialogs::{run, Outcome, TrustDialog};
    let s = sdl();
    let mut dialog = TrustDialog::new(trust_info(), "10.0.0.5".into());
    let (x, y, w, h) = dialog.always_button.rect;
    s._sdl
        .event()
        .unwrap()
        .push_event(sdl2::event::Event::MouseButtonDown {
            timestamp: 0,
            window_id: 0,
            which: 0,
            mouse_btn: sdl2::mouse::MouseButton::Left,
            clicks: 1,
            x: x + w / 2,
            y: y + h / 2,
        })
        .expect("push");
    assert_eq!(run(&s._sdl, &s.video, &mut dialog, "Trust"), Outcome::Always);
}

/// SDL_StopTextInput is global: a dialog that turned text input off on its
/// way out left the session with no characters, so Shift+a typed 'a'.
#[test]
#[serial]
fn a_dialog_leaves_text_input_on_when_it_was_on() {
    use vnc_client::ui::dialogs::{run, Outcome, TrustDialog};
    let s = sdl();
    let text_input = s.video.text_input();
    text_input.start();
    s._sdl.event().unwrap().push_event(key_down(sdl2::keyboard::Keycode::Return)).expect("push");
    let mut dialog = TrustDialog::new(trust_info(), "10.0.0.5".into());
    assert_eq!(run(&s._sdl, &s.video, &mut dialog, "Trust"), Outcome::Once);
    assert!(text_input.is_active(), "the dialog turned text input off");
}

#[test]
#[serial]
fn a_dialog_leaves_text_input_off_when_it_was_off() {
    use vnc_client::ui::dialogs::{run, Outcome, TrustDialog};
    let s = sdl();
    let text_input = s.video.text_input();
    text_input.stop();
    s._sdl.event().unwrap().push_event(key_down(sdl2::keyboard::Keycode::Escape)).expect("push");
    let mut dialog = TrustDialog::new(trust_info(), "10.0.0.5".into());
    assert_eq!(run(&s._sdl, &s.video, &mut dialog, "Trust"), Outcome::Reject);
    assert!(!text_input.is_active(), "the dialog left text input on");
}
