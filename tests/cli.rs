use anyhow::{Result, bail};
use nix::errno::Errno;
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use nix::pty::{Winsize, openpty};
use rustix::io::{FdFlags, fcntl_setfd};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::fd::AsFd;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use wait_timeout::ChildExt;

const TARGET: [&str; 4] = ["--repo", "owner/repo", "--pr", "7"];

struct Cli(TempDir);

impl Cli {
    fn new() -> Result<Self> {
        Ok(Self(tempfile::tempdir()?))
    }

    fn stub(&self, name: &str, body: &str) -> Result<()> {
        let runner = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/run-stub.sh");
        fs::write(self.0.path().join(format!("{name}.sh")), body)?;
        symlink(runner, self.0.path().join(name))?;
        Ok(())
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_pr-feedback"));
        cmd.current_dir(self.0.path())
            .env_clear()
            .env("PATH", self.0.path())
            .env("PR_FEEDBACK_FORGEJO_API_HOST", "127.0.0.1:0")
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    }
}

fn finish(mut child: Child) -> Result<Output> {
    if child.wait_timeout(Duration::from_secs(10))?.is_none() {
        child.kill()?;
        child.wait()?;
        bail!("pr-feedback did not exit");
    }
    Ok(child.wait_with_output()?)
}

fn failure(output: Output) -> Result<String> {
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    Ok(String::from_utf8(output.stderr)?)
}

fn assert_reports(error: &str, expected: &str) {
    assert!(error.contains(expected), "{error}");
}

#[test]
fn missing_message_does_not_read_an_open_pipe_or_inspect_checkout() -> Result<()> {
    let cli = Cli::new()?;
    let mut child = cli
        .command(&["agree", "401"])
        .stdin(Stdio::piped())
        .spawn()?;
    let _hold_open = child.stdin.take().unwrap();
    let error = failure(finish(child)?)?;
    assert_reports(
        &error,
        "Missing reply message. Provide -m/--message or -f/--body-file",
    );
    Ok(())
}

#[test]
fn empty_message_does_not_fall_back_to_interactive_input() -> Result<()> {
    let error = failure(
        Cli::new()?
            .command(&["ask", "401", "-i", "-m", " "])
            .output()?,
    )?;
    assert_reports(&error, "Empty question message.");
    Ok(())
}

#[test]
fn explicit_stdin_overrides_message_and_passes_nul_to_validation() -> Result<()> {
    let cli = Cli::new()?;
    let mut child = cli
        .command(&["dismiss", "401", "-f", "-", "-m", "ignored"])
        .args(TARGET)
        .stdin(Stdio::piped())
        .spawn()?;
    child.stdin.take().unwrap().write_all(b"text\x03\0\r\n")?;
    let error = failure(finish(child)?)?;
    assert_reports(
        &error,
        "rationale and must contain 1-16384 UTF-16 code units without NUL.",
    );
    assert!(!error.contains("Enter your reply"), "{error}");
    Ok(())
}

#[test]
fn unsafe_integer_is_not_rounded_to_a_different_item() -> Result<()> {
    let error = failure(Cli::new()?.command(&["ack", "9007199254740993"]).output()?)?;
    assert_reports(&error, "Invalid ID \"9007199254740993\".");
    Ok(())
}

#[test]
fn write_commands_reject_viewer_override() -> Result<()> {
    let error = failure(
        Cli::new()?
            .command(&["ack", "401", "--viewer", "dev"])
            .output()?,
    )?;
    assert_reports(&error, "unknown option '--viewer'");
    Ok(())
}

#[test]
fn invalid_viewer_is_rejected_before_target_discovery() -> Result<()> {
    let error = failure(
        Cli::new()?
            .command(&["summary", "--viewer", "dev/other"])
            .output()?,
    )?;
    assert_reports(&error, "Not a valid Forgejo login.");
    Ok(())
}

#[test]
fn passing_repo_without_pr_never_uses_a_local_branch() -> Result<()> {
    let error = failure(
        Cli::new()?
            .command(&["summary", "--repo", "owner/repo"])
            .output()?,
    )?;
    assert_reports(&error, "--repo requires --pr");
    Ok(())
}

#[test]
fn missing_git_override_reports_the_remedy() -> Result<()> {
    let cli = Cli::new()?;
    cli.stub("git", "exit 1")?;
    let error = failure(
        cli.command(&["summary"])
            .env("PR_FEEDBACK_GIT_PATH", "./absent")
            .output()?,
    )?;
    assert_reports(&error, "Required dependency 'git' not found.");
    assert_reports(&error, "PR_FEEDBACK_GIT_PATH=/path/to/git");
    Ok(())
}

#[test]
fn checkout_uses_tool_overrides_and_reports_unsupported_origin() -> Result<()> {
    let cli = Cli::new()?;
    cli.stub("git-test", "printf '%s\\n' fixture")?;
    cli.stub(
        "repoq-test",
        r#"
[ "$REPOQ_GIT_PATH" = "./git-test" ] || exit 2
[ "$*" = "forge --json" ] || exit 3
printf '%s\n' '{"provider":"github","apiHost":"api.github.com","slug":"owner/repo"}'
"#,
    )?;
    let error = failure(
        cli.command(&["summary"])
            .env("PR_FEEDBACK_GIT_PATH", "./git-test")
            .env("PR_FEEDBACK_REPOQ_PATH", "./repoq-test")
            .output()?,
    )?;
    assert_reports(
        &error,
        "Unsupported git origin: repoq detected github at api.github.com.",
    );
    Ok(())
}

