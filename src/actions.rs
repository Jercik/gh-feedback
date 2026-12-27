mod disposition;
mod resolution;
use crate::{
    forge::{Forge, UpdateError},
    markers,
    model::{self, ActionId, Inline, PriorReply, ReplyRef, Status, User, ViewerState},
    service::{self, Kind},
    success, write_diagnostic,
};
use anyhow::{Context, Result, bail, ensure};
use resolution::{complete, resolver};
use std::{io, os::fd::AsFd};

struct Thread {
    root: Box<Inline>,
    resolver: Option<User>,
    replies: Vec<Inline>,
}
impl Thread {
    fn find(mut comments: Vec<Inline>, id: u64) -> Option<Self> {
        let ids = model::inline_roots(comments.iter());
        let root_id = ids.get(&id).copied().unwrap_or(id);
        let (index, root) = comments.iter().enumerate().find(|(_, c)| c.id == root_id)?;
        let resolver = resolver(&comments, root).cloned();
        let root = Box::new(comments.remove(index));
        let replies = comments
            .into_iter()
            .filter(|c| c.kind == model::Kind::Reply && ids.get(&c.id) == Some(&root_id))
            .collect();
        Some(Self {
            root,
            resolver,
            replies,
        })
    }
}
enum Source {
    Thread(Thread),
    Review(User),
    Comment(Box<model::Issue>),
}
enum ReplyChannel<'a> {
    Thread(&'a Thread, u64),
    Issue(markers::Subject),
}
struct Item {
    id: ActionId,
    source: Source,
}
struct StatusTransition<'a> {
    item: &'a Item,
    forge: &'a Forge,
    prior: ViewerState,
}
fn report_reply(reply: &ReplyRef) {
    if let Err(message) = write_reply_url(reply, io::stdout().lock()) {
        write_diagnostic(format_args!("{message}"));
    }
}

fn write_reply_url(reply: &ReplyRef, stdout: impl AsFd) -> Result<(), String> {
    let url = reply.url().ok_or_else(|| {
        format!(
            "Reply #{} exists, but Forgejo returned no URL. Do not post it again.",
            reply.id()
        )
    })?;
    crate::write_line(stdout, url).map_err(|error| {
        format!("Reply {url} exists, but printing its URL to stdout failed: {error}. Do not post it again.")
    })
}

#[test]
fn a_failed_confirmation_identifies_the_posted_reply_and_warns_against_repeating_it() {
    let reply = ReplyRef::new(
        501,
        Some("https://example.test/widgets/pulls/12#issuecomment-501".into()),
    )
    .unwrap();
    let message = write_reply_url(&reply, std::fs::File::open("/dev/null").unwrap()).unwrap_err();
    assert!(message.starts_with("Reply https://example.test/widgets/pulls/12#issuecomment-501 exists, but printing its URL to stdout failed: "));
    assert!(message.ends_with("Do not post it again."));
}

fn reply_reference(reply: &ReplyRef) -> String {
    match reply.url() {
        Some(url) => format!("Reply URL: {url}"),
        None => format!("Reply ID: {}", reply.id()),
    }
}

