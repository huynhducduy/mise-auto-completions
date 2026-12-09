//! The search for a project registry file stops at the home directory when the
//! working directory is inside it, and goes up to the root otherwise.

use sha2::{Digest, Sha256};
use std::{
    fs,
    os::unix::{ffi::OsStrExt, fs::PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Output},
};

const CLI: &str = env!("CARGO_BIN_EXE_mise-auto-completions");
const PROJECT_FILE: &str = ".mise-auto-completions.toml";
const CONTENT: &str =
    "schema_version = 2\n[tools]\nplanted = { zsh = [\"planted\", \"completion\", \"zsh\"] }\n";

struct Fixture {
    _dir: tempfile::TempDir,
    /// The canonical temporary directory, which contains `home`.
    root: PathBuf,
    home: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        // The working directory is reported as a physical path, so work with
        // physical paths here too (macOS: /var is a link to /private/var).
        let root = fs::canonicalize(dir.path()).unwrap();
        let home = root.join("home");
        let bin = root.join("bin");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&bin).unwrap();
        fs::write(root.join("inventory.json"), "{}").unwrap();
        let mise = bin.join("mise");
        fs::write(&mise, "#!/bin/sh\nexec /bin/cat \"$FIXTURE_INVENTORY\"\n").unwrap();
        fs::set_permissions(&mise, fs::Permissions::from_mode(0o755)).unwrap();
        Self {
            _dir: dir,
            root,
            home,
        }
    }

    fn run(&self, args: &[&str], cwd: &Path) -> Output {
        Command::new(CLI)
            .args(args)
            .current_dir(cwd)
            .env("HOME", &self.home)
            .env("XDG_DATA_HOME", self.root.join("data"))
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env("PATH", self.root.join("bin"))
            .env("FIXTURE_INVENTORY", self.root.join("inventory.json"))
            .output()
            .unwrap()
    }

    fn stdout(&self, args: &[&str], cwd: &Path) -> String {
        let output = self.run(args, cwd);
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    }

    /// Write a project file at `dir` and record the user's approval of it, so
    /// it takes effect whenever the search finds it.
    fn plant(&self, dir: &Path) -> PathBuf {
        fs::create_dir_all(dir).unwrap();
        let file = dir.join(PROJECT_FILE);
        fs::write(&file, CONTENT).unwrap();
        let store = self.root.join("state/mise-auto-completions/trusted");
        fs::create_dir_all(&store).unwrap();
        let name = format!("{:x}", Sha256::digest(file.as_os_str().as_bytes()));
        fs::write(store.join(name), format!("{:x}\n", Sha256::digest(CONTENT))).unwrap();
        file
    }

    fn registry_state(&self, cwd: &Path) -> String {
        let state = self.stdout(&["path-state"], cwd);
        state.split_whitespace().nth(1).unwrap().to_owned()
    }

    /// What `registry check` and `plan --explain` say about the registry.
    fn registry_line(&self, cwd: &Path) -> (String, String) {
        let check = self.stdout(&["registry", "check"], cwd);
        let explain = self.stdout(&["plan", "--explain", "zsh"], cwd);
        (
            check.trim().to_owned(),
            explain.lines().next().unwrap().to_owned(),
        )
    }

    fn assert_built_in(&self, cwd: &Path) {
        let (check, explain) = self.registry_line(cwd);
        assert_eq!(check, "Registry valid (built-in)");
        assert_eq!(explain, "registry: built-in");
    }

    fn assert_sees(&self, cwd: &Path, file: &Path) {
        let (check, explain) = self.registry_line(cwd);
        assert_eq!(check, format!("Registry valid ({})", file.display()));
        assert_eq!(explain, format!("registry: built-in + {}", file.display()));
    }
}

