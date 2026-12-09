use super::{
    ctx,
    registry::Generator,
    resolve::{Backoff, Selection},
    Result, Shell,
};
use rustix::process::{kill_process_group, Pid, Signal};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use signal_hook::{
    consts::{SIGHUP, SIGINT, SIGTERM},
    flag, low_level, SigId,
};
use std::{
    env, fmt, fs,
    io::{self, Read, Seek, Write},
    os::unix::{fs::MetadataExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant, SystemTime},
};

const GENERATOR_TIMEOUT: Duration = Duration::from_secs(2);
const TIMEOUT_COOLDOWN: Duration = Duration::from_secs(10);
const MAX_SCRIPT_BYTES: u64 = 16 << 20;
const CACHE_MAX_AGE: Duration = Duration::from_secs(30 * 24 * 60 * 60);
const PRUNE_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
const PRUNE_MARKER: &str = ".last-prune";
pub(crate) const ATTEMPTS_DIR: &str = "attempts";
const TOUCH_AFTER: Duration = Duration::from_secs(24 * 60 * 60);
type FileIdentity = (u64, u64, i64, i64);

#[derive(Debug)]
pub enum ScriptError {
    /// The user interrupted generation.
    Cancelled,
    /// A recent generator timeout is still suppressing new attempts.
    Cooldown,
    /// The generator did not finish within its time limit.
    TimedOut {
        secs: u64,
    },
    Other(Box<dyn std::error::Error>),
}

