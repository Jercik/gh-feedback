use crate::{
    actions::{self, Response, Verb},
    display,
    forge::Forge,
    service, snapshot, tools,
};
use anyhow::{Context, Result, bail, ensure};
use clap::{
    Arg, ArgAction, ArgMatches, Command,
    error::{ContextKind, ErrorKind},
};
use rustyline::{DefaultEditor, error::ReadlineError};
use signal_hook::{
    consts::{SIGINT, SIGTERM},
    iterator::Signals,
};
use std::{
    env, fs,
    io::{self, IsTerminal, Write},
    sync::atomic::Ordering,
};

fn flag(name: &'static str, short: char, help: &'static str) -> Arg {
    Arg::new(name)
        .short(short)
        .long(name)
        .action(ArgAction::SetTrue)
        .help(help)
}
fn value(name: &'static str, label: &'static str, help: &'static str) -> Arg {
    Arg::new(name)
        .long(name)
        .value_name(label)
        .allow_hyphen_values(true)
        .help(help)
}
fn command(name: &'static str) -> Command {
    Command::new(name)
        .arg(value(
            "repo",
            "owner/repo",
            "Repository slug (defaults to origin; requires --pr)",
        ))
        .arg(value(
            "pr",
            "number",
            "Pull request number (defaults to the open PR whose head is the current branch)",
        ))
}
fn read(name: &'static str) -> Command {
    command(name)
        .arg(value(
            "viewer",
            "login",
            "Use this account's reactions and marked replies (default: the login from fgj auth user)",
        ))
        .after_help(
            "How --viewer <login> affects feedback:
  - The snapshot's viewer field shows this login.
  - Only this account's reactions count toward an item's status.
  - Only this account's marked replies can appear as responses to items.
  - Forgejo still returns only the token owner's unpublished drafts.
Commands that write do not accept --viewer. They act as the token owner.",
        )
}
fn item(name: &'static str) -> Command {
    command(name).arg(Arg::new("id").required(true).help("The feedback item ID"))
}
fn message(verb: Verb) -> Option<(&'static str, &'static str)> {
    match verb {
        Verb::Start | Verb::Ack => None,
        Verb::Reply => Some(("reply", "Reply message")),
        Verb::Disposition(_) => Some((
            "reply",
            "Reply message explaining why; recorded as the rationale",
        )),
        Verb::Respond(response) => Some((
            response.noun(),
            match response {
                Response::Agree => "Reply message (e.g., commit SHA)",
                Response::Disagree => "Reply message explaining why",
                Response::Ask => "Question or clarification request",
            },
        )),
    }
}

