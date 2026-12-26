mod fixtures;
use anyhow::Result;
use fixtures::{finish, terminal};
use std::fs::{self, File};
use std::io::Write;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Duration;
use tempfile::TempDir;

const TARGET: [&str; 4] = ["--repo", "owner/repo", "--pr", "7"];

struct Cli(TempDir);

struct Calls(PathBuf);

impl Calls {
    fn read(&self) -> Result<Vec<String>> {
        Ok(fs::read_to_string(&self.0)?
            .lines()
            .map(str::to_owned)
            .collect())
    }

    fn assert_unused(&self) -> Result<()> {
        assert_eq!(self.read()?, Vec::<String>::new());
        Ok(())
    }
}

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

    fn local_branch(&self) -> Result<Calls> {
        self.record("git", r"printf '%s\n' 'refs/heads/example'")
    }

    fn record(&self, tool: &str, response: &str) -> Result<Calls> {
        let log = format!("{tool}.calls");
        let path = self.0.path().join(&log);
        fs::write(&path, "")?;
        self.stub(
            tool,
            &format!(
                r#"printf '%s\n' "$1 $2" >> {log} || exit 1
{response}"#
            ),
        )?;
        Ok(Calls(path))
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

fn failure(output: Output) -> Result<String> {
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    Ok(String::from_utf8(output.stderr)?)
}

fn assert_reports(error: &str, expected: &str) {
    assert!(error.contains(expected), "{error}");
}

#[test]
fn version_reports_read_only_stdout_as_an_error() -> Result<()> {
    let output = Cli::new()?
        .command(&["--version"])
        .stdout(File::open("/dev/null")?)
        .output()?;
    assert_reports(&failure(output)?, "Cannot write to stdout");
    Ok(())
}

#[test]
fn a_lost_version_diagnostic_preserves_failure_status() -> Result<()> {
    let (reader, writer) = std::io::pipe()?;
    drop(reader);
    let output = Cli::new()?
        .command(&["--version"])
        .stdout(File::open("/dev/null")?)
        .stderr(writer)
        .output()?;
    assert_eq!(output.status.code(), Some(1));
    Ok(())
}

#[test]
fn redirected_help_is_plain_text() -> Result<()> {
    let output = Cli::new()?.command(&["--help"]).output()?;
    assert!(output.status.success(), "{output:?}");
    let help = String::from_utf8(output.stdout)?;
    assert!(help.contains("Usage:"));
    assert!(!help.contains('\x1b'), "{help:?}");
    Ok(())
}

#[test]
fn help_keeps_the_broken_pipe_status_even_without_stderr() -> Result<()> {
    let (reader, writer) = std::io::pipe()?;
    drop(reader);
    let output = Cli::new()?
        .command(&["--help"])
        .stdout(writer.try_clone()?)
        .stderr(writer)
        .output()?;
    assert_eq!(output.status.code(), Some(141));
    Ok(())
}

fn git_identity_error(name_command: &str, email_command: &str) -> Result<String> {
    let cli = Cli::new()?;
    cli.stub(
        "git",
        &format!(
            r#"
case "$*" in
  --version) exit 0 ;;
  rev-parse*) echo true ;;
  "remote get-url origin") echo https://example.test/owner/repo ;;
  "config user.name") {name_command} ;;
  "config user.email") {email_command} ;;
  *) exit 99 ;;
esac
"#
        ),
    )?;
    cli.stub(
        "repoq",
        r#"echo '{"provider":"forgejo","apiHost":"code.j4k.dev","slug":"owner/repo"}'"#,
    )?;
    failure(cli.command(&["summary"]).output()?)
}

#[test]
fn silent_missing_git_name_reports_the_failed_command_and_remedy() -> Result<()> {
    let error = git_identity_error("exit 1", "exit 99")?;
    assert_reports(&error, "Git user.name must be configured");
    assert_reports(&error, "git config user.name exited 1");
    Ok(())
}

#[test]
fn missing_git_identity_explains_which_key_to_set() -> Result<()> {
    let error = git_identity_error("echo Dev", "exit 1")?;
    assert_reports(&error, "Git user.email must be configured");
    Ok(())
}

#[test]
fn unreadable_git_identity_preserves_the_configuration_error() -> Result<()> {
    let error = git_identity_error("echo Dev", "echo 'fatal: bad config line' >&2; exit 128")?;
    assert_reports(&error, "Cannot check Git user.email");
    assert_reports(&error, "fatal: bad config line");
    assert!(!error.contains("must be configured"));
    Ok(())
}

#[test]
fn missing_message_does_not_read_an_open_pipe_or_inspect_checkout() -> Result<()> {
    let cli = Cli::new()?;
    let git = cli.local_branch()?;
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
    git.assert_unused()
}