impl fmt::Display for ScriptError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => f.write_str("generation cancelled"),
            Self::Cooldown => f.write_str("completion generator is cooling down after a timeout"),
            Self::TimedOut { secs } => write!(f, "generator timed out after {secs} seconds"),
            Self::Other(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for ScriptError {}

impl From<io::Error> for ScriptError {
    fn from(error: io::Error) -> Self {
        Self::Other(error.into())
    }
}

impl From<env::JoinPathsError> for ScriptError {
    fn from(error: env::JoinPathsError) -> Self {
        Self::Other(error.into())
    }
}

impl From<String> for ScriptError {
    fn from(message: String) -> Self {
        Self::Other(message.into())
    }
}

impl From<&str> for ScriptError {
    fn from(message: &str) -> Self {
        Self::Other(message.into())
    }
}

impl From<Box<dyn std::error::Error>> for ScriptError {
    fn from(error: Box<dyn std::error::Error>) -> Self {
        Self::Other(error)
    }
}

struct Interrupt {
    received: Arc<AtomicBool>,
    handlers: Vec<SigId>,
}

impl Interrupt {
    fn register() -> io::Result<Self> {
        let received = Arc::new(AtomicBool::new(false));
        let mut interrupt = Self {
            received,
            handlers: Vec::new(),
        };
        // Dropping a partially built value unregisters the handlers added so far.
        for signal in [SIGINT, SIGTERM, SIGHUP] {
            let handler = flag::register(signal, Arc::clone(&interrupt.received))?;
            interrupt.handlers.push(handler);
        }
        Ok(interrupt)
    }

    fn received(&self) -> bool {
        self.received.load(Ordering::Relaxed)
    }
}

impl Drop for Interrupt {
    fn drop(&mut self) {
        for handler in self.handlers.drain(..) {
            low_level::unregister(handler);
        }
    }
}

fn identity(path: &Path) -> Result<FileIdentity> {
    let m = ctx(path.metadata(), || {
        format!("reading metadata of {}", path.display())
    })?;
    Ok((m.dev(), m.ino(), m.ctime(), m.ctime_nsec()))
}

fn stop_generator(child: &mut Child) {
    let _ = kill_process_group(Pid::from_child(child), Signal::KILL);
    // Return promptly even if a process is stuck in a kernel operation.
    let _ = child.try_wait();
}

fn too_large() -> ScriptError {
    ScriptError::Other(format!("generator output exceeds {MAX_SCRIPT_BYTES} bytes").into())
}

fn generate(
    s: &Selection,
    binary: &Path,
    generator: &Generator,
) -> std::result::Result<Vec<u8>, ScriptError> {
    // Keep runtime lookups made by the generator on the same installation.
    let path = generator
        .env
        .get("PATH")
        .map(std::ffi::OsString::from)
        .or_else(|| env::var_os("PATH"))
        .unwrap_or_default();
    let dirs = binary
        .parent()
        .into_iter()
        .chain(s.helper.as_ref().and_then(|p| p.parent()))
        .map(Path::to_owned)
        .chain(env::split_paths(&path));
    // Files let both streams drain while we wait and do not depend on a child
    // closing inherited pipe descriptors before the timeout can take effect.
    let mut stdout = tempfile::tempfile()?;
    let mut stderr = tempfile::tempfile()?;
    // Catch Ctrl-C, SIGTERM and SIGHUP before starting a generator in its own process group. The
    // terminal sends SIGINT to the helper's foreground group, not the generator.
    let interrupt = Interrupt::register()?;
    let child = Command::new(binary)
        .args(generator.args())
        .envs(&generator.env)
        .env("PATH", env::join_paths(dirs)?)
        .stdin(Stdio::null())
        .stdout(stdout.try_clone()?)
        .stderr(stderr.try_clone()?)
        .process_group(0)
        .spawn();
    let mut child = match child {
        Err(_) if interrupt.received() => return Err(ScriptError::Cancelled),
        result => result?,
    };
    let deadline = Instant::now() + GENERATOR_TIMEOUT;
    let mut backoff = Backoff::new();
    let status = loop {
        if interrupt.received() {
            stop_generator(&mut child);
            return Err(ScriptError::Cancelled);
        }
        if let Some(status) = child.try_wait()? {
            // Do not leave background processes started by the generator behind.
            let _ = kill_process_group(Pid::from_child(&child), Signal::KILL);
            break status;
        }
        if stdout.metadata()?.len() > MAX_SCRIPT_BYTES {
            stop_generator(&mut child);
            return Err(too_large());
        }
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            stop_generator(&mut child);
            if interrupt.received() {
                return Err(ScriptError::Cancelled);
            }
            return Err(ScriptError::TimedOut {
                secs: GENERATOR_TIMEOUT.as_secs(),
            });
        };
        thread::sleep(backoff.next(remaining));
    };
    if interrupt.received() {
        return Err(ScriptError::Cancelled);
    }
    if !status.success() {
        stderr.rewind()?;
        let mut bytes = Vec::new();
        stderr.take(8 * 1024).read_to_end(&mut bytes)?;
        let message = String::from_utf8_lossy(&bytes);
        let message = message.trim();
        let error = if message.is_empty() {
            format!("generator failed with {status}")
        } else {
            format!("generator failed with {status}: {message}")
        };
        return Err(error.into());
    }
    let size = stdout.metadata()?.len();
    if size > MAX_SCRIPT_BYTES {
        return Err(too_large());
    }
    stdout.rewind()?;
    let mut bytes = Vec::new();
    stdout.take(size).read_to_end(&mut bytes)?;
    Ok(bytes)
}

pub(crate) fn cache_root() -> Result<PathBuf> {
    let root = env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| env::home_dir().map(|p| p.join(".cache")))
        .ok_or("missing cache directory")?;
    Ok(root.join("mise-auto-completions/v1"))
}

fn cache_entry(s: &Selection) -> Result<(PathBuf, FileIdentity)> {
    let mut hash = Sha256::new();
    hash.update(serde_json::to_vec(s)?);
    let source = &s.source;
    let before = identity(source)?;
    hash.update(serde_json::to_vec(&before)?);
    if let Some(h) = &s.helper {
        hash.update(serde_json::to_vec(&identity(h)?)?);
    }
    let cache = cache_root()?.join(format!("{:x}", hash.finalize()));
    let filename = match s.shell {
        Shell::Zsh => format!("_{}", s.canonical),
        Shell::Bash => format!("{}.bash", s.canonical),
        Shell::Fish => format!("{}.fish", s.canonical),
    };
    Ok((cache.join(filename), before))
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let dir = path.parent().ok_or("missing cache parent directory")?;
    ctx(fs::create_dir_all(dir), || {
        format!("creating directory {}", dir.display())
    })?;
    let mut file = ctx(tempfile::NamedTempFile::new_in(dir), || {
        format!("creating temporary file in {}", dir.display())
    })?;
    ctx(file.write_all(bytes), || {
        format!("writing temporary file in {}", dir.display())
    })?;
    ctx(file.persist(path), || format!("writing {}", path.display()))?;
    Ok(())
}

