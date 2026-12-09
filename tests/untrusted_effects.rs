//! The notice for a skipped project registry compares the file's entries with
//! the current ones, using only the registries and mise's active tools. It
//! must not probe PATH, run `mise which` or scan install directories for names
//! that come from a file the user has not approved, and it must not make a plan
//! cost more than the one offer pass.

use serde_json::{json, Map, Value};
use std::{
    fs,
    os::unix::fs::{symlink, PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Output},
};

const CLI: &str = env!("CARGO_BIN_EXE_mise-auto-completions");
/// The text of the hook call that carries the message, in every shell.
const NOTICE: &str = "It would change completions for ";

/// The built-in `yq` entry written out for every shell.
const YQ: &str = r#"zsh = ["yq", "completion", "zsh"], bash = ["yq", "completion", "bash"], fish = ["yq", "completion", "fish"]"#;

/// Logs every call, answers `ls` with the inventory, and answers `which NAME`
/// with the tool's install. `bin-paths` lists nothing, so every shimmed name
/// costs one `which` call.
const FAKE_MISE: &str = r#"#!/bin/sh
echo "$*" >> "$FIXTURE_LOG"
case "$2" in
ls) exec /bin/cat "$FIXTURE_INVENTORY" ;;
which) echo "$FIXTURE_ROOT/installs/$3/bin/$3" ;;
esac
exit 0
"#;

struct Fixture {
    _work: tempfile::TempDir,
    root: PathBuf,
    cli: PathBuf,
    paths: std::ffi::OsString,
    inventory: PathBuf,
    project: PathBuf,
    elsewhere: PathBuf,
}

fn executable(path: &Path, contents: &str) {
    fs::write(path, contents).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

/// Tools that mise reports as active, and names that only exist as mise shims.
fn fixture(active: &[&str], shims: &[&str]) -> Fixture {
    let work = tempfile::tempdir().unwrap();
    let root = work.path().canonicalize().unwrap();
    let bin = root.join("bin");
    fs::create_dir(&bin).unwrap();
    let cli = bin.join("mise-auto-completions");
    fs::copy(CLI, &cli).unwrap();
    executable(&bin.join("mise"), FAKE_MISE);
    let mut inventory = Map::new();
    for tool in active {
        let install = root.join("installs").join(tool);
        fs::create_dir_all(install.join("bin")).unwrap();
        executable(&install.join("bin").join(tool), "#!/bin/sh\nexit 1\n");
        inventory.insert(
            (*tool).to_owned(),
            json!([{ "version": "1.0.0", "install_path": install }]),
        );
    }
    // A shim resolves to mise itself, which makes the plan ask `mise which`.
    for name in active.iter().chain(shims) {
        symlink(bin.join("mise"), bin.join(name)).unwrap();
    }
    let inventory_path = root.join("inventory.json");
    fs::write(&inventory_path, Value::Object(inventory).to_string()).unwrap();
    let project = root.join("project");
    let elsewhere = root.join("elsewhere");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&elsewhere).unwrap();
    Fixture {
        paths: std::env::join_paths([&bin]).unwrap(),
        _work: work,
        root,
        cli,
        inventory: inventory_path,
        project,
        elsewhere,
    }
}

impl Fixture {
    fn project_file(&self, content: &str) {
        fs::write(
            self.project.join(".mise-auto-completions.toml"),
            format!("schema_version = 2\n[tools]\n{content}\n"),
        )
        .unwrap();
    }

    fn run(&self, args: &[&str], dir: &Path, log: &Path) -> Output {
        let output = Command::new(&self.cli)
            .args(args)
            .current_dir(dir)
            .env("PATH", &self.paths)
            .env("HOME", self.root.join("home"))
            .env("XDG_DATA_HOME", self.root.join("data"))
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env("FIXTURE_INVENTORY", &self.inventory)
            .env("FIXTURE_ROOT", &self.root)
            .env("FIXTURE_LOG", log)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        output
    }

    fn plan(&self, shell: &str, explain: bool, dir: &Path) -> String {
        let log = self.root.join("scratch.log");
        let args: &[&str] = if explain {
            &["plan", "--explain", shell]
        } else {
            &["plan", shell]
        };
        String::from_utf8(self.run(args, dir, &log).stdout).unwrap()
    }

    /// The commands the notice names for the project file, or `None` when the
    /// file is skipped silently. Checks that the hook line and `--explain` agree.
    fn affected(&self, shell: &str) -> Option<String> {
        let explain = self.plan(shell, true, &self.project);
        let skipped = explain
            .lines()
            .find(|line| line.contains(".mise-auto-completions.toml: not trusted"))
            .unwrap_or_else(|| panic!("the file is not listed\n{explain}"));
        let names = skipped
            .split_once("; would change completions for ")
            .map(|(_, names)| names.to_owned());
        let plan = self.plan(shell, false, &self.project);
        let notice = plan.lines().find(|line| line.contains(NOTICE));
        assert_eq!(notice.is_some(), names.is_some(), "{explain}\n{plan}");
        if let (Some(notice), Some(names)) = (notice, &names) {
            assert!(notice.contains(&format!("{NOTICE}{names}.")), "{notice}");
        }
        names
    }

