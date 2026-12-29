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
use resolution::{REOPEN_FIRST, Start, complete, start_for};
use std::{io, os::fd::AsFd};

struct Thread {
    comments: Vec<Inline>,
    root: usize,
    replies: Vec<usize>,
}
impl Thread {
    fn find(comments: Vec<Inline>, id: u64) -> Option<Self> {
        let ids = model::inline_roots(comments.iter());
        let root_id = ids.get(&id).copied().unwrap_or(id);
        let root = comments.iter().position(|c| c.id == root_id)?;
        let replies = comments
            .iter()
            .enumerate()
            .filter(|(index, c)| {
                *index != root && c.kind == model::Kind::Reply && ids.get(&c.id) == Some(&root_id)
            })
            .map(|(index, _)| index)
            .collect();
        Some(Self {
            comments,
            root,
            replies,
        })
    }
    fn root(&self) -> &Inline {
        self.comments
            .get(self.root)
            .expect("the root was located in this immutable listing")
    }
    fn replies(&self) -> impl Iterator<Item = &Inline> {
        self.replies.iter().map(|&index| {
            self.comments
                .get(index)
                .expect("reply positions refer to the same immutable listing")
        })
    }
    fn start(&self, viewer: &str) -> Result<Start> {
        start_for(&self.comments, self.root().id, viewer)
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
            let viewer = forge.viewer()?;
            Source::Thread(
                Thread::find(forge.published(&reviews, viewer)?, id).with_context(missing)?,
            )
        };
        let target = match &source {
            Source::Thread(thread) => thread.root().id,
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
            Source::Thread(thread) => Some(thread.root()),
            _ => None,
        }
    }
    fn service_finding(&self) -> Option<service::Finding> {
        match &self.source {
            Source::Thread(thread) => thread.root().service_finding.clone(),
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
            forge.published_actions_review(id)?;
        }
        Ok(finding)
    }
    fn found(&self) {
        let (kind, user) = match &self.source {
            Source::Thread(thread) => ("thread", &thread.root().user),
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
            Source::Thread(thread) => match thread.root().thread_review() {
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
                (Some(review), thread.root().thread_body(message))
            }
            ReplyChannel::Issue(subject) => (None, subject.reply(self.id(), message)),
        };
        forge.post_reply(review, body)
    }
    fn own_replies(&self, forge: &Forge) -> Result<Vec<PriorReply>> {
        if let ReplyChannel::Thread(thread, _) = self.reply_channel() {
            return thread
                .replies()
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
        self.forge.add_reaction(self.item.id(), new)?;
        for old in self.prior.replaced(new) {
            self.forge
                .remove_reaction(self.item.id(), old)
                .map_err(UpdateError::after_write)?;
        }
        Ok(())
    }
    fn restore(&self) -> Result<(), UpdateError> {
        let added = Status::ACK_REACTION;
        if !self.prior.reactions.iter().any(|r| r == added) {
            self.forge.remove_reaction(self.item.id(), added)?;
        }
        for old in self.prior.replaced(added) {
            self.forge.add_reaction(self.item.id(), old)?;
        }
        Ok(())
    }
    fn verify_unchanged_markers(&self, context: &str) -> Result<(), UpdateError> {
        let current = ViewerState::for_viewer(
            self.forge
                .required_reactions(self.item.id())
                .map_err(UpdateError::Unchanged)?,
            self.forge.viewer().map_err(UpdateError::Unchanged)?,
            self.item.service_finding().is_some(),
        );
        if !self.prior.same_markers(&current) {
            return Err(UpdateError::Unchanged(anyhow::anyhow!(
                "Status reactions on #{} changed {context}. Review the current status before retrying.",
                self.item.id()
            )));
        }
        Ok(())
    }
    fn complete(&self, outcome: Status) -> Result<(), UpdateError> {
        if let Source::Thread(thread) = &self.item.source {
            let previous = if outcome == Status::Disagreed {
                Some(
                    thread
                        .start(self.forge.viewer().map_err(UpdateError::Unchanged)?)
                        .map_err(UpdateError::Unchanged)?,
                )
            } else {
                None
            };
            complete(self.forge, thread.root(), outcome, previous)?;
        }
        Ok(())
    }
    fn acknowledge(&self) -> Result<()> {
        match ACK.prepare(self)?.apply() {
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

fn manual_steps(status: Status, item: &Item) -> String {
    let inline = item.inline().is_some();
    let others = status.other_reactions().collect::<Vec<_>>().join(", ");
    let prefix = if inline && status == Status::InProgress {
        REOPEN_FIRST
    } else {
        ""
    };
    let steps = format!(
        "{prefix}{}. Remove your other status reactions ({others}).",
        add_reaction(status)
    );
    if inline && status.done() {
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

    fn prepare<'a, 'b>(&self, transition: &'a StatusTransition<'b>) -> Result<Prepared<'a, 'b>> {
        Ok(match self {
            Self::Start => {
                let action = match &transition.item.source {
                    Source::Thread(thread) => thread.start(transition.forge.viewer()?)?,
                    Source::Review(_) | Source::Comment(_) => Start::React,
                };
                Prepared::Start(transition, action)
            }
            Self::Settle(status) => Prepared::Settle(transition, *status),
        })
    }
}

fn settlement_error(error: UpdateError, status: Status, forge: &Forge, id: u64) -> UpdateError {
    match error {
        UpdateError::Failed(error) if status == Status::Acknowledged => UpdateError::Failed(
            anyhow::anyhow!("{error:#}\n{}", resolution::ack_recovery(id, forge)),
        ),
        other @ (UpdateError::Failed(_)
        | UpdateError::Unchanged(_)
        | UpdateError::AccountMismatch(_)) => other.after_write(),
    }
}

enum Prepared<'a, 'b> {
    Start(&'a StatusTransition<'b>, Start),
    Settle(&'a StatusTransition<'b>, Status),
}

impl Prepared<'_, '_> {
    fn preview(&self) -> String {
        match self {
            Self::Start(_, action) => action.preview(reaction_preview(Status::InProgress)),
            Self::Settle(_, status) => Finish::Settle(*status).preview(),
        }
    }
    fn apply_decision(self, finding: &service::Finding) -> Result<(), UpdateError> {
        let (Self::Start(transition, _) | Self::Settle(transition, _)) = &self;
        let item = transition.item;
        let id = item.id();
        let forge = transition.forge;
        if item.inline().is_none() {
            let current = forge
                .issue(id)
                .map_err(UpdateError::Unchanged)?
                .and_then(|issue| issue.service_finding());
            if current.as_ref() != Some(finding) {
                return Err(UpdateError::Unchanged(anyhow::anyhow!(
                    "The review-service finding on comment #{id} changed. Check the original decision and the current comment in Forgejo before retrying."
                )));
            }
            transition.verify_unchanged_markers("while recording the decision")?;
        }
        self.apply()
    }
    fn apply(self) -> Result<(), UpdateError> {
        match self {
            Self::Start(transition, action) => {
                let reopened_id = if let Some(original) = transition.item.inline() {
                    let reopened = resolution::reopen(
                        transition.forge,
                        original,
                        action,
                        &transition.prior,
                    )
                    .map_err(|error| match error {
                        UpdateError::Failed(report) => UpdateError::Failed(anyhow::anyhow!(
                            "{report:#}\nThe conversation may already be open. Verify the anchor and resolver in Forgejo before retrying."
                        )),
                        other => other,
                    })?;
                    reopened.then_some(original.id)
                } else {
                    None
                };
                transition.set_reactions(Status::InProgress).map_err(|error| {
                    let Some(id) = reopened_id else {
                        return error;
                    };
                    let report = anyhow::anyhow!(
                        "Reopened the conversation for #{id}, but the reaction update did not complete: {error:#}\nCheck your reactions in Forgejo before retrying."
                    );
                    match error {
                        UpdateError::AccountMismatch(_) => UpdateError::AccountMismatch(report),
                        UpdateError::Failed(_) | UpdateError::Unchanged(_) => UpdateError::Failed(report),
                    }
                })
            }
            Self::Settle(transition, status) => {
                if status == Status::Dismissed
                    && let Some(original) = transition.item.inline()
                {
                    resolution::confirm_dismissal(transition.forge, original)
                        .map_err(UpdateError::Unchanged)?;
                    transition.verify_unchanged_markers("while recording the decision")?;
                }
                transition.set_reactions(status)?;
                if status == Status::Dismissed && transition.item.inline().is_some() {
                    let current = ViewerState::for_viewer(
                        transition
                            .forge
                            .required_reactions(transition.item.id())
                            .map_err(UpdateError::Failed)?,
                        transition.forge.viewer().map_err(UpdateError::Failed)?,
                        transition.item.service_finding().is_some(),
                    );
                    if !current.status.settled() {
                        return Err(UpdateError::Failed(anyhow::anyhow!(
                            "Status reactions on #{} are now \"{}\" instead of settled; skipped resolving its conversation. Review the current status before retrying.",
                            transition.item.id(),
                            current.status.as_str()
                        )));
                    }
                }
                transition.complete(status).map_err(|error| {
                    settlement_error(error, status, transition.forge, transition.item.id())
                })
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
            disposition::dispose(forge, &item, kind, message, dry_run, || {
                service::Service::connect(&forge.host, &forge.slug)
            })?;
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
            let prepared = Finish::Start.prepare(&transition)?;
            verbose!("Actions: {} (in-progress)", prepared.preview());
            if !dry_run {
                prepared.apply().map_err(UpdateError::into_report)?;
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
            if response == Response::Disagree
                && let Source::Thread(thread) = &item.source
            {
                thread.start(forge.viewer()?)?;
            }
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
                        manual_steps(outcome, &item),
                        reply_reference(&reply)
                    );
                }
                if let Err(e) = transition.complete(outcome) {
                    bail!(
                        "Warning: Reply posted and status set to {}, but the conversation state for this outcome is unconfirmed: {e:#}\nDo not repeat {name}. Run: {}\nCheck the conversation only in a stable snapshot (exit 0). {}\n{}",
                        outcome.as_str(),
                        resolution::snapshot(forge),
                        resolution::response_recovery(outcome, &e),
                        reply_reference(&reply)
                    );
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