fn materialize_uncached(
    s: &Selection,
    path: &Path,
    before: FileIdentity,
) -> std::result::Result<(), ScriptError> {
    let source = &s.source;
    let bytes = match &s.generator {
        Some(generator) => generate(s, source, generator)?,
        None => ctx(fs::read(source), || format!("reading {}", source.display()))?,
    };
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Err("empty completion script".into());
    }
    if identity(source)? != before {
        return Err("completion source changed during generation".into());
    }
    Ok(write_atomic(path, &bytes)?)
}

#[derive(Deserialize, Serialize)]
struct CachedFailure {
    message: String,
    timed_out: bool,
}

fn cooling_down(path: &Path) -> bool {
    let Ok(file) = fs::File::open(path) else {
        return false;
    };
    // Read the age and error kind from the same record even if another shell
    // replaces it while this request is checking the timeout.
    let age = file
        .metadata()
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|modified| modified.elapsed().ok());
    age.is_some_and(|age| age < TIMEOUT_COOLDOWN)
        && serde_json::from_reader::<_, CachedFailure>(io::BufReader::new(file))
            .is_ok_and(|failure| failure.timed_out)
}

pub fn materialize(s: &Selection) -> std::result::Result<PathBuf, ScriptError> {
    materialize_with_cooldown(s, true)
}

pub fn retry(s: &Selection) -> std::result::Result<PathBuf, ScriptError> {
    let path = materialize_with_cooldown(s, false)?;
    prune_cache(&path);
    Ok(path)
}

/// Removes cache entries and failure attempt records that have not been
/// written for `CACHE_MAX_AGE`, at most once per `PRUNE_INTERVAL`. Failures are
/// ignored: pruning must never affect a completion request.
///
/// Age is measured from an entry's creation or last write (its directory's
/// mtime, which also changes when `last-error` is written or removed), not from
/// its last use. A script that is still used after more than 30 days is simply
/// regenerated on its next request.
///
/// `script` is the path being returned to the caller; its entry is kept.
/// Refresh a cache path's mtime once it is a day old, so a frequently used
/// entry is never pruned. Errors are ignored.
pub(crate) fn touch_if_old(path: &Path) {
    let old = fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|modified| modified.elapsed().ok())
        .is_some_and(|age| age > TOUCH_AFTER);
    if old {
        if let Ok(file) = fs::File::open(path) {
            let _ = file.set_modified(SystemTime::now());
        }
    }
}

fn prune_cache(script: &Path) {
    let Some(entry) = script.parent() else {
        return;
    };
    if let Ok(root) = cache_root() {
        prune_cache_root(&root, Some(entry), SystemTime::now());
    }
}

fn prune_cache_root(root: &Path, keep: Option<&Path>, now: SystemTime) {
    let marker = root.join(PRUNE_MARKER);
    // Do the cheap check first. A marker dated in the future counts as due.
    let recent = fs::metadata(&marker)
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|modified| now.duration_since(modified).ok())
        .is_some_and(|age| age < PRUNE_INTERVAL);
    if recent {
        return;
    }
    // Claim the interval before scanning so concurrent shells skip the work.
    if fs::write(&marker, b"").is_err() {
        return;
    }
    let is_stale = |path: &Path| {
        fs::symlink_metadata(path)
            .and_then(|metadata| metadata.modified())
            .ok()
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|age| age > CACHE_MAX_AGE)
    };
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        if name == PRUNE_MARKER || keep == Some(path.as_path()) {
            continue;
        }
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if name == ATTEMPTS_DIR {
            if kind.is_dir() {
                prune_attempts(&path, &is_stale);
            }
        } else if kind.is_dir() && is_stale(&path) {
            let _ = fs::remove_dir_all(&path);
        }
    }
}

fn prune_attempts(dir: &Path, is_stale: &dyn Fn(&Path) -> bool) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if entry.file_type().is_ok_and(|kind| kind.is_file()) && is_stale(&path) {
            let _ = fs::remove_file(path);
        }
    }
}