#[test]
fn auth_help_with_a_success_exit_is_not_a_viewer() -> Result<()> {
    let cli = Cli::new()?;
    cli.stub(
        "fgj-test",
        r#"
[ "$1 $2" = "auth user" ] || exit 2
printf '%s\n' 'Usage: fgj auth' 'Available commands: token'
"#,
    )?;
    let error = failure(
        cli.command(&["summary"])
            .args(TARGET)
            .env("PR_FEEDBACK_FGJ_PATH", "./fgj-test")
            .output()?,
    )?;
    assert_reports(
        &error,
        "installed fgj does not print the stored login with 'fgj auth user'",
    );
    Ok(())
}

#[test]
fn missing_viewer_does_not_imply_a_default_login() -> Result<()> {
    let cli = Cli::new()?;
    cli.stub("fgj", "exit 0")?;
    let error = failure(cli.command(&["snapshot"]).args(TARGET).output()?)?;
    assert_reports(
        &error,
        "installed fgj does not print the stored login with 'fgj auth user'",
    );
    Ok(())
}

#[test]
fn explicit_viewer_bypasses_login_but_still_requires_a_token() -> Result<()> {
    let cli = Cli::new()?;
    cli.stub(
        "fgj",
        r#"
[ "$1 $2" = "auth token" ] || exit 2
printf '%s\n' '  '
"#,
    )?;
    let error = failure(
        cli.command(&["snapshot", "--viewer", "dev"])
            .args(TARGET)
            .output()?,
    )?;
    assert_reports(&error, "fgj auth token returned no token.");
    Ok(())
}

#[test]
fn silent_token_failure_names_the_command_and_exit_status() -> Result<()> {
    let cli = Cli::new()?;
    cli.stub("fgj", "exit 3")?;
    let error = failure(
        cli.command(&["summary", "--viewer", "dev"])
            .args(TARGET)
            .output()?,
    )?;
    assert_reports(&error, "fgj auth token --hostname 127.0.0.1:0 exited 3");
    Ok(())
}

fn terminal_transcript(mut master: File, keys: &[u8]) -> Result<String> {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut data = Vec::new();
    let mut sent = false;
    let mut buf = [0; 1024];
    // Rustyline enables bracketed paste after entering raw mode.
    let ready = b"\x1b[?2004h";
    loop {
        let mut fds = [PollFd::new(master.as_fd(), PollFlags::POLLIN)];
        let timeout = PollTimeout::try_from(deadline.saturating_duration_since(Instant::now()))?;
        match poll(&mut fds, timeout) {
            Ok(0) => bail!("terminal timed out: {:?}", String::from_utf8_lossy(&data)),
            Err(Errno::EINTR) => continue,
            Err(e) => return Err(e.into()),
            Ok(_) => {}
        }
        // On macOS, unread redraws can block terminal restoration in TCSADRAIN.
        match master.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => data.extend_from_slice(&buf[..n]),
            Err(e) if e.raw_os_error() == Some(Errno::EIO as i32) => break,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        }
        if !sent && data.windows(ready.len()).any(|bytes| bytes == ready) {
            master.write_all(keys)?;
            sent = true;
        }
    }
    Ok(String::from_utf8(data)?)
}

fn interactive(verb: &str, keys: &[u8]) -> Result<(Output, String)> {
    let cli = Cli::new()?;
    cli.stub("fgj", "exit 3")?;
    let size = Winsize {
        ws_row: 24,
        ws_col: 80,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    let pty = openpty(&size, None)?;
    fcntl_setfd(&pty.master, FdFlags::CLOEXEC)?;
    fcntl_setfd(&pty.slave, FdFlags::CLOEXEC)?;
    let mut child = cli
        .command(&[verb, "401", "--interactive"])
        .args(TARGET)
        .env("TERM", "xterm-256color")
        .stdin(pty.slave.try_clone()?)
        .stderr(pty.slave)
        .spawn()?;
    let transcript = terminal_transcript(pty.master.into(), keys);
    if transcript.is_err() {
        child.kill()?;
    }
    let output = finish(child)?;
    Ok((output, transcript?))
}

#[test]
fn terminal_edits_the_reply_and_keeps_redraws_off_stdout() -> Result<()> {
    let (output, terminal) =
        interactive("reply", b"noed\x1b[D\x1b[Dt\x1b[H\x1b[3~N\x1b[F!\x0c\r\x04")?;
    assert_eq!(output.status.code(), Some(1), "{terminal:?}");
    assert!(output.stdout.is_empty());
    assert!(terminal.contains("Enter your reply"), "{terminal:?}");
    assert!(terminal.contains("Noted!"), "{terminal:?}");
    assert!(
        terminal.contains("fgj auth token --hostname 127.0.0.1:0 exited 3"),
        "{terminal:?}"
    );
    Ok(())
}

#[test]
fn terminal_interrupt_discards_the_message_before_authentication() -> Result<()> {
    let (output, terminal) = interactive("agree", b"Noted\r\x03")?;
    assert_eq!(output.status.code(), Some(130), "{terminal:?}");
    assert!(output.stdout.is_empty());
    assert!(terminal.contains("Interrupted"), "{terminal:?}");
    assert!(!terminal.contains("fgj"), "{terminal:?}");
    Ok(())
}
