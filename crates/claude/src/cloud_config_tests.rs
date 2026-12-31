use super::*;

const NEVER: Duration = Duration::from_secs(100_000);

#[derive(Clone, Copy)]
enum Arrival {
    After(Duration),
    Refused,
}

struct FakeCloud {
    files: Vec<(PathBuf, Arrival)>,
    local: Mutex<HashSet<PathBuf>>,
    fetched: Mutex<Vec<(PathBuf, Duration)>>,
    started: Instant,
}

impl FakeCloud {
    fn new(files: Vec<(PathBuf, Arrival)>) -> Arc<Self> {
        Arc::new(Self { files, local: Mutex::default(), fetched: Mutex::default(), started: Instant::now() })
    }

    fn online_only(&self, path: &Path) -> bool {
        self.files.iter().any(|(file, _)| file == path) && !self.local.lock().unwrap().contains(path)
    }
}

#[async_trait]
impl CloudFiles for FakeCloud {
    async fn missing(&self, folders: &StartFolders) -> Vec<SetupFile> {
        online_only_files(folders, &|path| self.online_only(path))
    }

    async fn still_missing(&self, files: Vec<SetupFile>) -> Vec<SetupFile> {
        files.into_iter().filter(|file| self.online_only(&file.path)).collect()
    }

    async fn fetch(&self, path: PathBuf) -> Result<(), String> {
        self.fetched.lock().unwrap().push((path.clone(), self.started.elapsed()));
        let (_, arrival) = *self.files.iter().find(|(file, _)| *file == path).unwrap();
        match arrival {
            Arrival::Refused => Err("The network is offline.".into()),
            Arrival::After(wait) => {
                tokio::time::sleep(wait).await;
                self.local.lock().unwrap().insert(path);
                Ok(())
            }
        }
    }
}

struct Project {
    _root: tempfile::TempDir,
    folders: StartFolders,
    cwd: PathBuf,
}

impl Project {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let cwd = root.path().join("parent/project");
        for (name, text) in [
            (".claude/settings.json", "{}"),
            (".claude/settings.local.json", "{}"),
            (".claude/agents/a.md", "x"),
            (".claude/agents/b.md", "x"),
            (".claude/skills/x/SKILL.md", "x"),
            (".claude/skills/x/assets/big.bin", "x"),
            (".claude/rules/r.md", "x"),
            ("CLAUDE.md", "see @docs/rules.md please"),
            ("docs/rules.md", "x"),
            ("../.claude/settings.json", "{}"),
        ] {
            let file = cwd.join(name);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, text).unwrap();
        }
        let cwd = std::fs::canonicalize(cwd).unwrap();
        let folders = StartFolders { cwd: Some(cwd.clone()), project: true, ..StartFolders::default() };
        Self { _root: root, folders, cwd }
    }

    fn need_of(&self, name: &str) -> Option<Need> {
        let path = if let Some(name) = name.strip_prefix("../") { self.cwd.parent().unwrap().join(name) } else { self.cwd.join(name) };
        online_only_files(&self.folders, &|file| file == path).first().map(|file| file.need)
    }
}

struct Outcome {
    result: Result<Vec<PathBuf>, String>,
    took: Duration,
    notices: Vec<String>,
    fetched: Vec<(PathBuf, Duration)>,
}

async fn start(project: &Project, files: &[(&str, Arrival)]) -> Outcome {
    let cloud = FakeCloud::new(files.iter().map(|(name, arrival)| (project.cwd.join(name), *arrival)).collect());
    let notices = Mutex::new(Vec::new());
    let begun = Instant::now();
    let result = prepare(&project.folders, cloud.clone(), Limits::default(), &|text| notices.lock().unwrap().push(text)).await;
    let fetched = cloud.fetched.lock().unwrap().clone();
    Outcome { result, took: begun.elapsed(), notices: notices.into_inner().unwrap(), fetched }
}

fn shown(path: &str) -> String {
    path.replace('/', std::path::MAIN_SEPARATOR_STR)
}

fn seconds(count: u64) -> Arrival {
    Arrival::After(Duration::from_secs(count))
}

