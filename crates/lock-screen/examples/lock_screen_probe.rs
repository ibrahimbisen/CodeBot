#[cfg(windows)]
fn main() -> std::process::ExitCode {
    probe::main()
}

#[cfg(not(windows))]
fn main() {}

#[cfg(windows)]
mod probe {
    use std::io::{Read, Write};
    use std::os::windows::fs::OpenOptionsExt;
    use std::path::{Path, PathBuf};
    use std::process::ExitCode;
    use std::sync::Arc;
    use std::sync::mpsc::{Receiver, channel};
    use std::time::{Duration, Instant};

    use codebot_lock_screen::protocol::Answer;
    use codebot_lock_screen::rules::PIPE_NAME;
    use codebot_lock_screen::release::listed_hash;
    use codebot_lock_screen::{Failure, Link, change, state, wake};
    use codebot_screen_windows::{Desktop, desktop_state, input_desktop_name, make_dpi_aware};
    use serde_json::json;

    const PIPE_ACCESS: u32 = 0x12_008B;

    fn report(text: &str) {
        println!("REPORT {text}");
    }

    fn until(what: &str, seconds: u64, mut reached: impl FnMut() -> bool) -> bool {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(seconds) {
            if reached() {
                report(&format!("{what}: yes after {} ms", start.elapsed().as_millis()));
                return true;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        report(&format!("{what}: no after {seconds} s, desktop {:?} {:?}", desktop_state(), input_desktop_name()));
        false
    }

    struct Watch {
        link: Arc<Link>,
        answers: Receiver<Answer>,
        folder: PathBuf,
        pictures: usize,
    }

    impl Watch {
        fn start(folder: &Path) -> Result<Self, Failure> {
            let asked = Instant::now();
            let link = Arc::new(Link::open()?);
            report(&format!("the service answered after {} ms", asked.elapsed().as_millis()));
            link.watch(1, 1_600)?;
            let (to, answers) = channel();
            let reading = Arc::clone(&link);
            std::thread::spawn(move || {
                while let Ok(answer) = reading.next() {
                    if matches!(answer, Answer::Picture { .. }) {
                        let _ = reading.seen();
                    }
                    if to.send(answer).is_err() {
                        break;
                    }
                }
            });
            Ok(Self { link, answers, folder: folder.to_path_buf(), pictures: 0 })
        }

        fn look(&mut self, name: &str, time: Duration) -> Vec<&'static str> {
            let start = Instant::now();
            let mut seen = Vec::new();
            let mut last = None;
            let mut count = 0;
            while let Some(left) = time.checked_sub(start.elapsed()) {
                match self.answers.recv_timeout(left) {
                    Ok(Answer::Picture { width, height, jpeg }) => {
                        if count == 0 {
                            report(&format!("{name}: first picture after {} ms", start.elapsed().as_millis()));
                        }
                        count += 1;
                        last = Some((width, height, jpeg));
                    }
                    Ok(Answer::Gone) => seen.push("gone"),
                    Ok(Answer::Stop) => seen.push("stop"),
                    Ok(Answer::Refused(_)) => seen.push("refused"),
                    Ok(Answer::Ready(_)) => {}
                    Err(_) => break,
                }
            }
            self.pictures += count;
            if let Some((width, height, jpeg)) = last {
                report(&format!("{name}: {count} pictures, last {width}x{height} with {} bytes", jpeg.len()));
                seen.push("picture");
                let _ = std::fs::write(self.folder.join(format!("{name}.jpg")), jpeg);
            }
            report(&format!("{name}: {seen:?}"));
            seen
        }

        fn key(&self, key: &str, code: &str) {
            for action in ["down", "up"] {
                let _ = self.link.input(&json!({ "type": "key", "action": action, "key": key, "code": code, "modifiers": 0 }));
                std::thread::sleep(Duration::from_millis(30));
            }
        }

        fn click(&self, x: f64, y: f64) {
            for action in ["move", "down", "up"] {
                let _ = self.link.input(&json!({ "type": "pointer", "action": action, "x": x, "y": y, "button": "left", "modifiers": 0 }));
                std::thread::sleep(Duration::from_millis(60));
            }
        }
    }

    fn session(folder: &Path) -> Result<bool, Failure> {
        let mut good = true;
        {
            let mut watch = Watch::start(folder)?;
            good &= watch.look("normal-desktop", Duration::from_secs(4)) == ["gone"];
            report("ctrl+alt+del from the normal desktop");
            watch.link.secure_attention()?;
            good &= until("ctrl+alt+del shows the secure desktop", 10, || desktop_state() != Desktop::Normal);
            watch.link.watch(1, 1_600)?;
            good &= watch.look("ctrl-alt-del", Duration::from_secs(4)).contains(&"picture");
            watch.key("Escape", "Escape");
            good &= until("escape brings the normal desktop back", 10, || desktop_state() == Desktop::Normal);
            good &= watch.look("after-escape", Duration::from_secs(2)).contains(&"gone");
            watch.link.close();
        }
        let locked = std::process::Command::new("rundll32.exe").args(["user32.dll,LockWorkStation"]).status();
        report(&format!("lock command: {locked:?}"));
        good &= until("the PC is locked", 15, || desktop_state() == Desktop::Locked);
        {
            let mut watch = Watch::start(folder)?;
            good &= watch.look("locked", Duration::from_secs(4)).contains(&"picture");
            watch.click(0.5, 0.01);
            let after = watch.look("sign-clicked", Duration::from_secs(2));
            good &= after.contains(&"stop");
            watch.link.secure_attention()?;
            std::thread::sleep(Duration::from_secs(1));
            watch.link.watch(1, 1_600)?;
            watch.look("password-field", Duration::from_secs(5));
            let password = std::env::var("PROBE_PASSWORD").unwrap_or_default();
            watch.link.input(&json!({ "type": "text", "text": password }))?;
            watch.look("password-typed", Duration::from_secs(2));
            watch.key("Enter", "Enter");
            good &= until("the typed password unlocks the PC", 20, || desktop_state() == Desktop::Normal);
            good &= watch.look("after-unlock", Duration::from_secs(2)).contains(&"gone");
            watch.link.close();
        }
        Ok(good)
    }

    fn admin_prompt(answer: &str, folder: &Path) -> Result<bool, Failure> {
        if !until("an admin prompt is on the secure desktop", 30, || desktop_state() == Desktop::Secure) {
            return Ok(false);
        }
        let mut watch = Watch::start(folder)?;
        let seen = watch.look(&format!("admin-prompt-{answer}"), Duration::from_secs(4)).contains(&"picture");
        if answer == "yes" {
            for (action, key, code, modifiers) in [("down", "Alt", "AltLeft", 1), ("down", "y", "KeyY", 1)] {
                watch.link.input(&json!({ "type": "key", "action": action, "key": key, "code": code, "modifiers": modifiers }))?;
                std::thread::sleep(Duration::from_millis(50));
            }
        } else {
            watch.key("Escape", "Escape");
        }
        let closed = until("the answer closes the admin prompt", 15, || desktop_state() == Desktop::Normal);
        let gone = watch.look("after-prompt", Duration::from_secs(2)).contains(&"gone");
        watch.link.close();
        let held = || (8..=254).filter(|code| codebot_screen_windows::key_held(*code)).count();
        report(&format!("keys that stay down after the prompt: {}", held()));
        codebot_screen_windows::lift_held_keys();
        std::thread::sleep(Duration::from_millis(100));
        report(&format!("keys that stay down after the release: {}", held()));
        Ok(seen && closed && gone && held() == 0)
    }

    fn broken_messages() -> bool {
        let start = Instant::now();
        let _ = Link::open().map(|link| link.close());
        let attempts: [&[u8]; 5] = [b"\x09\x00\x00\x00\x00", b"\x01\xFF\xFF\xFF\xFF", b"\x02\x04\x00\x00\x00\x01\x00\x40\x06", b"\x03\x02\x00\x00\x00{}", b"GET / HTTP/1.1\r\n\r\n"];
        let mut good = true;
        for (number, attempt) in attempts.iter().enumerate() {
            let opened = (0..40).find_map(|_| {
                std::thread::sleep(Duration::from_millis(100));
                std::fs::OpenOptions::new().access_mode(PIPE_ACCESS).open(PIPE_NAME).ok()
            });
            let Some(mut pipe) = opened else {
                report(&format!("broken message {number}: the pipe did not open"));
                return false;
            };
            let _ = pipe.write_all(attempt);
            let mut answer = Vec::new();
            let _ = pipe.read_to_end(&mut answer);
            report(&format!("broken message {number}: answer {answer:?}"));
            good &= !answer.starts_with(&[101]);
        }
        report(&format!("broken messages took {} ms", start.elapsed().as_millis()));
        good && Link::open().map(|link| link.close()).is_ok()
    }

    pub fn main() -> ExitCode {
        make_dpi_aware();
        let words: Vec<String> = std::env::args().skip(1).collect();
        let words: Vec<&str> = words.iter().map(String::as_str).collect();
        let good = match words.as_slice() {
            ["state", wanted] => {
                let now = format!("{:?}", state());
                report(&format!("state {now}"));
                now == *wanted
            }
            ["turn", wanted] => {
                let changed = change(*wanted == "on");
                report(&format!("turn {wanted}: {changed:?}"));
                changed.is_ok()
            }
            ["open", wanted] => {
                let opened = Link::open().map(|link| link.close());
                report(&format!("open: {opened:?}"));
                format!("{opened:?}").contains(wanted)
            }
            ["later", seconds, wanted] => {
                std::thread::sleep(Duration::from_secs(seconds.parse().unwrap_or(5)));
                let opened = Link::open().map(|link| link.close());
                report(&format!("open after the wait: {opened:?}"));
                format!("{opened:?}").contains(wanted)
            }
            ["wake"] => wake(),
            ["listed", file] => std::fs::read(file).map(|bytes| println!("{}", listed_hash(bytes))).is_ok(),
            ["broken"] => broken_messages(),
            ["session", folder] => {
                let done = session(Path::new(folder));
                report(&format!("session: {done:?}"));
                done == Ok(true)
            }
            ["prompt", answer, folder] => {
                let done = admin_prompt(answer, Path::new(folder));
                report(&format!("prompt: {done:?}"));
                done == Ok(true)
            }
            _ => false,
        };
        if good { ExitCode::SUCCESS } else { ExitCode::from(1) }
    }
}