#[test]
fn a_file_above_the_home_directory_is_ignored() {
    let fixture = Fixture::new();
    let cwd = fixture.home.join("project/nested");
    fs::create_dir_all(&cwd).unwrap();
    // Approved, and in a directory that contains the home directory.
    fixture.plant(&fixture.root);
    fixture.assert_built_in(&cwd);
    fixture.assert_built_in(&fixture.home);

    let trust = fixture.run(&["trust"], &cwd);
    assert!(!trust.status.success());
    let error = String::from_utf8_lossy(&trust.stderr);
    assert!(error.contains("no .mise-auto-completions.toml"), "{error}");
}

#[test]
fn a_file_in_the_home_directory_itself_is_seen() {
    let fixture = Fixture::new();
    let cwd = fixture.home.join("project/nested");
    fs::create_dir_all(&cwd).unwrap();
    fixture.plant(&fixture.root);
    let file = fixture.plant(&fixture.home);
    fixture.assert_sees(&cwd, &file);
    fixture.assert_sees(&fixture.home, &file);
}

#[test]
fn the_nearest_file_inside_the_home_directory_wins() {
    let fixture = Fixture::new();
    let project = fixture.home.join("project");
    let cwd = project.join("nested");
    fs::create_dir_all(&cwd).unwrap();
    fixture.plant(&fixture.home);
    let file = fixture.plant(&project);
    fixture.assert_sees(&cwd, &file);
}

#[test]
fn a_directory_outside_the_home_directory_searches_up_to_the_root() {
    let fixture = Fixture::new();
    let app = fixture.root.join("srv/app");
    let cwd = app.join("src");
    fs::create_dir_all(&cwd).unwrap();
    fixture.assert_built_in(&cwd);
    let file = fixture.plant(&fixture.root.join("srv"));
    fixture.assert_sees(&cwd, &file);
    fixture.assert_sees(&app, &file);
}

#[test]
fn a_sibling_of_the_home_directory_is_not_inside_it() {
    // `home` is a prefix of `home-other` as text, but not as a path.
    let fixture = Fixture::new();
    let cwd = fixture.root.join("home-other/app");
    fs::create_dir_all(&cwd).unwrap();
    let file = fixture.plant(&fixture.root);
    fixture.assert_sees(&cwd, &file);
}

#[test]
fn a_symlinked_home_directory_still_contains_the_working_directory() {
    let fixture = Fixture::new();
    let link = fixture.root.join("home-link");
    std::os::unix::fs::symlink(&fixture.home, &link).unwrap();
    let cwd = fixture.home.join("project");
    fs::create_dir_all(&cwd).unwrap();
    fixture.plant(&fixture.root);
    let file = fixture.plant(&fixture.home);

    // HOME names the link, and the working directory is physical.
    let output = Command::new(CLI)
        .args(["registry", "check"])
        .current_dir(&cwd)
        .env("HOME", &link)
        .env("XDG_DATA_HOME", fixture.root.join("data"))
        .env("XDG_STATE_HOME", fixture.root.join("state"))
        .env("PATH", fixture.root.join("bin"))
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap().trim(),
        format!("Registry valid ({})", file.display())
    );
}

#[test]
fn the_registry_fingerprint_follows_the_walk() {
    let fixture = Fixture::new();
    let first = fixture.home.join("a");
    let second = fixture.home.join("b/c");
    fs::create_dir_all(&first).unwrap();
    fs::create_dir_all(&second).unwrap();

    // Absent candidates add nothing, wherever the directory is.
    let initial = fixture.registry_state(&first);
    assert_eq!(initial, fixture.registry_state(&second));
    assert_eq!(initial, fixture.registry_state(&fixture.home));

    // A file above the home directory is not a candidate.
    fixture.plant(&fixture.root);
    assert_eq!(initial, fixture.registry_state(&first));
    assert_eq!(initial, fixture.registry_state(&second));

    // A file inside the home directory is.
    fixture.plant(&fixture.home);
    let with_home_file = fixture.registry_state(&first);
    assert_ne!(initial, with_home_file);
    assert_eq!(with_home_file, fixture.registry_state(&second));
}