#[tokio::test(start_paused = true)]
async fn a_local_project_starts_at_once() {
    let outcome = start(&Project::new(), &[]).await;
    assert_eq!(outcome.result, Ok(Vec::new()));
    assert_eq!(outcome.took, Duration::ZERO);
    assert!(outcome.notices.is_empty() && outcome.fetched.is_empty());
}

#[tokio::test(start_paused = true)]
async fn files_that_download_in_one_second_let_claude_start() {
    let outcome = start(&Project::new(), &[(".claude/settings.json", seconds(1)), (".claude/agents/a.md", seconds(1))]).await;
    assert_eq!(outcome.result, Ok(Vec::new()));
    assert!(outcome.took < Duration::from_secs(2), "{:?}", outcome.took);
    assert_eq!(outcome.notices, ["Downloading 2 setup files from the cloud. Claude starts after the download."]);
    assert!(outcome.fetched.iter().all(|(_, at)| *at == outcome.fetched[0].1), "all downloads start together");
}

#[tokio::test(start_paused = true)]
async fn needed_files_may_take_forty_seconds() {
    let outcome = start(&Project::new(), &[(".claude/settings.json", seconds(40)), (".claude/settings.local.json", seconds(40))]).await;
    assert_eq!(outcome.result, Ok(Vec::new()));
    assert!(outcome.took >= Duration::from_secs(40) && outcome.took < Duration::from_secs(41), "{:?}", outcome.took);
}

#[tokio::test(start_paused = true)]
async fn a_needed_file_that_never_comes_stops_the_start_and_is_named() {
    let outcome = start(&Project::new(), &[(".claude/settings.json", Arrival::After(NEVER))]).await;
    let text = outcome.result.unwrap_err();
    assert!(text.starts_with("Claude needs 1 setup file from the cloud") && text.ends_with(&format!("Files: {}", shown(".claude/settings.json"))), "{text}");
    assert!(!text.contains("(s)"));
    assert!(outcome.took >= Duration::from_secs(90) && outcome.took < Duration::from_secs(91), "{:?}", outcome.took);
}

#[tokio::test(start_paused = true)]
async fn offline_a_needed_file_is_tried_again_and_then_stops_the_start_early() {
    let outcome = start(&Project::new(), &[(".claude/settings.json", Arrival::Refused)]).await;
    assert!(outcome.result.is_err());
    assert_eq!(outcome.fetched.len(), FETCH_ATTEMPTS as usize);
    assert!(outcome.took < Duration::from_secs(20), "{:?}", outcome.took);
}

#[tokio::test(start_paused = true)]
async fn an_optional_file_that_never_comes_is_skipped_and_named() {
    let project = Project::new();
    let outcome = start(&project, &[(".claude/agents/a.md", Arrival::After(NEVER))]).await;
    let skipped = outcome.result.unwrap();
    assert_eq!(skipped, [project.cwd.join(".claude/agents/a.md")]);
    assert!(outcome.took >= Duration::from_secs(15) && outcome.took < Duration::from_secs(16), "{:?}", outcome.took);
    let note = skipped_text(&skipped, Some(&project.cwd));
    assert!(note.starts_with("Claude started without 1 setup file") && note.ends_with(&format!("Files: {}", shown(".claude/agents/a.md"))), "{note}");
}

#[tokio::test(start_paused = true)]
async fn one_needed_and_one_optional_file() {
    let project = Project::new();
    let late = start(&project, &[(".claude/settings.json", seconds(40)), (".claude/agents/a.md", Arrival::After(NEVER))]).await;
    assert_eq!(late.result.unwrap(), [project.cwd.join(".claude/agents/a.md")]);
    assert!(late.took < Duration::from_secs(41), "{:?}", late.took);

    let refused = start(&project, &[(".claude/settings.json", Arrival::After(NEVER)), (".claude/agents/a.md", seconds(1))]).await;
    let text = refused.result.unwrap_err();
    assert!(text.contains("settings.json") && !text.contains("a.md"), "{text}");
}

