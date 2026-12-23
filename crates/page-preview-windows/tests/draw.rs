//! On a Windows computer with the WebView2 runtime (the GitHub runner). `PAGE_PREVIEW_TEST_OUTPUT` keeps the pictures.
#![cfg(windows)]
#![allow(unsafe_code)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use codebot_page_preview_windows::{Drawing, Failure, Request, capture};
use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, GetForegroundWindow, IsWindowVisible};
use windows::core::BOOL;

const HEIGHT_SCRIPT: &str = "return await new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => setTimeout(() => resolve(String(Math.ceil(document.documentElement.getBoundingClientRect().height))), 250))));";
const FRAME_SCRIPT: &str = "return await new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve(\"true\"))));";
const START_SCRIPT: &str =
    "window.__lines=[];const log=console.log;console.log=(...v)=>{window.__lines.push(v.join(' '));log(...v);};";
const CONSOLE_SCRIPT: &str = "return JSON.stringify(window.__lines || []);";

fn draw(name: &str, document: &str, width: u32, timeout: u64) -> Result<Drawing, Failure> {
    let started = Instant::now();
    let drawn = capture(Request {
        document: document.to_string(),
        width,
        initial_height: 600,
        min_height: 80,
        max_height: 2000,
        max_pixels: 4_194_304,
        timeout: Duration::from_secs(timeout),
        data_dir: std::env::temp_dir().join(format!("page-preview-test-{}", std::process::id())),
        start_script: START_SCRIPT,
        height_script: HEIGHT_SCRIPT,
        frame_script: FRAME_SCRIPT,
        console_script: CONSOLE_SCRIPT,
    });
    println!("{name}: {:?}", started.elapsed());
    if let (Ok(drawing), Ok(folder)) = (&drawn, std::env::var("PAGE_PREVIEW_TEST_OUTPUT")) {
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(std::path::Path::new(&folder).join(format!("{name}.png")), &drawing.png).unwrap();
    }
    drawn
}

/// The red, green and blue of one pixel.
fn pixel(drawing: &Drawing, x: u32, y: u32) -> [u8; 3] {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(&drawing.png));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().unwrap();
    let mut data = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut data).unwrap();
    assert_eq!((info.width, info.height), (drawing.width, drawing.height));
    let channels = info.color_type.samples();
    let at = (y as usize * info.width as usize + x as usize) * channels;
    [data[at], data[at + 1], data[at + 2]]
}

fn block(height: u32, more: &str) -> String {
    format!(
        "<!doctype html><html><head></head><body style='margin:0;background:#0000ff'>\
         <div style='width:100px;height:{height}px;background:#ff0000'></div>{more}</body></html>"
    )
}

