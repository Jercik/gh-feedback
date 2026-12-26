use anyhow::{Context, Result, anyhow, bail, ensure};
use rustix::process::{Pid, Signal, kill_process_group};
use serde_json::Value;
use std::os::unix::process::CommandExt;
use std::{
    env,
    io::{self, ErrorKind, IsTerminal, Read},
    process::{Child, Command, ExitStatus, Stdio},
    sync::mpsc::{self, Receiver},
    sync::{OnceLock, PoisonError, RwLock},
    thread,
    time::{Duration, Instant},
};
use wait_timeout::ChildExt;

pub const HOST: &str = "code.j4k.dev";

pub const FGJ_MINIMUM: &str = "v0.6.1-j4k.4";

#[derive(Debug)]
pub struct CommandFailure {
    label: String,
    status: ExitStatus,
    pub diagnostic: String,
}

impl std::fmt::Display for CommandFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.diagnostic.is_empty() {
            return match self.status.code() {
                Some(code) => write!(f, "{} exited {code}", self.label),
                None => write!(f, "{} exited on {}", self.label, self.status),
            };
        }
        write!(f, "{} failed:\n{}", self.label, self.diagnostic)
    }
}

impl std::error::Error for CommandFailure {}

pub fn valid_login(s: &str) -> bool {
    s.split(['.', '-', '_'])
        .all(|word| !word.is_empty() && word.bytes().all(|c| c.is_ascii_alphanumeric()))
}
pub fn valid_slug(s: &str) -> bool {
    s.split_once('/').is_some_and(|(owner, repo)| {
        [owner, repo].iter().all(|part| {
            !part.trim_matches('.').is_empty()
                && part
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'_'))
        })
    })
}
pub fn positive(s: &str) -> Option<u64> {
    if !s
        .as_bytes()
        .first()
        .is_some_and(|c| matches!(c, b'1'..=b'9'))
    {
        return None;
    }
    s.parse().ok().filter(|n: &u64| *n <= 9_007_199_254_740_991)
}

pub fn setting(name: &str) -> Result<Option<String>> {
    match env::var(name) {
        Ok(value) => Ok(Some(value)),
        Err(env::VarError::NotPresent) => Ok(None),
        Err(env::VarError::NotUnicode(_)) => bail!("Error: {name} is not valid UTF-8."),
    }
}

fn path(name: &str) -> Result<String> {
    let chosen = setting(&format!("PR_FEEDBACK_{}_PATH", name.to_ascii_uppercase()))?;
    Ok(chosen.unwrap_or_else(|| name.to_owned()))
}

const COMMAND_TIMEOUT: Duration = Duration::from_secs(15);

fn interval(deadline: Instant) -> Result<Duration> {
    ensure!(SHUTDOWN.get().is_none(), "Interrupted");
    Ok(deadline
        .saturating_duration_since(Instant::now())
        .min(Duration::from_millis(100)))
}

fn read_pipe(pipe: impl Read + Send + 'static) -> io::Result<Receiver<io::Result<String>>> {
    let (writer, reader) = mpsc::channel();
    thread::Builder::new().spawn(move || {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "if the caller abandons the pipe, it no longer needs the read result"
        )]
        let _ = writer.send(io::read_to_string(pipe));
    })?;
    Ok(reader)
}

fn collect(reader: Receiver<io::Result<String>>, deadline: Instant, label: &str) -> Result<String> {
    loop {
        match reader.recv_timeout(interval(deadline)?) {
            Ok(data) => return data.with_context(|| format!("Could not read output from {label}")),
            Err(mpsc::RecvTimeoutError::Timeout) if Instant::now() < deadline => continue,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                bail!(
                    "Timed out reading output from {label} within the command’s {}-second deadline",
                    COMMAND_TIMEOUT.as_secs()
                )
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                bail!("Could not read output from {label}")
            }
        }
    }
}

static SHUTDOWN: OnceLock<i32> = OnceLock::new();
static ACTIVE_CHILDREN: RwLock<()> = RwLock::new(());

