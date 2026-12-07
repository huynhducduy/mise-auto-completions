use super::{registry::Generator, resolve::Selection, Result, Shell};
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
    time::{Duration, Instant},
};

const GENERATOR_TIMEOUT: Duration = Duration::from_secs(2);
const TIMEOUT_COOLDOWN: Duration = Duration::from_secs(10);
const POLL_INTERVAL: Duration = Duration::from_millis(10);
const MAX_SCRIPT_BYTES: u64 = 16 << 20;
type FileIdentity = (u64, u64, i64, i64);

#[derive(Debug)]
pub struct GenerationCancelled;

impl fmt::Display for GenerationCancelled {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("generation cancelled")
    }
}

impl std::error::Error for GenerationCancelled {}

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
    let m = path.metadata()?;
    Ok((m.dev(), m.ino(), m.ctime(), m.ctime_nsec()))
}

fn stop_generator(child: &mut Child) {
    let _ = kill_process_group(Pid::from_child(child), Signal::KILL);
    // Return promptly even if a process is stuck in a kernel operation.
    let _ = child.try_wait();
}

fn too_large() -> Box<dyn std::error::Error> {
    format!("generator output exceeds {MAX_SCRIPT_BYTES} bytes").into()
}

fn generate(s: &Selection, binary: &Path, generator: &Generator) -> Result<Vec<u8>> {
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
        .args(generator.argv.iter().skip(1))
        .envs(&generator.env)
        .env("PATH", env::join_paths(dirs)?)
        .stdin(Stdio::null())
        .stdout(stdout.try_clone()?)
        .stderr(stderr.try_clone()?)
        .process_group(0)
        .spawn();
    let mut child = match child {
        Err(_) if interrupt.received() => return Err(GenerationCancelled.into()),
        result => result?,
    };
    let deadline = Instant::now() + GENERATOR_TIMEOUT;
    let status = loop {
        if interrupt.received() {
            stop_generator(&mut child);
            return Err(GenerationCancelled.into());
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
                return Err(GenerationCancelled.into());
            }
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!(
                    "generator timed out after {} seconds",
                    GENERATOR_TIMEOUT.as_secs()
                ),
            )
            .into());
        };
        thread::sleep(remaining.min(POLL_INTERVAL));
    };
    if interrupt.received() {
        return Err(GenerationCancelled.into());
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
        .or_else(|| dirs::home_dir().map(|p| p.join(".cache")))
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
        hash.update(serde_json::to_vec(&identity(h)?)?)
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
    fs::create_dir_all(dir)?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(bytes)?;
    file.persist(path)?;
    Ok(())
}

fn materialize_uncached(s: &Selection, path: &Path, before: FileIdentity) -> Result<()> {
    let source = &s.source;
    let bytes = match &s.generator {
        Some(generator) => generate(s, source, generator)?,
        None => fs::read(source)?,
    };
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Err("empty completion script".into());
    }
    if identity(source)? != before {
        return Err("completion source changed during generation".into());
    }
    write_atomic(path, &bytes)
}

#[derive(Debug)]
pub struct Cooldown;

impl fmt::Display for Cooldown {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("completion generator is cooling down after a timeout")
    }
}

impl std::error::Error for Cooldown {}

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

pub fn materialize(s: &Selection) -> Result<PathBuf> {
    materialize_with_cooldown(s, true)
}

pub fn retry(s: &Selection) -> Result<PathBuf> {
    materialize_with_cooldown(s, false)
}

fn materialize_with_cooldown(s: &Selection, obey_cooldown: bool) -> Result<PathBuf> {
    let (path, before) = cache_entry(s)?;
    if path.is_file() {
        return Ok(path);
    }
    let failure = path.with_file_name("last-error");
    if obey_cooldown && cooling_down(&failure) {
        return Err(Cooldown.into());
    }
    if let Err(error) = materialize_uncached(s, &path, before) {
        if error.is::<GenerationCancelled>() {
            return Err(error);
        }
        let timed_out = s.generator.is_some()
            && error
                .downcast_ref::<io::Error>()
                .is_some_and(|error| error.kind() == io::ErrorKind::TimedOut);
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
    Ok(path)
}

pub fn describe_recipe(s: &Selection) {
    if let Some(generator) = &s.generator {
        println!("Generator: {:?} {:?}", s.source, &generator.argv[1..]);
        if !generator.env.is_empty() {
            println!("Recipe environment: {:?}", generator.env);
        }
    } else {
        println!("Bundled script: {}", s.source.display());
    }
}

pub fn diagnose(s: &Selection) -> Result<()> {
    describe_recipe(s);
    let (path, _) = cache_entry(s)?;
    if path.is_file() {
        println!("Status: cached");
    } else {
        match fs::read_to_string(path.with_file_name("last-error")) {
            Ok(error) => {
                let message = serde_json::from_str::<CachedFailure>(&error)
                    .map_or(error, |failure| failure.message);
                println!("Last failure: {message}");
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                println!("Status: no recorded attempt");
            }
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn run_script(body: &str) -> Result<Vec<u8>> {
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
                    "".into(),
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