#[test]
fn empty_message_does_not_fall_back_to_interactive_input() -> Result<()> {
    let cli = Cli::new()?;
    let mut input = tempfile::tempfile()?;
    input.write_all(b"Unrelated question")?;
    std::io::Seek::rewind(&mut input)?;
    let error = failure(
        cli.command(&["ask", "401", "-i", "-m", " "])
            .stdin(input)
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
    let cli = Cli::new()?;
    let git = cli.local_branch()?;
    let error = failure(
        cli.command(&["summary", "--viewer", "dev/other"])
            .output()?,
    )?;
    assert_reports(&error, "Not a valid Forgejo login.");
    git.assert_unused()
}

#[test]
fn passing_repo_without_pr_never_uses_a_local_branch() -> Result<()> {
    let cli = Cli::new()?;
    let git = cli.local_branch()?;
    let error = failure(cli.command(&["summary", "--repo", "owner/repo"]).output()?)?;
    assert_reports(&error, "--repo requires --pr");
    git.assert_unused()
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
    cli.stub("git-test ", "printf '%s\\n' fixture")?;
    cli.stub(
        "repoq-test",
        r#"
[ "$REPOQ_GIT_PATH" = "./git-test " ] || exit 2
[ "$*" = "forge --json" ] || exit 3
printf '%s\n' '{"provider":"github","apiHost":"api.github.com","slug":"owner/repo"}'
"#,
    )?;
    let error = failure(
        cli.command(&["summary"])
            .env("PR_FEEDBACK_GIT_PATH", "./git-test ")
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
    assert_reports(&error, "Expected one valid login line from 'fgj auth user'");
    Ok(())
}

#[test]
fn explicit_viewer_bypasses_login_but_still_requires_a_token() -> Result<()> {
    let cli = Cli::new()?;
    let fgj = cli.record("fgj", r"printf '%s\n' '  '")?;
    let error = failure(
        cli.command(&["snapshot", "--viewer", "dev"])
            .args(TARGET)
            .output()?,
    )?;
    assert_reports(&error, "fgj auth token returned no token.");
    let calls = fgj.read()?;
    assert!(calls.iter().any(|call| call == "auth token"), "{calls:?}");
    assert!(!calls.iter().any(|call| call == "auth user"), "{calls:?}");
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

fn nested_interruption(leader: &str, signal: &str, expected: i32) -> Result<()> {
    let cli = Cli::new()?;
    let gate = cli.0.path().join("hold");
    let running = cli.0.path().join("running");
    assert!(
        Command::new("mkfifo")
            .args([&gate, &running, &cli.0.path().join("leader")])
            .status()?
            .success()
    );
    let _hold_open = File::options().read(true).write(true).open(gate)?;
    let (closed, observed) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        closed.send(fs::read_to_string(running)).unwrap();
    });
    cli.stub("fgj", leader)?;
    cli.stub(
        "helper",
        &format!(
            r#"read -r line
exec 3<hold 4>running
echo ready >&4
kill -{signal} "$1"
read -r line <&3"#
        ),
    )?;
    let child = cli
        .command(&["summary", "--viewer", "dev"])
        .args(TARGET)
        .spawn()?;
    let output = finish(child)?;
    assert_eq!(output.status.code(), Some(expected));
    assert_eq!(observed.recv_timeout(Duration::from_secs(2))??, "ready\n");
    Ok(())
}

#[test]
fn termination_stops_nested_helpers_before_exiting() -> Result<()> {
    nested_interruption(
        r#"./helper "$PPID" </dev/null &
wait "$!""#,
        "TERM",
        143,
    )
}

#[test]
fn interruption_stops_a_worker_holding_output_after_the_leader_exits() -> Result<()> {
    nested_interruption(
        r#"./helper "$PPID" <leader &
exec 5>leader
exit 0"#,
        "INT",
        130,
    )
}

fn interrupting_helper(cli: &Cli) -> Result<File> {
    let gate = cli.0.path().join("hold");
    assert!(Command::new("mkfifo").arg(&gate).status()?.success());
    let release = File::options().read(true).write(true).open(gate)?;
    cli.stub(
        "fgj",
        "exec 3<hold; echo $$ >pid; kill -INT \"$PPID\"; read -r line <&3",
    )?;
    Ok(release)
}

#[test]
fn interrupt_notices_do_not_write_to_redirected_stderr() -> Result<()> {
    let cli = Cli::new()?;
    let _hold_open = interrupting_helper(&cli)?;
    let child = cli
        .command(&["summary", "--viewer", "dev"])
        .args(TARGET)
        .spawn()?;
    let output = finish(child)?;
    assert_eq!(output.status.code(), Some(130));
    assert!(output.stderr.is_empty());
    Ok(())
}

#[test]
fn an_interrupt_stops_the_program_after_its_stderr_reader_closes() -> Result<()> {
    let cli = Cli::new()?;
    let release = interrupting_helper(&cli)?;
    let (reader, writer) = std::io::pipe()?;
    drop(reader);
    let child = cli
        .command(&["summary", "--viewer", "dev", "--verbose"])
        .args(TARGET)
        .stderr(writer)
        .spawn()?;
    let output = finish(child)?;
    let pid = fs::read_to_string(cli.0.path().join("pid"))?;
    let helper = rustix::process::Pid::from_raw(pid.trim().parse()?).unwrap();
    assert_eq!(
        rustix::process::test_kill_process(helper),
        Err(rustix::io::Errno::SRCH)
    );
    drop(release);
    assert_eq!(output.status.code(), Some(130));
    Ok(())
}

#[test]
fn non_utf8_settings_do_not_select_the_default_host() -> Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let cli = Cli::new()?;
    let output = cli
        .command(&["summary"])
        .args(TARGET)
        .env(
            "PR_FEEDBACK_FORGEJO_API_HOST",
            std::ffi::OsStr::from_bytes(b"bad\xff"),
        )
        .output()?;
    assert_reports(
        &failure(output)?,
        "PR_FEEDBACK_FORGEJO_API_HOST is not valid UTF-8.",
    );
    Ok(())
}

