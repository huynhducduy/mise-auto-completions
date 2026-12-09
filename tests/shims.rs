//! `plan` on a PATH where mise shims win: shims are symlinks to the mise
//! executable, and the resolver finds the real binaries with one
//! `mise bin-paths` call instead of one `mise which` call per command.

use serde_json::json;
use std::{
    env, fs,
    os::unix::fs::{symlink, PermissionsExt},
    path::{Path, PathBuf},
    process::Command,
};

const CLI: &str = env!("CARGO_BIN_EXE_mise-auto-completions");
const LS: &str = "--dry-run ls --installed --json --current";
const BIN_PATHS: &str = "--dry-run bin-paths";

// Logs every call. `which NAME` answers with the path stored in $FIXTURE_WHICH/NAME
// and fails when there is no such file.
const STUB_MISE: &str = r#"#!/bin/sh
printf '%s\n' "$*" >> "$FIXTURE_LOG"
case "$*" in
    "--dry-run ls --installed --json --current") exec /bin/cat "$FIXTURE_INVENTORY" ;;
    "--dry-run bin-paths")
        [ -e "$FIXTURE_BIN_PATHS_FAIL" ] && exit 1
        exec /bin/cat "$FIXTURE_BIN_PATHS" ;;
    "--dry-run which "*) exec /bin/cat "$FIXTURE_WHICH/$3" ;;
esac
exit 2
"#;

fn executable(path: &Path) {
    fs::write(path, "#!/bin/sh\nexit 1\n").unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

struct Fixture {
    root: tempfile::TempDir,
    mise_dir: PathBuf,
    shims: PathBuf,
    yq_bin: PathBuf,
    pnpm_bin: PathBuf,
    /// `pn` lives in the pnpm install but outside its bin directory.
    pn: PathBuf,
}

struct Run {
    stdout: String,
    /// Arguments of each mise call, in order.
    calls: Vec<String>,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let path = root.path();
        let mise_dir = path.join("mise-bin");
        let shims = path.join("shims");
        fs::create_dir_all(&mise_dir).unwrap();
        fs::create_dir_all(&shims).unwrap();
        fs::write(mise_dir.join("mise"), STUB_MISE).unwrap();
        fs::set_permissions(mise_dir.join("mise"), fs::Permissions::from_mode(0o755)).unwrap();

        let (yq, pnpm) = (path.join("installs/yq"), path.join("installs/pnpm"));
        let (yq_bin, pnpm_bin) = (yq.join("bin"), pnpm.join("bin"));
        let libexec = pnpm.join("libexec");
        for dir in [&yq_bin, &pnpm_bin, &libexec] {
            fs::create_dir_all(dir).unwrap();
        }
        executable(&yq_bin.join("yq"));
        executable(&pnpm_bin.join("pnpm"));
        executable(&libexec.join("pn"));
        for name in ["yq", "pnpm", "pn"] {
            symlink(mise_dir.join("mise"), shims.join(name)).unwrap();
        }
        fs::write(
            path.join("inventory.json"),
            json!({
                "yq": [{ "version": "1.0", "install_path": yq }],
                "pnpm": [{ "version": "2.0", "install_path": pnpm }],
            })
            .to_string(),
        )
        .unwrap();
        fs::write(
            path.join("bin-paths"),
            format!("{}\n{}\n", yq_bin.display(), pnpm_bin.display()),
        )
        .unwrap();
        fs::create_dir(path.join("which")).unwrap();
        Self {
            pn: libexec.join("pn"),
            root,
            mise_dir,
            shims,
            yq_bin,
            pnpm_bin,
        }
    }

    /// Make `mise which NAME` print `target`.
    fn answer_which(&self, name: &str, target: &Path) {
        fs::write(
            self.root.path().join("which").join(name),
            target.display().to_string(),
        )
        .unwrap();
    }

    fn run(&self, dirs: &[&Path], args: &[&str], bin_paths_fail: bool) -> Run {
        let root = self.root.path();
        let log = root.join("calls.log");
        let _ = fs::remove_file(&log);
        let output = Command::new(CLI)
            .args(args)
            .env_clear()
            .env("PATH", env::join_paths(dirs).unwrap())
            .env("HOME", root.join("home"))
            .env("XDG_CACHE_HOME", root.join("cache"))
            .env("XDG_DATA_HOME", root.join("data"))
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("FIXTURE_LOG", &log)
            .env("FIXTURE_INVENTORY", root.join("inventory.json"))
            .env("FIXTURE_BIN_PATHS", root.join("bin-paths"))
            .env("FIXTURE_WHICH", root.join("which"))
            .env(
                "FIXTURE_BIN_PATHS_FAIL",
                if bin_paths_fail { "/" } else { "/nonexistent" },
            )
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Run {
            stdout: String::from_utf8(output.stdout).unwrap(),
            calls: fs::read_to_string(&log)
                .unwrap_or_default()
                .lines()
                .map(str::to_owned)
                .collect(),
        }
    }

    /// Shims first, then the real mise: what `mise activate --shims` produces.
    fn shim_path(&self) -> [&Path; 2] {
        [&self.shims, &self.mise_dir]
    }
}