impl Item {
    fn id(&self) -> u64 {
        self.id.get()
    }
    fn detect(forge: &Forge, id: u64) -> Result<Self> {
        verbose!("Detecting item type for #{id}...");
        let (_, reviews) = forge.reviews()?;
        let missing = || {
            format!(
                "Error: Could not find item #{id} in Forgejo PR #{}.",
                forge.pr
            )
        };
        let source = if let Some(r) = reviews.iter().find(|r| r.anchor() == Some(id)) {
            ensure!(!r.unpublished, missing());
            Source::Review(r.user.clone())
        } else if let Some(issue) = forge.issue(id)? {
            Source::Comment(Box::new(issue))
        } else {
            Source::Thread(
                Thread::find(forge.published(&reviews, forge.viewer()?)?, id)
                    .with_context(missing)?,
            )
        };
        let target = match &source {
            Source::Thread(thread) => thread.root.id,
            Source::Review(_) | Source::Comment(_) => id,
        };
        let id = ActionId::new(target).with_context(|| {
            format!(
                "Invalid inline action target #{target} ({})",
                ActionId::expected()
            )
        })?;
        Ok(Self { id, source })
    }
    fn inline(&self) -> Option<&Inline> {
        match &self.source {
            Source::Thread(thread) => Some(&thread.root),
            _ => None,
        }
    }
    fn owner(&self) -> Option<&User> {
        match &self.source {
            Source::Thread(thread) => thread.resolver.as_ref(),
            _ => None,
        }
    }
    fn service_finding(&self) -> Option<service::Finding> {
        match &self.source {
            Source::Thread(thread) => thread.root.service_finding.clone(),
            Source::Comment(comment) => comment.service_finding(),
            Source::Review(_) => None,
        }
    }
    fn confirmed_service_finding(&self, forge: &Forge) -> Result<Option<service::Finding>> {
        let finding = self.service_finding();
        if finding.is_some()
            && let Some(comment) = self.inline()
        {
            let id = comment.pull_request_review_id;
            let review = forge.review(id)?;
            ensure!(
                review.id == id && review.is_published_actions_review(),
                "Error: Could not confirm review #{id} as a published Actions review."
            );
        }
        Ok(finding)
    }
    fn found(&self) {
        let (kind, user) = match &self.source {
            Source::Thread(thread) => ("thread", &thread.root.user),
            Source::Review(u) => ("review", u),
            Source::Comment(comment) => ("comment", &comment.user),
        };
        verbose!("Found {kind} #{} by @{}", self.id(), user.author());
        if let Some(c) = self.inline().filter(|c| !c.path.is_empty()) {
            verbose!(
                "Location: {}{}",
                c.path,
                c.file_line()
                    .map_or_else(String::new, |line| format!(":{line}"))
            );
        }
        verbose!("");
    }
    fn preview(&self, actions: &str, noun: &str, message: &str) {
        self.found();
        verbose!(
            "{}:\n---\n{message}\n---\n\nActions: {actions}",
            capital(noun)
        );
    }
    fn reply_channel(&self) -> ReplyChannel<'_> {
        match &self.source {
            Source::Thread(thread) => match thread.root.thread_review() {
                Some(review) => ReplyChannel::Thread(thread, review),
                None => ReplyChannel::Issue(markers::Subject::Inline),
            },
            Source::Review(_) => ReplyChannel::Issue(markers::Subject::Review),
            Source::Comment(_) => ReplyChannel::Issue(markers::Subject::Comment),
        }
    }
    fn reply(&self, forge: &Forge, message: &str) -> Result<ReplyRef> {
        let (review, body) = match self.reply_channel() {
            ReplyChannel::Thread(thread, review) => {
                (Some(review), thread.root.thread_body(message))
            }
            ReplyChannel::Issue(subject) => (None, subject.reply(self.id(), message)),
        };
        forge.post_reply(review, body)
    }
    fn own_replies(&self, forge: &Forge) -> Result<Vec<PriorReply>> {
        if let ReplyChannel::Thread(thread, _) = self.reply_channel() {
            return thread
                .replies
                .iter()
                .map(|c| {
                    Ok(PriorReply {
                        reference: ReplyRef::new(c.id, c.html_url.clone())
                            .context("invalid existing inline reply")?,
                        text: markers::strip_thread(&c.body).to_owned(),
                        created_at: c.created_at.clone(),
                    })
                })
                .collect();
        }
        let viewer = forge.viewer()?;
        forge
            .issues()?
            .into_iter()
            .filter(|c| c.reply_marker(viewer) == Some(self.id()))
            .map(|c| {
                Ok(PriorReply {
                    reference: ReplyRef::new(c.id, c.html_url)
                        .context("invalid existing issue reply")?,
                    text: markers::strip_issue(&c.body).to_owned(),
                    created_at: c.created_at,
                })
            })
            .collect()
    }
    fn require_tracked(&self, forge: &Forge) -> Result<()> {
        ensure!(
            self.inline().is_none_or(|c| c.kind != model::Kind::Reply),
            "Error: Inline reply #{} has no tracked finding. Use 'reply' to comment without changing status.",
            self.id()
        );
        let Source::Comment(comment) = &self.source else {
            return Ok(());
        };
        let viewer = forge.viewer()?;
        if comment.reply_marker(viewer).is_some() {
            let (comments, _) = crate::snapshot::sweep(forge, viewer)?;
            let id = self.id();
            let ids = comments.item_ids()?;
            let root = ids.get(&id).with_context(|| {
                format!("Error: Comment #{id} disappeared while checking its reply target.")
            })?;
            ensure!(
                *root == id,
                "Error: Comment #{id} is a reply, not a tracked item. Change the status of #{root} instead."
            );
        }
        Ok(())
    }

    fn transition<'a>(&'a self, forge: &'a Forge) -> Result<StatusTransition<'a>> {
        let prior = ViewerState::for_viewer(
            forge.required_reactions(self.id())?,
            forge.viewer()?,
            self.service_finding().is_some(),
        );
        Ok(StatusTransition {
            item: self,
            forge,
            prior,
        })
    }
}
impl StatusTransition<'_> {
    fn require_open(&self) -> Result<()> {
        if self.status().done() {
            bail!(refusal(self.item.id(), self.status()));
        }
        Ok(())
    }

    fn status(&self) -> Status {
        self.prior.status
    }
    fn set_reactions(&self, outcome: Status) -> Result<(), UpdateError> {
        let new = outcome
            .reaction()
            .context("No reaction for pending status")?;
        self.forge.react(self.item.id(), new, true)?;
        for old in self.prior.replaced(new) {
            self.forge
                .react(self.item.id(), old, false)
                .map_err(UpdateError::after_write)?;
        }
        Ok(())
    }
    fn restore(&self) -> Result<(), UpdateError> {
        let added = Status::ACK_REACTION;
        if !self.prior.reactions.iter().any(|r| r == added) {
            self.forge.react(self.item.id(), added, false)?;
        }
        for old in self.prior.replaced(added) {
            self.forge.react(self.item.id(), old, true)?;
        }
        Ok(())
    }
    fn complete(&self, outcome: Status) -> Result<()> {
        if self.item.inline().is_some() {
            complete(self.forge, self.item.id(), outcome)?;
        }
        Ok(())
    }
    fn may_reopen(&self) -> Result<bool> {
        Ok(self.item.owner().and_then(|u| u.login.as_deref()) == Some(self.forge.viewer()?))
    }
    fn start(&self) -> Result<(), UpdateError> {
        if self.may_reopen()? {
            self.complete(Status::InProgress)?;
        }
        self.set_reactions(Status::InProgress)
    }
    fn acknowledge(&self) -> Result<()> {
        match ACK.apply(self) {
            Ok(()) => Ok(()),
            Err(UpdateError::AccountMismatch(error) | UpdateError::Unchanged(error)) => Err(error),
            Err(UpdateError::Failed(error)) => {
                if let Err(rollback) = self.restore() {
                    write_diagnostic(format_args!(
                        "Warning: Could not restore prior reactions after acknowledgement failed: {rollback:#}"
                    ));
                }
                Err(error)
            }
        }
    }
}
fn capital(noun: &str) -> &'static str {
    if noun == "question" {
        "Question"
    } else {
        "Reply"
    }
}
fn dismissed(id: u64) -> String {
    format!(
        "Error: Your Forgejo reactions mark item #{id} as dismissed. Use 'reopen {id} -m <why>' to reconsider it."
    )
}

