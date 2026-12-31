use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Stdio};

pub fn write(path: &Path, content: impl AsRef<[u8]>) {
    let mut shell = Command::new("/bin/sh")
        .args(["-c", "cat > \"$0\" && chmod 755 \"$0\""])
        .arg(path)
        .stdin(Stdio::piped())
        .spawn()
        .expect("a shell");
    shell.stdin.take().expect("its input").write_all(content.as_ref()).expect("the program");
    assert!(shell.wait().expect("the end of the shell").success(), "{} was not written", path.display());
}