#[test]
fn invalid_git_override_does_not_fall_back_to_path() -> Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let cli = Cli::new()?;
    let git = cli.local_branch()?;
    let error = failure(
        cli.command(&["summary"])
            .env(
                "PR_FEEDBACK_GIT_PATH",
                std::ffi::OsStr::from_bytes(b"bad\xff"),
            )
            .output()?,
    )?;
    assert_reports(&error, "PR_FEEDBACK_GIT_PATH is not valid UTF-8.");
    git.assert_unused()
}

#[test]
fn silent_git_failure_preserves_the_failed_check_and_exit_status() -> Result<()> {
    let cli = Cli::new()?;
    cli.stub(
        "git",
        r#"
case "$1" in
  --version) exit 0 ;;
  rev-parse) echo true ;;
  remote) exit 2 ;;
  *) exit 99 ;;
esac
"#,
    )?;
    let error = failure(cli.command(&["summary"]).output()?)?;
    assert_reports(&error, "Cannot check the Git remote 'origin'");
    assert_reports(&error, "git remote get-url origin exited 2");
    Ok(())
}

#[test]
fn unreadable_git_output_identifies_the_check_that_failed() -> Result<()> {
    let cli = Cli::new()?;
    cli.stub(
        "git",
        r#"
[ "$1" = "--version" ] && exit 0
printf '\377'
"#,
    )?;
    let error = failure(cli.command(&["summary"]).output()?)?;
    assert_reports(&error, "Could not read output from git rev-parse");
    assert_reports(&error, "UTF-8");
    assert!(!error.contains("Not a Git repository"));
    Ok(())
}

#[test]
fn checkout_detection_preserves_gits_dubious_ownership_diagnostic() -> Result<()> {
    let cli = Cli::new()?;
    cli.stub(
        "git",
        r#"
[ "$1" = "--version" ] && exit 0
printf '%s\n' 'fatal: detected dubious ownership' >&2
exit 128
"#,
    )?;
    let error = failure(cli.command(&["summary"]).output()?)?;
    assert_reports(&error, "Cannot check the Git working tree");
    assert!(!error.contains("Not a Git repository"));
    assert_reports(&error, "fatal: detected dubious ownership");
    Ok(())
}

struct InteractiveResult {
    output: Output,
    terminal: String,
    fgj_calls: Vec<String>,
}

fn interactive(verb: &str, keys: &[u8]) -> Result<InteractiveResult> {
    let cli = Cli::new()?;
    let fgj = cli.record("fgj", "exit 3")?;
    let mut command = cli.command(&[verb, "401", "--interactive"]);
    command.args(TARGET);
    let (output, terminal) = terminal::run(command, keys)?;
    Ok(InteractiveResult {
        output,
        terminal,
        fgj_calls: fgj.read()?,
    })
}

#[test]
fn terminal_edits_the_reply_and_keeps_redraws_off_stdout() -> Result<()> {
    let InteractiveResult {
        output,
        terminal,
        fgj_calls: calls,
    } = interactive("reply", terminal::EDIT_REPLY.keys)?;
    assert_eq!(output.status.code(), Some(1), "{terminal:?}");
    assert!(calls.iter().any(|call| call == "auth token"), "{calls:?}");
    assert!(output.stdout.is_empty());
    assert!(terminal.contains("Enter your reply"), "{terminal:?}");
    assert!(terminal.contains(terminal::EDIT_REPLY.text), "{terminal:?}");
    assert!(
        terminal.contains("fgj auth token --hostname 127.0.0.1:0 exited 3"),
        "{terminal:?}"
    );
    Ok(())
}

#[test]
fn terminal_interrupt_discards_the_message_before_authentication() -> Result<()> {
    let InteractiveResult {
        output,
        terminal,
        fgj_calls: calls,
    } = interactive("agree", b"Noted\r\x03")?;
    assert_eq!(output.status.code(), Some(130), "{terminal:?}");
    assert!(output.stdout.is_empty());
    assert!(terminal.contains("Interrupted"), "{terminal:?}");
    assert!(!terminal.contains("fgj"), "{terminal:?}");
    assert!(calls.is_empty(), "{calls:?}");
    Ok(())
}