pub fn interrupt(signal: i32) -> ! {
    let signal = *SHUTDOWN.get_or_init(|| signal);
    let _stopped = ACTIVE_CHILDREN
        .write()
        .unwrap_or_else(PoisonError::into_inner);
    if signal == signal_hook::consts::SIGINT && io::stderr().is_terminal() {
        crate::write_diagnostic(format_args!("\nInterrupted"));
    }
    std::process::exit(128 + signal)
}

fn with_child<T>(run: impl FnOnce() -> Result<T>) -> Result<T> {
    let result = {
        let _active = ACTIVE_CHILDREN
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        match SHUTDOWN.get() {
            Some(&signal) => Err(signal),
            None => Ok(run()),
        }
    };
    match (result, SHUTDOWN.get()) {
        (Err(signal), _) | (_, Some(&signal)) => interrupt(signal),
        (Ok(result), None) => result,
    }
}

struct HelperGroup(Child);

impl HelperGroup {
    fn spawn(command: &mut Command) -> io::Result<Self> {
        command
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map(Self)
    }

    fn finish(mut self, label: &str, deadline: Instant) -> Result<(ExitStatus, String, String)> {
        self.output(label, deadline)
            .map_err(|error| command_failure(format!("{error:#}"), self.stop()))
    }

    fn stop(&mut self) -> Result<()> {
        match kill_process_group(Pid::from_child(&self.0), Signal::KILL) {
            Ok(()) | Err(rustix::io::Errno::SRCH) => {}
            Err(error) => return Err(error).context("could not stop its process group"),
        }
        self.0.wait().context("could not wait for it")?;
        Ok(())
    }

    fn output(&mut self, label: &str, deadline: Instant) -> Result<(ExitStatus, String, String)> {
        let out = read_pipe(self.0.stdout.take().expect("stdout is piped"))
            .with_context(|| format!("Cannot start stdout reader for {label}"))?;
        let err = read_pipe(self.0.stderr.take().expect("stderr is piped"))
            .with_context(|| format!("Cannot start stderr reader for {label}"))?;
        // Keep the leader unreaped until its descendants close the pipes, so its group ID cannot be reused.
        let stdout = collect(out, deadline, label)?;
        let stderr = collect(err, deadline, label)?;
        loop {
            match self
                .0
                .wait_timeout(interval(deadline)?)
                .with_context(|| format!("Could not wait for {label}"))?
            {
                Some(status) => return Ok((status, stdout, stderr)),
                None if Instant::now() < deadline => continue,
                None => return Err(timeout(label)),
            }
        }
    }
}

fn timeout(label: &str) -> anyhow::Error {
    anyhow!(
        "{label} did not finish within {} seconds",
        COMMAND_TIMEOUT.as_secs()
    )
}

fn command_failure(reason: String, cleanup: Result<()>) -> anyhow::Error {
    match cleanup {
        Ok(()) => anyhow!(reason),
        Err(error) => {
            if SHUTDOWN.get().is_some() {
                crate::write_diagnostic(format_args!("Warning: helper cleanup failed: {error:#}"));
            }
            anyhow!("{reason}; {error:#}")
        }
    }
}