#[tokio::test(start_paused = true)]
async fn an_online_only_folder_is_opened_and_then_its_files_are_found() {
    let project = Project::new();
    let outcome = start(&project, &[(".claude", seconds(2)), (".claude/settings.json", seconds(3))]).await;
    assert_eq!(outcome.result, Ok(Vec::new()));
    let names: Vec<_> = outcome.fetched.iter().map(|(path, _)| path.strip_prefix(&project.cwd).unwrap().to_owned()).collect();
    assert_eq!(names, [PathBuf::from(".claude"), PathBuf::from(".claude/settings.json")]);
}

#[test]
fn settings_and_instructions_are_needed_and_the_rest_is_not() {
    let mut project = Project::new();
    for name in [".claude/settings.json", ".claude/settings.local.json", "CLAUDE.md", "docs/rules.md", ".claude/rules/r.md"] {
        assert_eq!(project.need_of(name), Some(Need::Required), "{name}");
    }
    for name in [".claude/agents/a.md", ".claude/skills/x/SKILL.md", ".mcp.json", "../.claude/settings.json"] {
        assert_eq!(project.need_of(name), Some(Need::Optional), "{name}");
    }
    assert_eq!(project.need_of(".claude/skills/x/assets/big.bin"), None);
    project.folders.excluded = vec![project.cwd.join("CLAUDE.md")];
    assert_eq!(project.need_of("CLAUDE.md"), None);
    project.folders.all_required = true;
    assert_eq!(project.need_of(".claude/agents/a.md"), Some(Need::Required));
    project.folders.project = false;
    assert_eq!(project.need_of(".claude/settings.json"), None);
}

#[test]
fn a_large_unrelated_folder_does_not_hide_a_setup_file() {
    let project = Project::new();
    let other = project.cwd.join(".claude/projects");
    std::fs::create_dir_all(&other).unwrap();
    for index in 0..4000 {
        std::fs::write(other.join(format!("t{index}.jsonl")), "x").unwrap();
    }
    assert_eq!(project.need_of(".claude/agents/a.md"), Some(Need::Optional));
}

#[test]
fn long_lists_name_three_files() {
    let files: Vec<PathBuf> = (0..5).map(|index| PathBuf::from(format!("/p/f{index}"))).collect();
    assert_eq!(names_text(&files, Some(Path::new("/p"))), "f0, f1, f2, 2 more");
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn the_system_reads_a_local_file_and_reports_a_missing_one() {
    let project = Project::new();
    assert_eq!(SystemCloud.missing(&project.folders).await, []);
    assert_eq!(SystemCloud.fetch(project.cwd.join("CLAUDE.md")).await, Ok(()));
    assert!(SystemCloud.fetch(project.cwd.join("gone.md")).await.is_err());
    std::os::unix::fs::symlink(project.cwd.join("gone.md"), project.cwd.join(".claude/agents/broken.md")).unwrap();
    assert_eq!(SystemCloud.missing(&project.folders).await, []);
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn a_process_without_cloud_downloads_gets_the_system_policy() {
    use tokio::io::AsyncReadExt;
    let script = r#"my $p = pack("iii", 0, 3, 0); syscall(322, 1, $p); print((unpack("iii", $p))[2]);"#;
    let inherited = std::process::Command::new("/usr/bin/perl").args(["-e", script]).output().unwrap();
    let inherited = String::from_utf8(inherited.stdout).unwrap();
    for (refuse, expected) in [(true, "1"), (false, inherited.as_str())] {
        let command = crate::launch::ProcessCommand {
            command: "/usr/bin/perl".into(),
            args: vec!["-e".into(), script.into()],
            cwd: None,
            env: vec![],
            windows_verbatim: false,
            own_group: true,
            tree_kill: false,
            refuse_cloud_downloads: refuse,
        };
        let mut spawned = crate::process::spawn(&command, true).unwrap();
        let mut policy = String::new();
        spawned.stdout.read_to_string(&mut policy).await.unwrap();
        assert_eq!(policy, expected, "refuse {refuse}");
    }
}
