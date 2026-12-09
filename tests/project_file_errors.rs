//! Project registry files that cannot be read are skipped on their own, and
//! `trust` refuses a file that would not load.

use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs,
    os::unix::{ffi::OsStrExt, fs::PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    time::{Duration, Instant},
};

const CLI: &str = env!("CARGO_BIN_EXE_mise-auto-completions");
const PROJECT_FILE: &str = ".mise-auto-completions.toml";
const TIME_LIMIT: Duration = Duration::from_secs(10);

fn executable(path: &Path, contents: &str) {
    fs::write(path, contents).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

/// A fake mise that prints a fixed inventory, one installed tool (`gh`, which
/// the built-in registry knows), and a project directory to run in.
struct Fixture {
    _work: tempfile::TempDir,
    root: PathBuf,
    cli: PathBuf,
    paths: std::ffi::OsString,
    inventory: PathBuf,
    project: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let work = tempfile::tempdir().unwrap();
        let root = work.path().canonicalize().unwrap();
        let bin = root.join("bin");
        fs::create_dir(&bin).unwrap();
        let cli = bin.join("mise-auto-completions");
        fs::copy(CLI, &cli).unwrap();
        executable(
            &bin.join("mise"),
            "#!/bin/sh\nexec /bin/cat \"$FIXTURE_INVENTORY\"\n",
        );
        let install = root.join("gh");
        fs::create_dir_all(install.join("bin")).unwrap();
        executable(&install.join("bin/gh"), "#!/bin/sh\nexit 1\n");
        let inventory = root.join("inventory.json");
        let installed: Value = json!({
            "gh": [{ "version": "1.0.0", "install_path": install }],
        });
        fs::write(&inventory, installed.to_string()).unwrap();
        let paths = std::env::join_paths([bin, install.join("bin")]).unwrap();
        let project = root.join("project");
        fs::create_dir(&project).unwrap();
        Self {
            _work: work,
            root,
            cli,
            paths,
            inventory,
            project,
        }
    }

    fn file(&self) -> PathBuf {
        self.project.join(PROJECT_FILE)
    }

    fn data(&self) -> PathBuf {
        self.root.join("data")
    }

    fn state(&self) -> PathBuf {
        self.root.join("state")
    }

    fn write_global(&self, content: &str) {
        let path = self.data().join("mise-auto-completions/registry.toml");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    /// Run the CLI in the project directory. Fails the test when the child
    /// runs longer than `TIME_LIMIT`.
    fn run(&self, args: &[&str]) -> Output {
        let started = Instant::now();
        let mut child = Command::new(&self.cli)
            .args(args)
            .current_dir(&self.project)
            .env("PATH", &self.paths)
            .env("HOME", self.root.join("home"))
            .env("XDG_DATA_HOME", self.data())
            .env("XDG_STATE_HOME", self.state())
            .env("FIXTURE_INVENTORY", &self.inventory)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        while child.try_wait().unwrap().is_none() {
            if started.elapsed() > TIME_LIMIT {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("`{}` did not finish within {TIME_LIMIT:?}", args.join(" "));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        child.wait_with_output().unwrap()
    }

    /// Records written by `trust`, as (file name, content).
    fn records(&self) -> Vec<(String, String)> {
        let dir = self.state().join("mise-auto-completions/trusted");
        let Ok(entries) = fs::read_dir(dir) else {
            return Vec::new();
        };
        entries
            .map(|entry| {
                let entry = entry.unwrap();
                (
                    entry.file_name().into_string().unwrap(),
                    fs::read_to_string(entry.path()).unwrap(),
                )
            })
            .collect()
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).unwrap()
}

fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// With the project file as set up by `setup`, planning still works, and
/// `registry check` succeeds and says why the file was skipped.
fn assert_skipped(setup: impl FnOnce(&Path), reason: &str) {
    let fixture = Fixture::new();
    let file = fixture.file();
    setup(&file);

    let plan = fixture.run(&["plan", "zsh"]);
    assert_eq!(plan.status.code(), Some(0), "{}", text(&plan.stderr));
    let plan = text(&plan.stdout);
    assert!(
        plan.contains("__mise_auto_completions_offer 'gh' 'gh' "),
        "{plan}"
    );

    let explain = fixture.run(&["plan", "--explain", "zsh"]);
    assert_eq!(explain.status.code(), Some(0), "{}", text(&explain.stderr));
    let explain = text(&explain.stdout);
    assert!(
        explain.contains("use gh (gh@1.0.0): generator"),
        "{explain}"
    );

    let check = fixture.run(&["registry", "check"]);
    assert_eq!(check.status.code(), Some(0), "{}", text(&check.stderr));
    let expected = format!(
        "Registry valid (built-in)\nSkipped {}: {reason}",
        file.display()
    );
    let check = text(&check.stdout);
    assert!(check.trim().starts_with(&expected), "{check}\n{expected}");
    assert_eq!(check.trim().lines().count(), 2, "{check}");
}

#[test]
fn a_directory_is_skipped() {
    assert_skipped(|file| fs::create_dir(file).unwrap(), "not a regular file");
}

#[test]
fn an_unreadable_file_is_skipped() {
    // Root reads any file, so the mode has no effect.
    if rustix::process::getuid().is_root() {
        return;
    }
    assert_skipped(
        |file| {
            fs::write(file, "schema_version = 2\n").unwrap();
            fs::set_permissions(file, fs::Permissions::from_mode(0o000)).unwrap();
        },
        "Permission denied",
    );
}

#[test]
fn a_symlink_loop_is_skipped() {
    assert_skipped(
        |file| {
            let other = file.with_file_name("loop");
            std::os::unix::fs::symlink(&other, file).unwrap();
            std::os::unix::fs::symlink(file, &other).unwrap();
        },
        "Too many levels of symbolic links",
    );
}

#[test]
fn a_dangling_symlink_is_skipped() {
    assert_skipped(
        |file| std::os::unix::fs::symlink("missing.toml", file).unwrap(),
        "dangling symbolic link",
    );
}

#[test]
fn a_symlink_to_dev_zero_is_skipped_without_reading_it() {
    assert_skipped(
        |file| std::os::unix::fs::symlink("/dev/zero", file).unwrap(),
        "not a regular file",
    );
}

#[test]
fn a_fifo_is_skipped_without_blocking() {
    assert_skipped(
        |file| {
            let status = Command::new("mkfifo").arg(file).status().unwrap();
            assert!(status.success());
        },
        "not a regular file",
    );
}

#[test]
fn a_file_over_one_mebibyte_is_skipped() {
    assert_skipped(
        |file| {
            let mut content = b"schema_version = 2\n#".to_vec();
            content.resize(1024 * 1024 + 1, b'x');
            fs::write(file, content).unwrap();
        },
        "larger than 1 MiB",
    );
}

#[test]
fn a_file_that_is_not_utf8_is_skipped() {
    assert_skipped(
        |file| fs::write(file, b"schema_version = 2\n# \xff\xfe\n").unwrap(),
        "not valid UTF-8",
    );
}

#[test]
fn a_file_of_exactly_one_mebibyte_is_read_and_awaits_trust() {
    let fixture = Fixture::new();
    let mut content = b"schema_version = 2\n#".to_vec();
    content.resize(1024 * 1024, b'x');
    fs::write(fixture.file(), content).unwrap();
    let check = fixture.run(&["registry", "check"]);
    assert_eq!(check.status.code(), Some(0), "{}", text(&check.stderr));
    assert_eq!(
        text(&check.stdout).trim(),
        format!(
            "Registry valid (built-in)\nSkipped {}: not trusted",
            fixture.file().display()
        )
    );
}

#[test]
fn an_unreadable_global_registry_stays_fatal() {
    let fixture = Fixture::new();
    let global = fixture.data().join("mise-auto-completions/registry.toml");
    fs::create_dir_all(&global).unwrap();
    let check = fixture.run(&["registry", "check"]);
    assert_eq!(check.status.code(), Some(1));
    assert!(text(&check.stderr).contains(global.to_str().unwrap()));
    let plan = fixture.run(&["plan", "zsh"]);
    assert_eq!(plan.status.code(), Some(3));
}

#[test]
fn trust_refuses_an_invalid_file_and_writes_no_record() {
    let invalid = [
        (
            "schema_version = 2\n[tools]\ngh = \"nope\"\n",
            "unknown pattern",
        ),
        ("schema_version = 3\n", "schema_version"),
        ("schema_version = 2\n[tools]\ngh = { zsh = [] }\n", "argv"),
        ("schema_version = [\n", "TOML"),
    ];
    for (content, problem) in invalid {
        let fixture = Fixture::new();
        fs::write(fixture.file(), content).unwrap();
        let output = fixture.run(&["trust"]);
        assert_eq!(output.status.code(), Some(1), "{content}");
        assert!(output.stdout.is_empty(), "{}", text(&output.stdout));
        let error = text(&output.stderr);
        assert!(error.contains(fixture.file().to_str().unwrap()), "{error}");
        assert!(error.contains(problem), "{problem}: {error}");
        assert!(fixture.records().is_empty());
        assert!(!fixture.state().exists());
    }
}

#[test]
fn trust_refuses_a_file_that_cannot_be_read_within_the_limits() {
    for (setup, reason) in [
        (
            (|file: &Path| fs::create_dir(file).unwrap()) as fn(&Path),
            "not a regular file",
        ),
        (
            |file| {
                let mut content = b"schema_version = 2\n#".to_vec();
                content.resize(1024 * 1024 + 1, b'x');
                fs::write(file, content).unwrap();
            },
            "larger than 1 MiB",
        ),
        (
            |file| fs::write(file, b"schema_version = 2\n# \xff\n").unwrap(),
            "not valid UTF-8",
        ),
        (
            |file| std::os::unix::fs::symlink("/dev/zero", file).unwrap(),
            "not a regular file",
        ),
    ] {
        let fixture = Fixture::new();
        setup(&fixture.file());
        let output = fixture.run(&["trust"]);
        assert_eq!(output.status.code(), Some(1), "{reason}");
        let error = text(&output.stderr);
        assert!(error.contains(reason), "{reason}: {error}");
        assert!(fixture.records().is_empty());
    }
}

#[test]
fn trust_records_the_digest_of_a_valid_file() {
    let fixture = Fixture::new();
    // The pattern comes from the global layer, so validation must include it.
    fixture.write_global("schema_version = 2\n[patterns]\nshared = { zsh = [\"{}\", \"x\"] }\n");
    let content = "schema_version = 2\n[tools]\ngh = \"shared\"\n";
    fs::write(fixture.file(), content).unwrap();

    let output = fixture.run(&["trust"]);
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    let digest = sha256(content.as_bytes());
    assert_eq!(
        text(&output.stdout),
        format!("Trusted {}\n", fixture.file().display())
    );
    assert_eq!(text(&output.stderr), format!("sha256 {digest}\n"));
    assert_eq!(
        fixture.records(),
        [(sha256(fixture.file().as_os_str().as_bytes()), digest)]
    );

    // The recorded file now applies.
    let explain = fixture.run(&["plan", "--explain", "zsh"]);
    let explain = text(&explain.stdout);
    assert!(
        explain.contains(&fixture.file().display().to_string()),
        "{explain}"
    );
    assert!(!explain.contains("not trusted"), "{explain}");
}

#[test]
fn trust_depends_on_the_selected_global_registry() {
    let fixture = Fixture::new();
    let content = "schema_version = 2\n[tools]\ngh = \"shared\"\n";
    fs::write(fixture.file(), content).unwrap();
    let output = fixture.run(&["trust"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(text(&output.stderr).contains("unknown pattern"));
    assert!(fixture.records().is_empty());
}

#[test]
fn untrust_revokes_the_record_and_can_be_repeated() {
    let fixture = Fixture::new();
    fs::write(fixture.file(), "schema_version = 2\n").unwrap();
    assert_eq!(fixture.run(&["trust"]).status.code(), Some(0));
    assert_eq!(fixture.records().len(), 1);
    for _ in 0..2 {
        let output = fixture.run(&["untrust"]);
        assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
        assert_eq!(
            text(&output.stdout),
            format!("Untrusted {}\n", fixture.file().display())
        );
        assert!(fixture.records().is_empty());
    }
}

#[test]
fn trust_hashes_the_bytes_it_validated() {
    // A file with CRLF line endings keeps its exact bytes in the digest.
    let fixture = Fixture::new();
    let content = "schema_version = 2\r\n[tools]\r\nusage = false\r\n";
    fs::write(fixture.file(), content).unwrap();
    let output = fixture.run(&["trust"]);
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    let (_, recorded) = fixture.records().remove(0);
    assert_eq!(recorded, sha256(content.as_bytes()));
    assert_eq!(text(&output.stderr), format!("sha256 {recorded}\n"));
}
