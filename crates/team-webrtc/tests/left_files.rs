use codebot_team_webrtc::files::remove_left_files;

#[test]
fn the_files_that_a_crash_left_go_at_the_next_start() {
    let folder = std::env::temp_dir().join(format!("codebot-left-files-{}", std::process::id()));
    let peer = folder.join("peer");
    std::fs::create_dir_all(&peer).unwrap();
    let [part, outgoing, other] = [peer.join("one.part"), folder.join("two.outgoing"), peer.join("three.log")];
    for file in [&part, &outgoing, &other] {
        std::fs::write(file, "text").unwrap();
    }
    remove_left_files(&folder);
    let left = [part.exists(), outgoing.exists(), other.exists()];
    std::fs::remove_dir_all(&folder).unwrap();
    assert_eq!(left, [false, false, true]);
    remove_left_files(&folder);
}