fn run(name: &str, args: &[&str]) -> Result<(String, String)> {
    let binary = path(name)?;
    let mut command = Command::new(&binary);
    if name == "repoq" {
        command.env("REPOQ_GIT_PATH", path("git")?);
    }
    let label = format!("{name} {}", args.join(" "));
    let (status, stdout, stderr) = with_child(|| {
        let group = match HelperGroup::spawn(command.args(args)) {
            Err(err) if err.kind() == ErrorKind::NotFound => {
                let remedy = match name {
                "git" => "To fix: install git, or set PR_FEEDBACK_GIT_PATH=/path/to/git".into(),
                "fgj" => {
                    format!("To fix, either:\n  1. Install the j4k fgj build {FGJ_MINIMUM} or newer\n  2. Set PR_FEEDBACK_FGJ_PATH=/path/to/fgj")
                }
                _ => {
                    "To fix, either:\n  1. Install repoq (https://code.j4k.dev/j4k-oss/repoq)\n  2. Pass both --repo and --pr to skip checkout detection\n  3. Set PR_FEEDBACK_REPOQ_PATH=/path/to/repoq".into()
                }
            };
                bail!(
                    "Error: Required dependency '{name}' not found.\nLooked for: {binary}\n{remedy}"
                );
            }
            other => other.with_context(|| format!("Could not run {label}"))?,
        };
        group.finish(&label, Instant::now() + COMMAND_TIMEOUT)
    })?;
    if !status.success() {
        let text = if stderr.trim().is_empty() && !args.starts_with(&["auth", "token"]) {
            stdout.trim()
        } else {
            stderr.trim()
        };
        return Err(CommandFailure {
            label,
            status,
            diagnostic: text.to_owned(),
        }
        .into());
    }
    Ok((stdout, stderr))
}
pub fn fgj(args: &[&str]) -> Result<String> {
    Ok(run("fgj", args)?.0)
}
fn git(args: &[&str]) -> Result<String> {
    Ok(run("git", args)?.0.trim().to_owned())
}