fn refusal(id: u64, status: Status) -> String {
    if status == Status::Dismissed {
        return dismissed(id);
    }
    format!("{} {}", already(id, status), clear_status(id))
}

fn already(id: u64, status: Status) -> String {
    format!("Error: Item #{id} is already \"{}\".", status.as_str())
}

fn clear_status(id: u64) -> String {
    format!(
        "'start' can reopen a conversation you resolved. To clear your final status, use 'start {id}' on the same PR first."
    )
}
pub use disposition::help as disposition_help;

enum Finish {
    Start,
    Settle(Status),
}

const ACK: Finish = Finish::Settle(Status::Acknowledged);

const REOPEN_FIRST: &str = "reopen the conversation if you resolved it, then ";

fn add_reaction(status: Status) -> String {
    let reaction = status.reaction().expect("a status update has a reaction");
    format!("add {reaction}")
}

fn reaction_preview(status: Status) -> String {
    format!(
        "{} and remove your other status reactions",
        add_reaction(status)
    )
}

pub fn start_preview() -> String {
    Finish::Start.preview()
}

fn manual_steps(status: Status) -> String {
    let others = status.other_reactions().collect::<Vec<_>>().join(", ");
    let prefix = if status == Status::InProgress {
        REOPEN_FIRST
    } else {
        ""
    };
    let steps = format!(
        "{prefix}{}. Remove your other status reactions ({others}).",
        add_reaction(status)
    );
    if status.done() {
        format!("{steps} {}", resolution::recovery(status))
    } else {
        steps
    }
}

impl Finish {
    fn status(&self) -> Status {
        match self {
            Self::Start => Status::InProgress,
            Self::Settle(status) => *status,
        }
    }

    fn preview(&self) -> String {
        let step = reaction_preview(self.status());
        match self {
            Self::Start => format!("{REOPEN_FIRST}{step}"),
            Self::Settle(_) => format!("{step}; {}", resolution::preview()),
        }
    }

    fn apply(&self, transition: &StatusTransition<'_>) -> Result<(), UpdateError> {
        match self {
            Self::Start => transition.start(),
            Self::Settle(status) => {
                transition.set_reactions(*status)?;
                transition.complete(*status).map_err(UpdateError::Failed)
            }
        }
    }
}

