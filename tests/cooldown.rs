use serde_json::json;
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output},
    time::SystemTime,
};

const CLI: &str = env!("CARGO_BIN_EXE_mise-auto-completions");

fn executable(path: &Path, contents: &str) {
    fs::write(path, contents).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

struct Fixture {
    root: tempfile::TempDir,
    generator: PathBuf,
    selection: String,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let bin = root.path().join("bin");
        fs::create_dir(&bin).unwrap();
        executable(
            &bin.join("mise"),
            "#!/bin/sh\nexec /bin/cat \"$FIXTURE_INVENTORY\"\n",
        );
        let generator = bin.join("pnpm");
        executable(
            &generator,
            r#"#!/bin/sh
printf '%s\n' "$FIXTURE_MODE" >> "$FIXTURE_CALLS"
case "$FIXTURE_MODE" in
    timeout) exec /bin/sleep 30 ;;
    error) printf 'fixture failure\n' >&2; exit 9 ;;
    *) printf '# completion available\n' ;;
esac
"#,
        );
        fs::write(
            root.path().join("inventory.json"),
            json!({"pnpm": [{"version": "1.0.0", "install_path": root.path()}]}).to_string(),
        )
        .unwrap();
        let selection = json!({
            "shell": "zsh",
            "canonical": "pnpm",
            "root": root.path(),
            "version": "1.0.0",
            "source": generator,
            "generator": {"argv": ["pnpm", "completion", "zsh"], "env": {}},
            "helper": null,
        });
        Self {
            root,
            generator,
            selection: selection.to_string(),
        }
    }

    fn run(&self, args: &[&str], mode: &str) -> Output {
        let root = self.root.path();
        Command::new(CLI)
            .args(args)
            .current_dir(root)
            .env("PATH", root.join("bin"))
            .env("XDG_CACHE_HOME", root.join("cache"))
            .env("XDG_DATA_HOME", root.join("data"))
            .env("FIXTURE_INVENTORY", root.join("inventory.json"))
            .env("FIXTURE_CALLS", root.join("calls"))
            .env("FIXTURE_MODE", mode)
            .output()
            .unwrap()
    }

    fn script(&self, mode: &str) -> Output {
        self.run(
            &[
                "script",
                "pnpm",
                self.generator.to_str().unwrap(),
                &self.selection,
            ],
            mode,
        )
    }

    fn calls(&self) -> String {
        fs::read_to_string(self.root.path().join("calls")).unwrap()
    }

    fn failure_file(&self) -> PathBuf {
        fs::read_dir(self.root.path().join("cache/mise-auto-completions/v1"))
            .unwrap()
            .map(|entry| entry.unwrap().path().join("last-error"))
            .find(|path| path.is_file())
            .unwrap()
    }
}

fn require_timeout(output: Output) {
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("generator timed out"));
}

#[test]
fn timeout_skips_generation_until_an_explicit_retry() {
    let fixture = Fixture::new();
    require_timeout(fixture.script("timeout"));
    let failure = fixture.failure_file();
    let recorded_error = fs::read(&failure).unwrap();

    for _ in 0..2 {
        let skipped = fixture.script("success");
        assert!(!skipped.status.success());
        assert!(
            skipped.stdout.is_empty(),
            "cooldown should not queue a notice"
        );
    }
    assert_eq!(fixture.calls(), "timeout\n");
    assert_eq!(fs::read(&failure).unwrap(), recorded_error);
    let diagnostic = fixture.run(&["diagnose", "zsh", "pnpm"], "success");
    assert!(diagnostic.status.success());
    assert!(
        String::from_utf8_lossy(&diagnostic.stdout).contains("Last failure: generator timed out")
    );

    let forced = fixture.run(&["retry", "zsh", "pnpm"], "error");
    assert!(!forced.status.success());
    assert!(String::from_utf8_lossy(&forced.stderr).contains("fixture failure"));
    assert!(!fixture.script("error").status.success());
    assert_eq!(fixture.calls(), "timeout\nerror\nerror\n");

    let forced = fixture.run(&["retry", "zsh", "pnpm"], "success");
    assert!(forced.status.success(), "{:?}", forced);
    assert!(!failure.exists());
    assert!(fixture.script("timeout").status.success());
    assert_eq!(fixture.calls(), "timeout\nerror\nerror\nsuccess\n");
}

#[test]
fn timeout_cooldown_expires() {
    let fixture = Fixture::new();
    require_timeout(fixture.script("timeout"));
    fs::OpenOptions::new()
        .write(true)
        .open(fixture.failure_file())
        .unwrap()
        .set_modified(SystemTime::UNIX_EPOCH)
        .unwrap();
    assert!(fixture.script("success").status.success());
    assert_eq!(fixture.calls(), "timeout\nsuccess\n");
}

#[test]
fn replacing_the_generator_bypasses_its_cooldown() {
    let fixture = Fixture::new();
    require_timeout(fixture.script("timeout"));
    let replacement = fixture.generator.with_extension("replacement");
    executable(&replacement, "#!/bin/sh\nprintf '# new completion\\n'\n");
    fs::rename(replacement, &fixture.generator).unwrap();

    let generated = fixture.script("timeout");
    assert!(generated.status.success(), "{:?}", generated);
    let emitted = String::from_utf8(generated.stdout).unwrap();
    let path = emitted.lines().next().unwrap();
    assert_eq!(fs::read_to_string(path).unwrap(), "# new completion\n");
}