fn materialize_with_cooldown(
    s: &Selection,
    obey_cooldown: bool,
) -> std::result::Result<PathBuf, ScriptError> {
    let (path, before) = cache_entry(s)?;
    if path.is_file() {
        // Entries in use must not look stale to `prune_cache`.
        if let Some(entry) = path.parent() {
            touch_if_old(entry);
        }
        return Ok(path);
    }
    let failure = path.with_file_name("last-error");
    if obey_cooldown && cooling_down(&failure) {
        return Err(ScriptError::Cooldown);
    }
    if let Err(error) = materialize_uncached(s, &path, before) {
        if matches!(error, ScriptError::Cancelled) {
            return Err(error);
        }
        let timed_out = matches!(error, ScriptError::TimedOut { .. });
        let record = CachedFailure {
            message: error.to_string(),
            timed_out,
        };
        if let Ok(bytes) = serde_json::to_vec(&record) {
            let _ = write_atomic(&failure, &bytes);
        }
        return Err(error);
    }
    let _ = fs::remove_file(failure);
    prune_cache(&path);
    Ok(path)
}

pub fn describe_recipe(out: &mut impl Write, s: &Selection) -> io::Result<()> {
    if let Some(generator) = &s.generator {
        writeln!(
            out,
            "Generator: \"{}\" {:?}",
            s.source.display(),
            generator.args()
        )?;
        if !generator.env.is_empty() {
            writeln!(out, "Recipe environment: {:?}", generator.env)?;
        }
    } else {
        writeln!(out, "Bundled script: {}", s.source.display())?;
    }
    Ok(())
}