fn which_calls(run: &Run) -> Vec<&str> {
    run.calls
        .iter()
        .filter_map(|call| call.strip_prefix("--dry-run which "))
        .collect()
}

fn count(run: &Run, call: &str) -> usize {
    run.calls.iter().filter(|c| *c == call).count()
}

#[test]
fn shims_resolve_through_one_bin_paths_call() {
    let f = Fixture::new();
    f.answer_which("pn", &f.pn);
    for args in [&["plan", "zsh"][..], &["plan", "--explain", "zsh"][..]] {
        let run = f.run(&f.shim_path(), args, false);
        let out = &run.stdout;

        // The real executables are selected, never the shims.
        // (`pn` shares the generator of `pnpm`, so its own path is not printed.)
        for real in [f.yq_bin.join("yq"), f.pnpm_bin.join("pnpm")] {
            assert!(out.contains(real.to_str().unwrap()), "{real:?} in {out}");
        }
        assert!(!out.contains(f.shims.to_str().unwrap()), "{out}");
        assert!(!out.contains("skip"), "{out}");
        for name in ["yq", "pnpm", "pn"] {
            assert!(
                out.contains(&format!("__mise_auto_completions_offer '{name}' "))
                    || out.contains(&format!("use {name} (")),
                "{name} missing from {out}"
            );
        }

        // One inventory call, one bin-paths call, and `which` only for the name
        // that no bin directory holds.
        assert_eq!(count(&run, LS), 1, "{:?}", run.calls);
        assert_eq!(count(&run, BIN_PATHS), 1, "{:?}", run.calls);
        assert_eq!(which_calls(&run), ["pn"], "{:?}", run.calls);
        assert_eq!(run.calls.len(), 3, "{:?}", run.calls);
    }
}

#[test]
fn a_shim_mise_cannot_resolve_is_skipped_after_one_which_call() {
    let f = Fixture::new();
    let run = f.run(&f.shim_path(), &["plan", "--explain", "zsh"], false);
    let shim = f.shims.join("pn");
    assert!(
        run.stdout.contains(&format!(
            "skip pn (pnpm): mise could not resolve shim {}",
            shim.display()
        )),
        "{}",
        run.stdout
    );
    assert!(run.stdout.contains("use pnpm ("), "{}", run.stdout);
    assert!(run.stdout.contains("use yq ("), "{}", run.stdout);
    assert_eq!(count(&run, BIN_PATHS), 1, "{:?}", run.calls);
    assert_eq!(which_calls(&run), ["pn"], "{:?}", run.calls);
    assert_eq!(run.calls.len(), 3, "{:?}", run.calls);
}

#[test]
fn a_failed_bin_paths_call_falls_back_to_which_per_name() {
    let f = Fixture::new();
    f.answer_which("yq", &f.yq_bin.join("yq"));
    f.answer_which("pnpm", &f.pnpm_bin.join("pnpm"));
    let run = f.run(&f.shim_path(), &["plan", "--explain", "zsh"], true);
    assert!(run.stdout.contains("use yq ("), "{}", run.stdout);
    assert!(run.stdout.contains("use pnpm ("), "{}", run.stdout);
    assert!(run.stdout.contains("skip pn (pnpm)"), "{}", run.stdout);
    assert_eq!(count(&run, BIN_PATHS), 1, "{:?}", run.calls);
    let mut which = which_calls(&run);
    which.sort_unstable();
    assert_eq!(which, ["pn", "pnpm", "yq"], "{:?}", run.calls);
}

#[test]
fn a_path_without_shims_never_asks_mise_for_bin_paths() {
    let f = Fixture::new();
    let dirs = [
        f.mise_dir.as_path(),
        f.yq_bin.as_path(),
        f.pnpm_bin.as_path(),
    ];
    let run = f.run(&dirs, &["plan", "--explain", "zsh"], false);
    assert!(run.stdout.contains("use yq ("), "{}", run.stdout);
    assert!(run.stdout.contains("use pnpm ("), "{}", run.stdout);
    assert!(
        run.stdout.contains("skip pn (pnpm): no executable on PATH"),
        "{}",
        run.stdout
    );
    assert_eq!(run.calls, [LS], "{:?}", run.calls);
}
