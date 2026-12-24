use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::{
    env,
    io::{self, ErrorKind, Read},
    process::{Command, Stdio},
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, Instant},
};
use wait_timeout::ChildExt;

pub const HOST: &str = "code.j4k.dev";

pub const FGJ_MINIMUM: &str = "v0.6.1-j4k.4";

#[derive(Debug)]
pub struct CommandFailure {
    label: String,
    pub diagnostic: String,
}

impl std::fmt::Display for CommandFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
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

fn path(name: &str) -> String {
    env::var(format!("PR_FEEDBACK_{}_PATH", name.to_ascii_uppercase()))
        .unwrap_or_else(|_| name.to_owned())
        .trim()
        .to_owned()
}

fn read_pipe(pipe: impl Read + Send + 'static) -> Receiver<io::Result<String>> {
    let (writer, reader) = mpsc::channel();
    thread::spawn(move || {
        let _ = writer.send(io::read_to_string(pipe));
    });
    reader
}

fn collect(reader: Receiver<io::Result<String>>, deadline: Instant, label: &str) -> Result<String> {
    match reader.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        Ok(data) => Ok(data?),
        Err(mpsc::RecvTimeoutError::Timeout) => bail!("{label} did not finish within 15 seconds"),
        Err(mpsc::RecvTimeoutError::Disconnected) => bail!("Could not read output from {label}"),
    }
}

fn run(name: &str, args: &[&str]) -> Result<(String, String)> {
    let binary = path(name);
    let mut command = Command::new(&binary);
    if name == "repoq" {
        command.env("REPOQ_GIT_PATH", path("git"));
    }
    let label = format!("{name} {}", args.join(" "));
    let child = command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let mut child = match child {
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
            bail!("Error: Required dependency '{name}' not found.\nLooked for: {binary}\n{remedy}");
        }
        other => other.with_context(|| format!("Could not run {label}"))?,
    };
    let deadline = Instant::now() + Duration::from_secs(15);
    let out = read_pipe(child.stdout.take().expect("stdout is piped"));
    let err = read_pipe(child.stderr.take().expect("stderr is piped"));
    let Some(status) = child.wait_timeout(deadline.saturating_duration_since(Instant::now()))?
    else {
        child.kill()?;
        child.wait()?;
        bail!("{label} did not finish within 15 seconds");
    };
    let stdout = collect(out, deadline, &label)?;
    let stderr = collect(err, deadline, &label)?;
    if !status.success() {
        let text = if stderr.trim().is_empty() && !args.starts_with(&["auth", "token"]) {
            stdout.trim()
        } else {
            stderr.trim()
        };
        if !text.is_empty() {
            return Err(CommandFailure {
                label,
                diagnostic: text.to_owned(),
            }
            .into());
        }
        if let Some(code) = status.code() {
            bail!("{label} exited {code}");
        }
        bail!("{label} exited on {status}");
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
    ensure!(
        git(&["rev-parse", "--is-inside-work-tree"]).is_ok(),
        "Error: Not a Git repository."
    );
    ensure!(
        git(&["remote", "get-url", "origin"]).is_ok(),
        "Error: Remote 'origin' not configured."
    );
    let (text, stderr) = run("repoq", &["forge", "--json"])?;
    let slug = detect(&text, &stderr)?;
    ensure!(
        git(&["config", "user.name"]).is_ok_and(|s| !s.is_empty())
            && git(&["config", "user.email"]).is_ok_and(|s| !s.is_empty()),
        "Error: Git user.name and user.email must be configured."
    );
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
        .map_err(|_| anyhow::anyhow!("repoq forge --json returned invalid JSON."))?;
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
        format!("Error: installed fgj does not print the stored login with 'fgj auth user'; install the j4k build {FGJ_MINIMUM} or newer")
    })?.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn inherited_writer_cannot_extend_the_command_deadline() {
        let (reader, _writer) = std::io::pipe().unwrap();
        let err = collect(read_pipe(reader), Instant::now(), "fixture").unwrap_err();
        assert_eq!(err.to_string(), "fixture did not finish within 15 seconds");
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