pub fn diagnose(out: &mut impl Write, s: &Selection) -> Result<()> {
    describe_recipe(out, s)?;
    let (path, _) = cache_entry(s)?;
    if path.is_file() {
        writeln!(out, "Status: cached")?;
    } else {
        match fs::read_to_string(path.with_file_name("last-error")) {
            Ok(error) => {
                let message = serde_json::from_str::<CachedFailure>(&error)
                    .map_or(error, |failure| failure.message);
                writeln!(out, "Last failure: {message}")?;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                writeln!(out, "Status: no recorded attempt")?;
            }
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resolve::POLL_INTERVAL;
    use std::os::unix::fs::PermissionsExt;

    fn run_script(body: &str) -> std::result::Result<Vec<u8>, ScriptError> {
        let root = tempfile::tempdir().unwrap();
        let executable = root.path().join("generate");
        fs::write(&executable, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
        let generator = Generator {
            argv: vec!["generate".into()],
            env: Default::default(),
        };
        let selection = Selection {
            shell: Shell::Zsh,
            canonical: "generate".into(),
            root: root.path().to_owned(),
            version: "1".into(),
            source: executable.clone(),
            generator: Some(generator),
            helper: None,
        };
        generate(
            &selection,
            &executable,
            selection.generator.as_ref().unwrap(),
        )
    }

    #[test]
    fn generator_output_over_the_cap_is_rejected() {
        let body = format!("head -c {} /dev/zero", MAX_SCRIPT_BYTES + 1);
        let error = run_script(&body).unwrap_err();
        assert!(error.to_string().contains("exceeds"), "{error}");
    }

    #[test]
    fn generator_background_processes_are_killed() {
        let root = tempfile::tempdir().unwrap();
        let pid_file = root.path().join("pid");
        let body = format!(
            "sleep 30 >/dev/null 2>&1 &\necho $! > '{}'\necho ok",
            pid_file.display()
        );
        assert_eq!(run_script(&body).unwrap(), b"ok\n");
        let pid: i32 = fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let pid = Pid::from_raw(pid).unwrap();
        // The killed process is reparented and reaped asynchronously.
        let deadline = Instant::now() + Duration::from_secs(5);
        while rustix::process::test_kill_process(pid).is_ok() {
            assert!(Instant::now() < deadline, "background process survived");
            thread::sleep(POLL_INTERVAL);
        }
    }

    #[test]
    fn missing_source_error_names_the_path() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("missing-completion");
        let selection = Selection {
            shell: Shell::Bash,
            canonical: "missing".into(),
            root: root.path().to_owned(),
            version: "1".into(),
            source: source.clone(),
            generator: None,
            helper: None,
        };
        let error = cache_entry(&selection).unwrap_err().to_string();
        assert!(error.contains(&source.display().to_string()), "{error}");
        let error =
            materialize_uncached(&selection, &root.path().join("out/_missing"), (0, 0, 0, 0))
                .unwrap_err()
                .to_string();
        assert!(error.contains(&source.display().to_string()), "{error}");
    }

    fn backdate(path: &Path, age: Duration) {
        fs::File::open(path)
            .unwrap()
            .set_modified(SystemTime::now() - age)
            .unwrap();
    }

    #[test]
    fn touch_if_old_refreshes_only_day_old_entries() {
        let temp = tempfile::tempdir().unwrap();
        let day = Duration::from_secs(24 * 60 * 60);
        let old = temp.path().join("old");
        let fresh = temp.path().join("fresh");
        fs::create_dir(&old).unwrap();
        fs::create_dir(&fresh).unwrap();
        backdate(&old, 40 * day);
        backdate(&fresh, Duration::from_secs(60));
        let fresh_before = fs::metadata(&fresh).unwrap().modified().unwrap();

        touch_if_old(&old);
        touch_if_old(&fresh);

        assert!(
            fs::metadata(&old)
                .unwrap()
                .modified()
                .unwrap()
                .elapsed()
                .unwrap()
                < day
        );
        assert_eq!(
            fs::metadata(&fresh).unwrap().modified().unwrap(),
            fresh_before
        );
    }

    #[test]
    fn prune_removes_only_stale_entries_once_per_day() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("v1");
        let day = Duration::from_secs(24 * 60 * 60);
        let old = root.join("old");
        let fresh = root.join("fresh");
        let kept = root.join("kept");
        let attempts = root.join(ATTEMPTS_DIR);
        for dir in [&old, &fresh, &kept, &attempts] {
            fs::create_dir_all(dir).unwrap();
        }
        fs::write(old.join("_tool"), "x").unwrap();
        fs::write(attempts.join("old-attempt"), "x").unwrap();
        fs::write(attempts.join("new-attempt"), "x").unwrap();
        backdate(&old, 31 * day);
        backdate(&kept, 31 * day);
        backdate(&attempts.join("old-attempt"), 31 * day);
        backdate(&attempts, 31 * day);

        prune_cache_root(&root, Some(&kept), SystemTime::now());
        assert!(!old.exists());
        assert!(fresh.is_dir());
        assert!(kept.is_dir());
        assert!(attempts.is_dir());
        assert!(!attempts.join("old-attempt").exists());
        assert!(attempts.join("new-attempt").exists());
        assert!(root.join(PRUNE_MARKER).is_file());

        // A second call within a day does nothing.
        fs::create_dir(&old).unwrap();
        backdate(&old, 31 * day);
        prune_cache_root(&root, Some(&kept), SystemTime::now());
        assert!(old.is_dir());

        // Once the marker is a day old, pruning runs again and keeps the marker.
        backdate(&root.join(PRUNE_MARKER), 2 * day);
        prune_cache_root(&root, Some(&kept), SystemTime::now());
        assert!(!old.exists());
        assert!(kept.is_dir());
        assert!(root.join(PRUNE_MARKER).is_file());
    }

    #[test]
    fn generator_preserves_argument_and_environment_boundaries() {
        let root = tempfile::tempdir().unwrap();
        let executable = root.path().join("generate");
        fs::write(
            &executable,
            "#!/bin/sh\nprintf '%s\\n' \"$#\" \"$1\" \"$2\" \"$FIXTURE_SHELL\"\n",
        )
        .unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
        let selection = Selection {
            shell: Shell::Zsh,
            canonical: "generate".into(),
            root: root.path().to_owned(),
            version: "1".into(),
            source: executable.clone(),
            generator: Some(Generator {
                argv: vec![
                    "generate".into(),
                    "one argument with spaces".into(),
                    String::new(),
                ],
                env: [("FIXTURE_SHELL".into(), "ends with spaces ".into())].into(),
            }),
            helper: None,
        };
        assert_eq!(
            generate(
                &selection,
                &executable,
                selection.generator.as_ref().unwrap()
            )
            .unwrap(),
            b"2\none argument with spaces\n\nends with spaces \n"
        );
    }
}