fn action(verb: Verb) -> Command {
    let about = match verb {
        Verb::Start => format!("Mark work in progress ({})", actions::start_preview()),
        Verb::Respond(response) => {
            let purpose = match response {
                Response::Agree => "Mark feedback as agreed/fixed",
                Response::Disagree => "Mark feedback as disagreed/won't fix",
                Response::Ask => "Request clarification",
            };
            format!("{purpose} ({})", response.outcome().1)
        }
        Verb::Disposition(kind) => actions::disposition_help(kind),
        Verb::Ack => format!(
            "Acknowledge informational item ({})",
            actions::ack_preview()
        ),
        Verb::Reply => {
            "Reply to an item without changing its status (no reaction or resolution change)".into()
        }
    };
    let command = item(verb.name()).about(about).arg(flag(
        "dry-run",
        'n',
        "Skip writes; add --verbose to see the proposed changes",
    ));
    let Some((_, help)) = message(verb) else {
        return command;
    };
    command
        .arg(value("message", "text", help).short('m'))
        .arg(
            value(
                "body-file",
                "path",
                "Read message from file (use - for stdin)",
            )
            .short('f'),
        )
        .arg(flag(
            "interactive",
            'i',
            "Type the message on stdin (press Enter, then Ctrl+D to finish)",
        ))
}
fn program() -> Command {
    let json = flag("json", 'j', "Output as JSON");
    Command::new("pr-feedback").about(env!("CARGO_PKG_DESCRIPTION")).version(env!("CARGO_PKG_VERSION"))
        .before_help(format!(
            "Log in with fgj on the configured Forgejo API host (default: {}).
Install Git and repoq unless you pass both --repo and --pr.
Configure separate review-service credentials for dismiss and reopen, even for
dry runs. The review command also needs them when the PR's summary report
names a review. See https://code.j4k.dev/j4k-oss/pr-feedback#service-credentials
Override paths: PR_FEEDBACK_GIT_PATH, PR_FEEDBACK_FGJ_PATH, PR_FEEDBACK_REPOQ_PATH
Forgejo API host: PR_FEEDBACK_FORGEJO_API_HOST", tools::HOST
        ))
        .after_help(r#"Independent command examples:
  $ pr-feedback summary
  $ pr-feedback summary --porcelain
  $ pr-feedback start 456
  $ pr-feedback agree 456 -m 'Fixed in abc123'
  $ pr-feedback disagree 456 -m 'Intentional, see docs'
  $ pr-feedback dismiss 456 -m 'Not a defect: see docs'
  $ pr-feedback reopen 456 -m 'New evidence'
  $ pr-feedback ask 456 -m 'Could you clarify?'
  $ pr-feedback ack 789
  $ pr-feedback reply 456 -m 'Tracked in #12'
  $ pr-feedback detail 456
  $ pr-feedback summary --repo owner/repo --pr 12
  $ pr-feedback review --repo owner/repo --pr 12

Unix pipeline examples:
  $ pr-feedback summary | awk -F'\t' '$3 == "pending"'
  $ pr-feedback summary | awk -F'\t' '$1 ~ /^123456$/'
  $ pr-feedback summary | tail -n +2 | sort -t$'\t' -k3
  $ pr-feedback summary --json | jq '.items[0]'"#)
        .disable_help_subcommand(true).arg_required_else_help(true).subcommand_required(true).args_override_self(true)
        .arg(flag("verbose",'v',"Show progress messages (quiet by default)").global(true))
        .subcommand(read("summary").about("Get PR feedback with semantic status")
            .arg(Arg::new("hide-resolved").long("hide-resolved").action(ArgAction::SetTrue).help("Hide resolved conversations, settled inline findings and standalone items with a final status"))
            .arg(flag("porcelain",'p',"Output as TSV (auto-detected when stdout is not a TTY)")).arg(json.clone()))
        .subcommand(read("snapshot").about("Read complete PR feedback twice; JSON, exit 0 stable or 3 unstable")
            .arg(Arg::new("with-summary").long("with-summary").action(ArgAction::SetTrue).help("Include the summary --json result in stable snapshots")))
        .subcommand(command("review").about("Read the review service's facts for the PR's summary report; JSON"))
        .subcommand(item("detail").about("Fetch full content of a feedback item").arg(json))
        .subcommands(Verb::ALL.map(action))
}

fn edit() -> Result<String> {
    let mut editor = DefaultEditor::new()?;
    let mut lines = Vec::new();
    loop {
        match editor.readline("") {
            Ok(line) => lines.push(line),
            Err(ReadlineError::Interrupted) => tools::interrupt(SIGINT),
            Err(ReadlineError::Eof) => return Ok(lines.join("\n")),
            Err(e) => return Err(e.into()),
        }
    }
}
fn stdin(noun: &str) -> Result<String> {
    let terminal = io::stdin().is_terminal();
    if terminal && env::var_os("CI").is_none_or(|v| v.is_empty()) {
        crate::write_diagnostic(format_args!(
            "Enter your {noun} (press Enter, then Ctrl+D when done):\n---"
        ));
    }
    let text = if terminal && io::stderr().is_terminal() {
        // Rustyline redraws on stdout; keep it off the reply URL stream.
        let saved = rustix::io::dup(io::stdout())?;
        rustix::stdio::dup2_stdout(io::stderr())?;
        let result = edit();
        rustix::stdio::dup2_stdout(saved)?;
        result?
    } else {
        return piped(&io::read_to_string(io::stdin())?, noun);
    };
    nonempty(&text, noun)
}
fn piped(text: &str, noun: &str) -> Result<String> {
    nonempty(&text.replace("\r\n", "\n").replace('\r', "\n"), noun)
}
fn nonempty(text: &str, noun: &str) -> Result<String> {
    let text = crate::markers::trim_text(text);
    ensure!(!text.is_empty(), "Error: Empty {noun} message.");
    Ok(text.to_owned())
}
enum Input<'a> {
    Text(String),
    File(&'a str),
    Stdin,
}
impl<'a> Input<'a> {
    fn parse(args: &'a ArgMatches, noun: &str) -> Result<Self> {
        if let Some(file) = args.get_one::<String>("body-file") {
            return Ok(if file == "-" {
                Self::Stdin
            } else {
                Self::File(file)
            });
        }
        if let Some(message) = args.get_one::<String>("message") {
            return Ok(Self::Text(nonempty(message, noun)?));
        }
        if args.get_flag("interactive") {
            return Ok(Self::Stdin);
        }
        bail!(
            "Error: Missing {noun} message. Provide -m/--message or -f/--body-file (use \"-f -\" to read stdin), or pass --interactive to type it."
        )
    }
    fn read(self, noun: &str) -> Result<String> {
        match self {
            Self::Text(text) => Ok(text),
            Self::Stdin => stdin(noun),
            Self::File(file) => {
                let text = fs::read_to_string(file)
                    .with_context(|| format!("Error reading file: {file}"))?;
                let text = crate::markers::trim_text(&text);
                ensure!(!text.is_empty(), "Error: File is empty.");
                Ok(text.to_owned())
            }
        }
    }
}
fn output_status(result: io::Result<()>, success: u8) -> Result<u8> {
    match result {
        Ok(()) => Ok(success),
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(141),
        Err(error) => Err(error).context("Cannot write to stdout"),
    }
}

fn print_result(text: &str, success: u8) -> Result<u8> {
    output_status(crate::write_line(io::stdout().lock(), text), success)
}

pub fn run() -> Result<u8> {
    let mut signals = Signals::new([SIGINT, SIGTERM])?;
    std::thread::spawn(move || {
        if let Some(signal) = signals.forever().next() {
            tools::interrupt(signal);
        }
    });
    let parsed = match program().try_get_matches() {
        Ok(args) => args,
        Err(e) if matches!(e.kind(), ErrorKind::DisplayHelp | ErrorKind::DisplayVersion) => {
            if e.kind() == ErrorKind::DisplayVersion {
                return print_result(env!("CARGO_PKG_VERSION"), 0);
            }
            let result = crate::output_file(io::stdout().lock()).and_then(|file| {
                let mut out = anstream::AutoStream::auto(file);
                write!(out, "{}", e.render().ansi())?;
                out.flush()
            });
            return output_status(result, 0);
        }
        Err(e) => {
            if e.kind() == ErrorKind::UnknownArgument
                && let Some(arg) = e.get(ContextKind::InvalidArg)
                && arg.to_string().starts_with('-')
            {
                bail!("error: unknown option '{arg}'\n(add --help for additional information)");
            }
            e.print()?;
            return Ok(1);
        }
    };
    let (verb, args) = parsed.subcommand().context("Missing command")?;
    crate::VERBOSE.store(parsed.get_flag("verbose"), Ordering::Relaxed);
    let get = |key: &str| args.get_one::<String>(key).map(String::as_str);
    let target = || Forge::resolve(get("repo"), get("pr"));
    match verb {
        "summary" | "snapshot" => {
            let viewer = get("viewer");
            if let Some(login) = viewer
                && !tools::valid_login(login)
            {
                bail!(
                    "error: option '--viewer <login>' argument '{login}' is invalid. Not a valid Forgejo login.\n(add --help for additional information)"
                );
            }
            let forge = target()?;
            if verb == "summary" {
                verbose!("Fetching feedback for PR #{}...", forge.pr);
            }
            let data = snapshot::snapshot(&forge, viewer)?;
            if verb == "snapshot" {
                let text = display::snapshot(&data, args.get_flag("with-summary"))?;
                return print_result(&text, if data.stable { 0 } else { 3 });
            }
            let text = display::summary(
                &data,
                args.get_flag("hide-resolved"),
                args.get_flag("json"),
                args.get_flag("porcelain") || !io::stdout().is_terminal(),
            )?;
            return print_result(&text, 0);
        }
        "review" => {
            return print_result(
                &serde_json::to_string_pretty(&service::review(&target()?)?)?,
                0,
            );
        }
        _ => {
            let raw = get("id").context("Missing item ID")?;
            let id =
                tools::positive(raw).with_context(|| format!("Error: Invalid ID \"{raw}\"."))?;
            if verb == "detail" {
                let forge = target()?;
                let (comments, _) = snapshot::sweep(&forge, forge.viewer()?)?;
                return print_result(
                    &display::detail(&forge, &comments, id, args.get_flag("json"))?,
                    0,
                );
            } else {
                let verb = Verb::ALL
                    .into_iter()
                    .find(|action| action.name() == verb)
                    .with_context(|| format!("Unknown command {verb}"))?;
                let input = message(verb)
                    .map(|(noun, _)| Input::parse(args, noun).map(|input| (input, noun)))
                    .transpose()?;
                let forge = target()?;
                let message = input.map(|(src, noun)| src.read(noun)).transpose()?;
                actions::run(
                    &forge,
                    verb,
                    id,
                    message.as_deref().unwrap_or_default(),
                    args.get_flag("dry-run"),
                )?;
            }
        }
    }
    Ok(0)
}

#[cfg(test)]
#[path = "../tests/fixtures/mod.rs"]
mod fixtures;

#[cfg(test)]
mod tests {
    use super::*;
    use fixtures::terminal::{self, EDIT_REPLY};

    const EDITOR_CHILD: &str = "PR_FEEDBACK_EDITOR_CHILD";

    #[test]
    #[ignore = "subprocess of the terminal editing test"]
    fn read_edited_reply() -> Result<()> {
        if env::var_os(EDITOR_CHILD).is_some() {
            let reply = super::stdin("reply")?;
            println!("\nreply={}", serde_json::to_string(&reply)?);
        }
        Ok(())
    }

    #[test]
    fn accepts_the_edited_reply() -> Result<()> {
        let (_, child) = std::any::type_name_of_val(&read_edited_reply)
            .split_once("::")
            .context("missing libtest path for the editor helper")?;
        let mut command = std::process::Command::new(std::env::current_exe()?);
        command.env_clear().env(EDITOR_CHILD, "1").args([
            "--ignored",
            "--exact",
            child,
            "--nocapture",
        ]);
        let (output, transcript) = terminal::run(command, EDIT_REPLY.keys)?;
        assert!(output.status.success(), "{output:?} {transcript:?}");
        let stdout = String::from_utf8(output.stdout)?;
        let reply = stdout
            .lines()
            .find_map(|line| line.strip_prefix("reply="))
            .context("missing editor reply")?;
        assert_eq!(serde_json::from_str::<String>(reply)?, EDIT_REPLY.text);
        Ok(())
    }

    #[test]
    fn start_rejects_message_input() {
        let error = program()
            .try_get_matches_from(["pr-feedback", "start", "42", "--message", "text"])
            .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::UnknownArgument);
    }

    #[test]
    fn ack_rejects_message_input() {
        let error = program()
            .try_get_matches_from(["pr-feedback", "ack", "42", "--message", "text"])
            .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::UnknownArgument);
    }

    #[test]
    fn option_like_message_is_data_and_last_value_wins() -> Result<()> {
        let invocation = program().try_get_matches_from([
            "pr-feedback",
            "agree",
            "42",
            "-m",
            "old",
            "-m",
            "- Fixed in abc",
            "--interactive",
        ])?;
        let (_, args) = invocation.subcommand().unwrap();
        assert_eq!(
            Input::parse(args, "reply")?.read("reply")?,
            "- Fixed in abc"
        );
        Ok(())
    }
    #[test]
    fn file_input_keeps_embedded_line_endings_and_overrides_message() -> Result<()> {
        let file = tempfile::NamedTempFile::new()?;
        fs::write(file.path(), "\u{feff}  first\r\nsecond\r\n")?;
        let invocation = program().try_get_matches_from([
            "pr-feedback",
            "ask",
            "42",
            "--body-file",
            file.path().to_str().unwrap(),
            "-m",
            "ignored",
        ])?;
        let (_, args) = invocation.subcommand().unwrap();
        assert_eq!(
            Input::parse(args, "question")?.read("question")?,
            "first\r\nsecond"
        );
        Ok(())
    }

    #[test]
    fn pipes_normalize_line_ends_without_treating_control_bytes_as_keystrokes() {
        assert_eq!(
            super::piped("  a\r\nb\rtext\x03\0\r\n", "reply").unwrap(),
            "a\nb\ntext\x03\0"
        );
    }
}
