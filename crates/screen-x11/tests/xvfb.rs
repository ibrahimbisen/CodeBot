//! The proof on a real X server: a picture of a window, a key, a click, the clipboard, and no entry without the
//! cookie. It needs `Xvfb`; with `CODEBOT_X11_TEST=1` a missing server is a failure.
#![cfg(target_os = "linux")]
#![allow(unsafe_code)]

use std::time::{Duration, Instant};

use codebot_screen_x11::virtual_desktop::{VirtualDisplay, missing};
use codebot_screen_x11::{Clipboard, Screen, event_of};
use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{ConnectionExt, CreateWindowAux, EventMask, InputFocus, WindowClass};

fn next(connection: &impl Connection, wanted: impl Fn(&Event) -> bool) -> Event {
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(event) = connection.poll_for_event().unwrap()
            && wanted(&event)
        {
            return event;
        }
        assert!(Instant::now() < until, "the event did not arrive");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn picture_key_click_and_clipboard_on_a_virtual_display() {
    if missing().contains(&"Xvfb") {
        assert!(std::env::var_os("CODEBOT_X11_TEST").is_none(), "Xvfb is missing");
        eprintln!("skipped: Xvfb is not installed");
        return;
    }
    let folder = std::env::temp_dir().join(format!("codebot-x11-test-{}", std::process::id()));
    let server = VirtualDisplay::start(&folder).unwrap();

    // Without the cookie, no program gets in.
    // SAFETY: this test binary has one test, and no other thread reads the environment now.
    unsafe { std::env::set_var("XAUTHORITY", folder.join("none")) };
    assert!(x11rb::connect(Some(&server.display)).is_err(), "the display let in a program without the cookie");
    unsafe {
        std::env::set_var("XAUTHORITY", &server.authority);
        std::env::set_var("DISPLAY", &server.display);
    }

    let (window_side, number) = x11rb::connect(None).unwrap();
    let root = window_side.setup().roots[number].root;
    let window = window_side.generate_id().unwrap();
    let events = EventMask::KEY_PRESS | EventMask::BUTTON_PRESS | EventMask::EXPOSURE;
    let look = CreateWindowAux::new().background_pixel(0x00FF_0000).event_mask(events);
    window_side.create_window(24, window, root, 0, 0, 200, 100, 0, WindowClass::INPUT_OUTPUT, 0, &look).unwrap();
    window_side.map_window(window).unwrap();
    window_side.flush().unwrap();
    next(&window_side, |event| matches!(event, Event::Expose(_)));
    window_side.set_input_focus(InputFocus::PARENT, window, 0u32).unwrap();
    window_side.get_input_focus().unwrap().reply().unwrap();

    let screen = Screen::open(None).unwrap();
    let (width, height, pixels) = screen.pixels().unwrap();
    assert_eq!((width, height), (1920, 1080));
    let at = (50 * width as usize + 100) * 4;
    assert_eq!(&pixels[at..at + 3], [0, 0, 255], "blue, green, red of the window");
    let frame = screen.capture_jpeg(640).unwrap();
    assert_eq!((frame.width, frame.jpeg.get(..2)), (640, Some([0xFF, 0xD8].as_slice())));

    let play = |value: serde_json::Value| screen.play(&event_of(&value).unwrap()).unwrap();
    let typed = |event: Event| {
        let Event::KeyPress(press) = event else { unreachable!() };
        let map = window_side.get_keyboard_mapping(press.detail, 1).unwrap().reply().unwrap();
        let level = usize::from(u16::from(press.state) & 1);
        map.keysyms[level]
    };
    let is_press = |event: &Event| matches!(event, Event::KeyPress(_));
    for (key, code, modifiers, wanted) in [("a", "KeyA", 0, 0x61), ("A", "KeyA", 8, 0x41), ("Enter", "Enter", 0, 0xFF0D), ("ä", "Quote", 0, 0xE4)] {
        play(serde_json::json!({ "type": "key", "action": "down", "key": key, "code": code, "modifiers": modifiers }));
        let mut sym = typed(next(&window_side, is_press));
        // Shift itself is a key press too.
        if sym == 0xFFE1 {
            sym = typed(next(&window_side, is_press));
        }
        assert_eq!(sym, wanted, "{key}");
        play(serde_json::json!({ "type": "key", "action": "up", "key": key, "code": code, "modifiers": modifiers }));
    }

    play(serde_json::json!({ "type": "pointer", "action": "down", "x": 0.05, "y": 0.05, "button": "left", "modifiers": 0 }));
    let Event::ButtonPress(click) = next(&window_side, |event| matches!(event, Event::ButtonPress(_))) else { unreachable!() };
    assert_eq!((click.detail, click.event_x, click.event_y), (1, 96, 54));
    screen.release_all();

    let clipboard = Clipboard::open().unwrap();
    let before = clipboard.count();
    assert!(clipboard.set("copied €").is_some_and(|count| count > before));
    assert_eq!(Clipboard::open().unwrap().text().as_deref(), Some("copied €"));

    drop(server);
    let _ = std::fs::remove_dir_all(folder);
}
