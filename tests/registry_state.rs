//! The registry field of `path-state` is what the shell hooks compare to avoid
//! retrying an invalid registry, so it must not depend on the directory unless
//! a project file applies there.

use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output},
};

const CLI: &str = env!("CARGO_BIN_EXE_mise-auto-completions");
const PROJECT_FILE: &str = ".mise-auto-completions.toml";

struct Fixture {
    _work: tempfile::TempDir,
    root: PathBuf,
    bin: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let work = tempfile::tempdir().unwrap();
        let root = work.path().canonicalize().unwrap();
        let bin = root.join("bin");
        fs::create_dir(&bin).unwrap();
        let mise = bin.join("mise");
        fs::write(&mise, "#!/bin/sh\necho '{}'\n").unwrap();
        fs::set_permissions(&mise, fs::Permissions::from_mode(0o755)).unwrap();
        // The binary sits beside no registry.toml of its own.
        let cli = bin.join("mise-auto-completions");
        fs::copy(CLI, &cli).unwrap();
        Self {
            _work: work,
            root,
            bin,
        }
    }

    fn command(&self, dir: &Path) -> Command {
        let mut command = Command::new(self.bin.join("mise-auto-completions"));
        command
            .current_dir(dir)
            .env("PATH", &self.bin)
            .env("HOME", self.root.join("home"))
            .env("XDG_DATA_HOME", self.root.join("data"))
            .env("XDG_STATE_HOME", self.root.join("state"));
        command
    }

    fn run(&self, args: &[&str], dir: &Path) -> Output {
        self.command(dir).args(args).output().unwrap()
    }

    fn dir(&self, relative: &str) -> PathBuf {
        let dir = self.root.join(relative);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// The `(PATH, registry)` fields of `path-state`.
    fn fields(&self, dir: &Path) -> (String, String) {
        let output = self.run(&["path-state"], dir);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let text = String::from_utf8(output.stdout).unwrap();
        let fields: Vec<_> = text.split_whitespace().collect();
        assert_eq!(fields.len(), 2, "{text:?}");
        for field in &fields {
            assert_eq!(field.len(), 16, "{text:?}");
            assert!(field.bytes().all(|b| b.is_ascii_hexdigit()), "{text:?}");
        }
        (fields[0].to_owned(), fields[1].to_owned())
    }

    fn registry_state(&self, dir: &Path) -> String {
        self.fields(dir).1
    }

    fn write_global(&self, contents: &str) {
        let path = self.root.join("data/mise-auto-completions/registry.toml");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }
}

#[test]
fn registry_state_is_the_same_in_every_directory_without_a_project_file() {
    let fixture = Fixture::new();
    let dirs = [
        fixture.dir("a"),
        fixture.dir("b"),
        fixture.dir("b/c"),
        fixture.dir("b/c/d/e"),
        PathBuf::from("/"),
    ];
    let expected = fixture.fields(&dirs[0]);
    for dir in &dirs {
        assert_eq!(fixture.fields(dir), expected, "{}", dir.display());
    }
}

#[test]
fn registry_state_is_stable_when_the_working_directory_was_deleted() {
    let fixture = Fixture::new();
    let expected = fixture.registry_state(&fixture.dir("a"));
    // Let a shell remove its own directory, then run the binary from it.
    let output = Command::new("/bin/sh")
        .args(["-c", "rmdir \"$PWD\" && exec \"$0\" path-state"])
        .arg(fixture.bin.join("mise-auto-completions"))
        .current_dir(fixture.dir("doomed"))
        .env("PATH", "/bin:/usr/bin")
        .env("HOME", fixture.root.join("home"))
        .env("XDG_DATA_HOME", fixture.root.join("data"))
        .env("XDG_STATE_HOME", fixture.root.join("state"))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout).unwrap();
    assert_eq!(text.split_whitespace().nth(1), Some(expected.as_str()));
}

#[test]
fn invalid_registry_keeps_one_state_across_directories() {
    let fixture = Fixture::new();
    fixture.write_global("this is = not [valid\n");
    let dirs = [
        fixture.dir("a"),
        fixture.dir("b"),
        fixture.dir("b/c"),
        fixture.dir("a"),
    ];
    let expected = fixture.registry_state(&dirs[0]);
    for dir in &dirs {
        let output = fixture.run(&["plan", "zsh"], dir);
        assert_eq!(output.status.code(), Some(3), "{}", dir.display());
        assert!(!output.stderr.is_empty());
        // What the hooks compare before retrying.
        assert_eq!(fixture.registry_state(dir), expected, "{}", dir.display());
    }
}

#[test]
fn project_file_changes_the_state_only_below_it() {
    let fixture = Fixture::new();
    fixture.write_global("this is = not [valid\n");
    let project = fixture.dir("b");
    let below = fixture.dir("b/c/d");
    let outside = fixture.dir("a");
    let sibling = fixture.dir("bb");
    let before = fixture.registry_state(&outside);
    assert_eq!(fixture.registry_state(&project), before);
    assert_eq!(fixture.registry_state(&below), before);

    let file = project.join(PROJECT_FILE);
    fs::write(&file, "schema_version = 2\n").unwrap();
    let with_project = fixture.registry_state(&project);
    assert_ne!(with_project, before);
    assert_eq!(fixture.registry_state(&below), with_project);
    // Neighbouring directories keep their value, including a name prefix match.
    assert_eq!(fixture.registry_state(&outside), before);
    assert_eq!(fixture.registry_state(&sibling), before);
    // The PATH field is not affected by the project file.
    assert_eq!(fixture.fields(&project).0, fixture.fields(&outside).0,);

    // A nearer file takes over below it and leaves the rest alone.
    let nearer = fixture.dir("b/c").join(PROJECT_FILE);
    fs::write(&nearer, "schema_version = 2\n# nearer\n").unwrap();
    let nearest = fixture.registry_state(&below);
    assert_ne!(nearest, with_project);
    assert_eq!(fixture.registry_state(&project), with_project);

    // Removing the files restores the original value everywhere.
    fs::remove_file(&nearer).unwrap();
    fs::remove_file(&file).unwrap();
    assert_eq!(fixture.registry_state(&below), before);
    assert_eq!(fixture.registry_state(&project), before);
}
