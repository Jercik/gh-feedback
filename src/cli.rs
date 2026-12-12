use crate::{
    actions, display,
    forge::Forge,
    service::{self, Kind},
    snapshot, tools,
};
use anyhow::{Context, Result, bail, ensure};
use clap::{
    Arg, ArgAction, ArgMatches, Command,
    error::{ContextKind, ErrorKind},
};
use rustyline::{DefaultEditor, error::ReadlineError};
use signal_hook::{consts::SIGINT, iterator::Signals};
use std::{
    env, fs,
    io::{self, IsTerminal},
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
        .arg(value("viewer","login","Report the PR as this account settled it (defaults to the fgj auth user login)"))
        .after_help("--viewer <login> reads the pull request as that account settled it:\n  - the snapshot's viewer field is that login;\n  - every item's status counts only the reactions that login added, and the\n    replies attached to items are only the ones that login wrote;\n  - unpublished drafts are still the token owner's, the only ones Forgejo returns.\nIt only reads: commands that write do not take it, and act as the token owner.")
}
fn item(name: &'static str) -> Command {
    command(name).arg(Arg::new("id").required(true).help("The feedback item ID"))
}
fn write(name: &'static str) -> Command {
    item(name).arg(flag("dry-run", 'n', "Preview without executing"))
}
fn message(name: &'static str, help: &'static str) -> Command {
    write(name)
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
    let reason = "Reply message explaining why; recorded as the rationale";
    Command::new("pr-feedback").about(env!("CARGO_PKG_DESCRIPTION")).version(env!("CARGO_PKG_VERSION"))
        .before_help("Requires: fgj (Forgejo CLI) for code.j4k.dev; git and repoq unless both --repo and --pr are given\nOverride paths: PR_FEEDBACK_GIT_PATH, PR_FEEDBACK_FGJ_PATH, PR_FEEDBACK_REPOQ_PATH\nForgejo API host: PR_FEEDBACK_FORGEJO_API_HOST")
        .after_help(r#"Example workflow:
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
            .arg(Arg::new("hide-resolved").long("hide-resolved").action(ArgAction::SetTrue).help("Exclude resolved items"))
            .arg(flag("porcelain",'p',"Output as TSV (auto-detected when stdout is not a TTY)")).arg(json.clone()))
        .subcommand(read("snapshot").about("Read complete PR feedback twice; JSON, exit 0 stable or 3 unstable"))
        .subcommand(command("review").about("Read the review service's facts for the PR's summary report; JSON"))
        .subcommand(item("detail").about("Fetch full content of a feedback item").arg(json))
        .subcommand(write("start").about("Mark a feedback item as work-in-progress (adds eyes reaction)"))
        .subcommand(message("agree","Reply message (e.g., commit SHA)").about(format!("Mark feedback as agreed/fixed (reply + thumbs_up; {})",actions::RESOLVE)))
        .subcommand(message("disagree","Reply message explaining why").about(format!("Mark feedback as disagreed/won't fix ({})",actions::DISAGREE)))
        .subcommand(message("dismiss",reason).about(format!("Reject a review-service finding until it is reopened ({})",Kind::Dismissed.actions())))
        .subcommand(message("reopen",reason).about(format!("Reconsider a dismissed review-service finding ({})",Kind::Reopened.actions())))
        .subcommand(message("ask","Question or clarification request").about("Request clarification (reply + confused, keeps open)"))
        .subcommand(write("ack").about(format!("Acknowledge informational item (rocket; {})",actions::RESOLVE)))
        .subcommand(message("reply","Reply message").about("Reply to an item without changing its status (no reaction or resolution change)"))
}

fn interrupted() -> ! {
    eprintln!("\nInterrupted");
    std::process::exit(130)
}
fn edit() -> Result<String> {
    let mut editor = DefaultEditor::new()?;
    let mut lines = Vec::new();
    loop {
        match editor.readline("") {
            Ok(line) => lines.push(line),
            Err(ReadlineError::Interrupted) => interrupted(),
            Err(ReadlineError::Eof) => return Ok(lines.join("\n")),
            Err(e) => return Err(e.into()),
        }
    }
}
fn stdin(noun: &str) -> Result<String> {
    let terminal = io::stdin().is_terminal();
    if terminal && env::var_os("CI").is_none_or(|v| v.is_empty()) {
        eprintln!("Enter your {noun} (press Enter, then Ctrl+D when done):\n---");
    }
    let text = if terminal && io::stderr().is_terminal() {
        // Rustyline redraws on stdout; keep it off the reply URL stream.
        let saved = rustix::io::dup(io::stdout())?;
        rustix::stdio::dup2_stdout(io::stderr())?;
        let result = edit();
        rustix::stdio::dup2_stdout(saved)?;
        result?
    } else {
        io::read_to_string(io::stdin())?
            .replace("\r\n", "\n")
            .replace('\r', "\n")
    };
    nonempty(&text, noun)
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
pub fn run() -> Result<u8> {
    let mut signals = Signals::new([SIGINT])?;
    std::thread::spawn(move || {
        if signals.forever().next().is_some() {
            interrupted();
        }
    });
    let parsed = match program().try_get_matches() {
        Ok(args) => args,
        Err(e) if matches!(e.kind(), ErrorKind::DisplayHelp | ErrorKind::DisplayVersion) => {
            if e.kind() == ErrorKind::DisplayVersion {
                println!("{}", env!("CARGO_PKG_VERSION"));
            } else {
                e.print()?;
            }
            return Ok(0);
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
                println!("{}", serde_json::to_string_pretty(&data)?);
                if !data.stable {
                    return Ok(3);
                }
            } else {
                println!(
                    "{}",
                    display::summary(
                        &data,
                        args.get_flag("hide-resolved"),
                        args.get_flag("json"),
                        args.get_flag("porcelain") || !io::stdout().is_terminal()
                    )?
                );
            }
        }
        "review" => println!(
            "{}",
            serde_json::to_string_pretty(&service::review(&target()?)?)?
        ),
        _ => {
            let raw = get("id").context("Missing item ID")?;
            let id =
                tools::positive(raw).with_context(|| format!("Error: Invalid ID \"{raw}\"."))?;
            if verb == "detail" {
                let forge = target()?;
                let (comments, _) = snapshot::sweep(&forge, forge.viewer()?, forge.limit()?)?;
                println!(
                    "{}",
                    display::detail(&forge, &comments, id, args.get_flag("json"))?
                );
            } else {
                let noun = if verb == "ask" { "question" } else { "reply" };
                let input = if matches!(verb, "start" | "ack") {
                    None
                } else {
                    Some(Input::parse(args, noun)?)
                };
                let forge = target()?;
                let message = input.map(|src| src.read(noun)).transpose()?;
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
mod tests {
    use super::*;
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
}