#[test]
fn a_page_has_its_size_colours_and_console() {
    // A script draws the green block in an animation frame and writes to the console.
    let page = block(
        300,
        "<canvas id=c width=100 height=100 style='position:absolute;left:150px;top:0'></canvas><script>\
         requestAnimationFrame(()=>{const g=c.getContext('2d');g.fillStyle='#00ff00';g.fillRect(0,0,100,100);});\
         console.log('hello');alert('no dialog');window.open('https://example.com');</script>",
    );
    for name in ["small", "again"] {
        let drawing = draw(name, &page, 400, 30).expect("a picture");
        assert_eq!((drawing.width, drawing.height), (800, 600));
        assert_eq!(drawing.content_height, "300");
        assert_eq!(pixel(&drawing, 100, 100), [255, 0, 0]);
        assert_eq!(pixel(&drawing, 400, 100), [0, 255, 0]);
        assert_eq!(pixel(&drawing, 700, 500), [0, 0, 255]);
        assert_eq!(drawing.console, r#"["hello"]"#);
    }
}

#[test]
fn the_picture_of_a_large_page_stays_inside_the_limits() {
    let drawing = draw("large", &block(9000, ""), 1600, 30).expect("a picture");
    assert!(u64::from(drawing.width) * u64::from(drawing.height) <= 4_194_304, "{}x{}", drawing.width, drawing.height);
    assert_eq!(drawing.content_height, "9000");
    // 1600 by 2000 points, at more than one pixel each.
    assert!(drawing.width > 1600 && drawing.height > 2000);
    assert_eq!(pixel(&drawing, 10, drawing.height - 10), [255, 0, 0]);
    assert_eq!(pixel(&drawing, drawing.width - 10, drawing.height - 10), [0, 0, 255]);
}

#[test]
fn a_page_cannot_reach_the_app_or_leave() {
    let page = "<body style='margin:0'><script>\
        console.log(String(!!(window.__TAURI__||window.__TAURI_INTERNALS__)));\
        setTimeout(()=>{location.href='data:text/html,<body style=background:red>gone'},0);</script>\
        <div style='height:200px;background:#00ff00'></div></body>";
    let drawing = draw("leave", page, 300, 30).expect("a picture");
    assert_eq!(pixel(&drawing, 50, 50), [0, 255, 0]);
    assert_eq!(drawing.console, r#"["false"]"#);
}

#[test]
fn a_page_that_never_finishes_ends_at_the_time_limit() {
    for (name, script) in
        [("endless", "for(;;){}"), ("endless-later", "addEventListener('load',()=>setTimeout(()=>{for(;;){}},0))")]
    {
        let started = Instant::now();
        let drawn = draw(name, &format!("<body>x<script>{script}</script></body>"), 300, 8);
        assert!(matches!(drawn, Err(Failure::Timeout)), "{:?}", drawn.err());
        assert!(started.elapsed() < Duration::from_secs(15));
    }
    // The next page works.
    draw("after", &block(100, ""), 300, 30).expect("a picture after the endless pages");
}

/// The preview's browser processes that still run (their command line has the test's data folder).
fn browsers_left() -> String {
    let script = format!(
        "(Get-CimInstance Win32_Process -Filter \"name='msedgewebview2.exe'\" | Where-Object CommandLine -like '*page-preview-test-{}*' | Measure-Object).Count",
        std::process::id()
    );
    let output = std::process::Command::new("powershell").args(["-NoProfile", "-Command", &script]).output().unwrap();
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

unsafe extern "system" fn visible(window: HWND, found: LPARAM) -> BOOL {
    // SAFETY: `found` is the list of the `EnumWindows` call below, which is still running.
    unsafe {
        if IsWindowVisible(window).as_bool() {
            (*(found.0 as *mut Vec<usize>)).push(window.0 as usize);
        }
    }
    true.into()
}

/// The visible top-level windows of the computer, and the window with the focus.
fn screen() -> (Vec<usize>, usize) {
    let mut found = Vec::<usize>::new();
    // SAFETY: the callback only adds to `found`, during the call.
    unsafe {
        EnumWindows(Some(visible), LPARAM(&raw mut found as isize)).unwrap();
        (found, GetForegroundWindow().0 as usize)
    }
}

#[test]
fn nothing_shows_on_the_screen_and_no_process_stays() {
    let (before, focus) = screen();
    let done = std::sync::Arc::new(AtomicBool::new(false));
    let watch = {
        let done = done.clone();
        std::thread::spawn(move || {
            let mut seen = Vec::new();
            while !done.load(Ordering::Relaxed) {
                let (windows, foreground) = screen();
                seen.extend(windows.into_iter().filter(|window| !before.contains(window)));
                if foreground != focus {
                    seen.push(foreground);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            seen
        })
    };
    draw("screen", &block(100, "<input autofocus><script>focus()</script>"), 300, 30).expect("a picture");
    let _ = draw("stuck", "<script>for(;;){}</script>", 300, 5);
    done.store(true, Ordering::Relaxed);
    assert_eq!(watch.join().unwrap(), Vec::<usize>::new());
    std::thread::sleep(Duration::from_secs(5));
    assert_eq!(browsers_left(), "0");
}