pub fn checkout() -> Result<String> {
    git(&["--version"])?;
    git(&["rev-parse", "--is-inside-work-tree"]).context("Cannot check the Git working tree")?;
    git(&["remote", "get-url", "origin"]).context("Cannot check the Git remote 'origin'")?;
    let (text, stderr) = run("repoq", &["forge", "--json"])?;
    let slug = detect(&text, &stderr)?;
    for key in ["user.name", "user.email"] {
        let missing = || format!("Error: Git {key} must be configured.");
        let value = git(&["config", key]).map_err(|error| {
            if error
                .downcast_ref::<CommandFailure>()
                .is_some_and(|failure| {
                    failure.status.code() == Some(1) && failure.diagnostic.is_empty()
                })
            {
                error.context(missing())
            } else {
                error.context(format!("Cannot check Git {key}"))
            }
        })?;
        ensure!(!value.is_empty(), missing());
    }
    Ok(slug)
}
pub fn branch() -> Result<String> {
    let branch = git(&["rev-parse", "--symbolic-full-name", "HEAD"])?;
    Ok(branch
        .strip_prefix("refs/heads/")
        .unwrap_or(&branch)
        .to_owned())
}
fn detect(text: &str, stderr: &str) -> Result<String> {
    let data: Value = serde_json::from_str(text)
        .map_err(|_| anyhow!("repoq forge --json returned invalid JSON."))?;
    let invalid = "repoq forge --json returned an invalid forge result.";
    let provider = data
        .get("provider")
        .and_then(Value::as_str)
        .context(invalid)?;
    let host = data.get("apiHost").context(invalid)?;
    let slug = data.get("slug").context(invalid)?;
    ensure!(
        (host.is_null() || host.is_string()) && (slug.is_null() || slug.is_string()),
        invalid
    );
    if provider != "forgejo" || host != HOST {
        let detected = host
            .as_str()
            .map_or_else(|| provider.to_owned(), |h| format!("{provider} at {h}"));
        let detail = if stderr.trim().is_empty() {
            String::new()
        } else {
            format!("\n{}", stderr.trim())
        };
        bail!(
            "Unsupported git origin: repoq detected {detected}. Expected forgejo at {HOST}.{detail}"
        );
    }
    Ok(slug
        .as_str()
        .filter(|s| valid_slug(s))
        .context("repoq forge --json returned an invalid repository slug.")?
        .to_owned())
}
pub fn viewer(host: &str) -> Result<String> {
    let name = fgj(&["auth", "user", "--hostname", host])?;
    let login = name.strip_suffix('\n').filter(|s| valid_login(s));
    Ok(login.with_context(|| {
        format!("Error: Expected one valid login line from 'fgj auth user'. Check the stored login and make sure you have the j4k fgj build {FGJ_MINIMUM} or newer.")
    })?.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn timeout_retains_the_command_and_the_cleanup_failure() {
        let error = command_failure(
            timeout("git --version").to_string(),
            Err(io::Error::other("permission denied")).context("could not stop it"),
        );
        assert_eq!(
            error.to_string(),
            "git --version did not finish within 15 seconds; could not stop it: permission denied"
        );
    }

    #[test]
    fn inherited_writer_cannot_extend_the_command_deadline() {
        let (reader, _writer) = std::io::pipe().unwrap();
        let err = collect(read_pipe(reader).unwrap(), Instant::now(), "fixture").unwrap_err();
        assert_eq!(
            err.to_string(),
            "Timed out reading output from fixture within the command’s 15-second deadline"
        );
    }

    #[test]
    fn output_timeout_stops_a_worker_after_the_leader_exits() -> Result<()> {
        use std::fs::File;
        let dir = tempfile::tempdir()?;
        assert!(
            Command::new("mkfifo")
                .current_dir(dir.path())
                .args(["hold", "running", "leader"])
                .status()?
                .success()
        );
        let _hold_open = File::options()
            .read(true)
            .write(true)
            .open(dir.path().join("hold"))?;
        let running = dir.path().join("running");
        let (ready, start) = mpsc::channel();
        let (closed, observed) = mpsc::channel();
        thread::spawn(move || {
            let mut reader = File::open(running).unwrap();
            let mut marker = [0; 6];
            reader.read_exact(&mut marker).unwrap();
            ready.send(marker).unwrap();
            closed.send(reader.read(&mut [0])).unwrap();
        });
        let group = HelperGroup::spawn(Command::new("/bin/sh").current_dir(dir.path()).args([
            "-c",
            r#"
            (read -r line <leader; exec 3<hold 4>running; echo ready >&4; read -r line <&3) &
            exec 5>leader
            exit 0"#,
        ]))?;
        let watchdog = Duration::from_secs(2);
        assert_eq!(&start.recv_timeout(watchdog)?, b"ready\n");
        let error = group.finish("fixture", Instant::now()).unwrap_err();
        assert_eq!(
            error.to_string(),
            "Timed out reading output from fixture within the command’s 15-second deadline"
        );
        assert_eq!(observed.recv_timeout(watchdog)??, 0);
        Ok(())
    }

    #[test]
    fn own_forge_only_with_the_reported_slug() {
        assert_eq!(
            detect(
                r#"{"provider":"forgejo","apiHost":"code.j4k.dev","slug":"owner/repo.git-mirror"}"#,
                ""
            )
            .unwrap(),
            "owner/repo.git-mirror"
        );
        assert_eq!(
            detect(
                r#"{"provider":"unknown","apiHost":null,"slug":null}"#,
                "no alias"
            )
            .unwrap_err()
            .to_string(),
            "Unsupported git origin: repoq detected unknown. Expected forgejo at code.j4k.dev.\nno alias"
        );
        assert!(
            detect(
                r#"{"provider":"forgejo","apiHost":"other.test","slug":"owner/repo"}"#,
                ""
            )
            .is_err()
        );
        assert!(detect(r#"{"provider":"forgejo","apiHost":"code.j4k.dev"}"#, "").is_err());
        assert!(detect("invalid", "").is_err());
        assert!(!valid_slug("owner/repo/nested"));
        assert!(!valid_slug("owner/%2e%2e"));
        assert!(!valid_slug("../repo"));
        assert!(!valid_slug("owner/."));
    }
    #[test]
    fn numbers_are_positive_safe_decimal_only() {
        assert_eq!(positive("9007199254740991"), Some(9007199254740991));
        assert_eq!(positive("9007199254740992"), None);
        assert_eq!(positive("0"), None);
        assert_eq!(positive("01"), None);
        assert_eq!(positive("+1"), None);
        assert_eq!(positive(" 1"), None);
        assert_eq!(positive("0x191"), None);
        assert_eq!(positive("4.01e2"), None);
        assert_eq!(positive("401.9"), None);
    }
    #[test]
    fn logins_are_single_ascii_names() {
        assert!(valid_login("bot-a.b_1"));
        assert!(!valid_login("a.-b"));
        assert!(!valid_login("-bad"));
        assert!(!valid_login("bad."));
        assert!(!valid_login("a\nb"));
        assert!(!valid_login("aé"));
    }
}