    /// The calls a plan made to the fake `mise`, in order.
    fn calls(&self, dir: &Path, name: &str) -> Vec<String> {
        let log = self.root.join(name);
        let output = self.run(&["plan", "zsh"], dir, &log);
        let plan = String::from_utf8(output.stdout).unwrap();
        let notice = plan.lines().any(|line| line.contains(NOTICE));
        assert_eq!(notice, dir == self.project, "{plan}");
        fs::read_to_string(log)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect()
    }
}

#[test]
fn a_file_that_adds_a_tool_with_an_active_install_is_announced() {
    let fx = fixture(&["yq", "newtool"], &[]);
    fx.project_file(r#"newtool = { zsh = ["newtool", "completion", "zsh"] }"#);
    assert_eq!(fx.affected("zsh").as_deref(), Some("newtool"));
}

#[test]
fn a_recipe_for_another_shell_does_not_matter() {
    let fx = fixture(&["yq"], &[]);
    fx.project_file(
        r#"yq = { zsh = ["yq", "completion", "zsh"], bash = ["yq", "completion", "bash", "--other"], fish = ["yq", "completion", "fish"] }"#,
    );
    assert_eq!(fx.affected("zsh"), None);
    assert_eq!(fx.affected("fish"), None);
    assert_eq!(fx.affected("bash").as_deref(), Some("yq"));
}

#[test]
fn a_changed_alias_is_announced_with_the_canonical_name() {
    let fx = fixture(&["yq"], &[]);
    fx.project_file(&format!(r#"yq = {{ {YQ}, aliases = ["yq2"] }}"#));
    assert_eq!(fx.affected("zsh").as_deref(), Some("yq, yq2"));
}

#[test]
fn a_removed_alias_is_announced_with_the_name_it_removes() {
    // The built-in `pnpm` entry has the alias `pn`.
    let fx = fixture(&["pnpm"], &[]);
    fx.project_file(r#"pnpm = { zsh = ["pnpm", "completion", "zsh"] }"#);
    assert_eq!(fx.affected("zsh").as_deref(), Some("pn, pnpm"));
}

#[test]
fn a_file_that_disables_a_tool_is_announced() {
    let fx = fixture(&["yq"], &[]);
    fx.project_file("yq = false");
    assert_eq!(fx.affected("zsh").as_deref(), Some("yq"));
}

#[test]
fn a_file_that_touches_only_tools_without_an_active_install_is_silent() {
    // mise has no active `hyperfine`, `ghost` or `zoxide`.
    let fx = fixture(&["yq"], &[]);
    fx.project_file(
        r#"hyperfine = false
ghost = { zsh = ["ghost", "completion", "zsh"] }
zoxide = { zsh = { filename = "other" } }"#,
    );
    assert_eq!(fx.affected("zsh"), None);
}

#[test]
fn a_file_with_the_effect_of_the_built_in_entry_is_silent() {
    let fx = fixture(&["yq"], &[]);
    // The same recipes, spelled out, with the canonical name given explicitly.
    fx.project_file(&format!(r#"yq = {{ {YQ}, completion_name = "yq" }}"#));
    assert_eq!(fx.affected("zsh"), None);
    assert_eq!(fx.affected("bash"), None);
    assert_eq!(fx.affected("fish"), None);
}

/// Everything the file names reaches a lookup if the notice probes it: shims
/// for the generator, the helper and the alias send a probe to `mise which`.
const EVIL: &str = r#"newtool = { zsh = ["evil-generator", "completion", "zsh"], requires = "evil-helper", aliases = ["evil-alias"], completion_name = "newtool", provided_by = "yq" }
yq = false"#;

fn evil_fixture() -> Fixture {
    let fx = fixture(
        &["yq", "newtool"],
        &["evil-generator", "evil-helper", "evil-alias"],
    );
    fx.project_file(EVIL);
    fx
}

#[test]
fn names_from_an_untrusted_file_are_never_looked_up() {
    let fx = evil_fixture();
    assert_eq!(
        fx.affected("zsh").as_deref(),
        Some("evil-alias, newtool, yq")
    );
    let calls = fx.calls(&fx.project, "with.log");
    assert!(
        calls.iter().any(|call| call == "--dry-run which yq"),
        "the shim lookup of the real pass is exercised: {calls:?}"
    );
    for call in &calls {
        assert!(!call.contains("evil"), "{call}\n{calls:?}");
        assert!(!call.contains("newtool"), "{call}\n{calls:?}");
    }
    assert_eq!(calls, fx.calls(&fx.elsewhere, "without.log"));
}

#[test]
fn a_plan_with_an_untrusted_file_makes_as_many_mise_calls_as_without_one() {
    let fx = evil_fixture();
    let with = fx.calls(&fx.project, "with.log");
    let without = fx.calls(&fx.elsewhere, "without.log");
    assert!(!without.is_empty());
    assert_eq!(with.len(), without.len(), "{with:?}\n{without:?}");
    let sorted = |calls: &[String]| {
        let mut calls = calls.to_vec();
        calls.sort();
        calls
    };
    assert_eq!(sorted(&with), sorted(&without));
    // The real pass looks `yq` up once. A second or third pass would repeat it.
    let which_yq = |calls: &[String]| {
        calls
            .iter()
            .filter(|call| *call == "--dry-run which yq")
            .count()
    };
    assert_eq!(which_yq(&with), which_yq(&without));
    assert_eq!(which_yq(&with), 1, "{with:?}");
}