pub fn ack_preview() -> String {
    ACK.preview()
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Verb {
    Start,
    Ack,
    Reply,
    Respond(Response),
    Disposition(Kind),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Response {
    Agree,
    Disagree,
    Ask,
}

impl Response {
    pub fn noun(self) -> &'static str {
        match self {
            Self::Ask => "question",
            Self::Agree | Self::Disagree => "reply",
        }
    }
    pub fn outcome(self) -> (Status, String) {
        let (status, effect) = match self {
            Self::Agree => (Status::Agreed, resolution::preview()),
            Self::Disagree => (
                Status::Disagreed,
                "leaves its inline conversation, if any, for the reviewer to settle, reopening it only if you resolved it".into(),
            ),
            Self::Ask => (Status::AwaitingReply, "conversation resolution unchanged".into()),
        };
        let step = reaction_preview(status);
        let actions = format!("reply, {step}; {effect}");
        (status, actions)
    }
}

impl Verb {
    pub const ALL: [Self; 8] = [
        Self::Start,
        Self::Respond(Response::Agree),
        Self::Respond(Response::Disagree),
        Self::Disposition(Kind::Dismissed),
        Self::Disposition(Kind::Reopened),
        Self::Respond(Response::Ask),
        Self::Ack,
        Self::Reply,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Ack => "ack",
            Self::Reply => "reply",
            Self::Respond(Response::Agree) => "agree",
            Self::Respond(Response::Disagree) => "disagree",
            Self::Respond(Response::Ask) => "ask",
            Self::Disposition(kind) => disposition::plan(kind).name,
        }
    }
}

pub fn run(forge: &Forge, verb: Verb, id: u64, message: &str, dry_run: bool) -> Result<()> {
    if let Verb::Disposition(_) = verb {
        service::rationale(message)?;
    }
    apply(forge, verb, Item::detect(forge, id)?, message, dry_run)
}

fn apply(forge: &Forge, verb: Verb, item: Item, message: &str, dry_run: bool) -> Result<()> {
    let id = item.id();
    if verb != Verb::Reply {
        item.require_tracked(forge)?;
    }
    match verb {
        Verb::Disposition(kind) => {
            disposition::dispose(forge, &item, kind, message, dry_run)?;
        }
        Verb::Reply => {
            item.preview("reply (status unchanged)", "reply", message);
            if !dry_run {
                verbose!("Posting reply...");
                let reply = item.reply(forge, message)?;
                verbose!("{} Replied to #{id}.", success());
                report_reply(&reply);
            }
        }
        Verb::Start => {
            let transition = item.transition(forge)?;
            if transition.status() == Status::Dismissed {
                bail!(dismissed(item.id()));
            }
            item.found();
            let reopen = transition.may_reopen()?;
            let steps = if reopen {
                start_preview()
            } else {
                reaction_preview(Status::InProgress)
            };
            verbose!("Actions: {steps} (in-progress)");
            if !reopen && item.owner().is_some() {
                write_diagnostic(format_args!(
                    "Note: reopen skipped - {}.",
                    resolution::PRESERVED
                ));
            }
            if !dry_run {
                if reopen {
                    verbose!("Reopening...");
                }
                transition.start().map_err(UpdateError::into_report)?;
                verbose!("{} Marked #{id} as in-progress.", success());
            }
        }
        Verb::Ack => {
            let transition = item.transition(forge)?;
            transition.require_open()?;
            item.found();
            verbose!("Actions: {}", ack_preview());
            if !dry_run {
                verbose!("Updating reaction and completion state...");
                transition.acknowledge()?;
                verbose!("{} Acknowledged #{id}.", success());
            }
        }
        Verb::Respond(response) => {
            let transition = item.transition(forge)?;
            transition.require_open()?;
            let (outcome, preview) = response.outcome();
            let noun = response.noun();
            item.preview(&preview, noun, message);
            if !dry_run {
                let name = verb.name();
                verbose!("Posting {noun}...");
                let reply = item.reply(forge, message)?;
                verbose!("Adding reaction...");
                if let Err(e) = transition.set_reactions(outcome) {
                    bail!(
                        "Warning: {} posted, but status update failed: {e:#}\nDo not repeat {name}; inspect the item in the forge. Finish only the missing steps manually from the intended account: {}\n{}",
                        capital(noun),
                        manual_steps(outcome),
                        reply_reference(&reply)
                    );
                }
                if outcome.done() {
                    verbose!("Applying conversation policy...");
                    if let Err(e) = transition.complete(outcome) {
                        bail!(
                            "Warning: Reply posted and status set to {}, but the conversation state for this outcome is unconfirmed: {e:#}\nDo not repeat {name}. Run '{}'. Check the conversation only in a stable snapshot (exit 0). {}\n{}",
                            outcome.as_str(),
                            resolution::snapshot(&forge.slug, forge.pr),
                            resolution::recovery(outcome),
                            reply_reference(&reply)
                        );
                    }
                }

                if response == Response::Ask {
                    verbose!("{} Asked for clarification on #{id}.", success());
                } else {
                    verbose!("{} Marked #{id} as {}.", success(), outcome.as_str());
                }
                report_reply(&reply);
            }
        }
    }
    if dry_run {
        write_diagnostic(format_args!("Dry run: no changes made."));
    }
    Ok(())
}
