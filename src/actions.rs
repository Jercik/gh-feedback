mod disposition;
mod recovery;
mod resolution;
use crate::{
    forge::{Forge, UpdateError},
    markers,
    model::{self, Inline, PriorReply, ReplyRef, SafeForgejoId, Status, User, ViewerState},
    service::{self, Kind},
    success, write_diagnostic,
};
use anyhow::{Context, Result, bail, ensure};
use recovery::OwnershipCheck;
use resolution::{Completion, REOPEN_FIRST, Start, complete, start_for};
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
            .filter(|(_, c)| c.kind == model::Kind::Reply && ids.get(&c.id) == Some(&root_id))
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
    Comment(Box<model::Issue>, Option<service::Finding>),
}
impl Source {
    fn comment(issue: model::Issue) -> Self {
        let finding = issue.service_finding();
        Self::Comment(Box::new(issue), finding)
    }
}
enum ReplyChannel<'a> {
    Thread(&'a Thread, u64),
    Issue(markers::Subject),
}
struct Item {
    id: SafeForgejoId,
    source: Source,
}
#[cfg(test)]
fn thread_item(
    review: &model::Review,
    records: impl IntoIterator<Item = serde_json::Value>,
    target: u64,
) -> Item {
    let comments = records
        .into_iter()
        .map(|record| Inline::in_review(record, review, "maintainer").unwrap())
        .collect();
    Item {
        id: SafeForgejoId::new(target).unwrap(),
        source: Source::Thread(Thread::find(comments, target).unwrap()),
    }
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
            Source::comment(issue)
        } else {
            let viewer = forge.viewer()?;
            Source::Thread(
                Thread::find(forge.published(&reviews, viewer)?, id).with_context(missing)?,
            )
        };
        let target = match &source {
            Source::Thread(thread) => thread.root().id,
            Source::Review(_) | Source::Comment(..) => id,
        };
        let id = SafeForgejoId::new(target)
            .map_err(|error| anyhow::anyhow!("Invalid inline action target #{error}"))?;
        Ok(Self { id, source })
    }
    fn inline(&self) -> Option<&Inline> {
        match &self.source {
            Source::Thread(thread) => Some(thread.root()),
            _ => None,
        }
    }
    fn service_finding(&self) -> Option<&service::Finding> {
        match &self.source {
            Source::Thread(thread) => thread.root().service_finding.as_ref(),
            Source::Comment(_, finding) => finding.as_ref(),
            Source::Review(_) => None,
        }
    }
    fn confirmed_service_finding(&self, forge: &Forge) -> Result<Option<&service::Finding>> {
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
            Source::Comment(comment, _) => ("comment", &comment.user),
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
            Source::Comment(..) => ReplyChannel::Issue(markers::Subject::Comment),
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
        let Source::Comment(comment, _) = &self.source else {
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

    fn viewer_state(&self, forge: &Forge) -> Result<ViewerState> {
        forge.action_state(self.id(), self.service_finding())
    }

    fn transition<'a>(&'a self, forge: &'a Forge) -> Result<StatusTransition<'a>> {
        let prior = self.viewer_state(forge)?;
        Ok(StatusTransition {
            item: self,
            forge,
            prior,
        })
    }
}

fn verify_unchanged_markers(
    id: u64,
    prior: &ViewerState,
    current: Result<ViewerState>,
    context: &str,
) -> Result<(), UpdateError> {
    let current = current.map_err(UpdateError::Unchanged)?;
    if !prior.same_markers(&current) {
        return Err(UpdateError::Unchanged(anyhow::anyhow!(
            "Status reactions on #{id} changed {context}. Review the current status before retrying."
        )));
    }
    Ok(())
}

struct ReactionChange<'a> {
    forge: &'a Forge,
    id: u64,
    target: &'static str,
    already_present: bool,
    replaced: std::collections::BTreeSet<&'a str>,
}

impl ReactionChange<'_> {
    fn apply(&self) -> Result<(), UpdateError> {
        self.forge.add_reaction(self.id, self.target)?;
        for old in &self.replaced {
            self.forge
                .remove_reaction(self.id, old)
                .map_err(UpdateError::after_write)?;
        }
        Ok(())
    }

    fn restore(&self) -> Result<(), UpdateError> {
        if !self.already_present {
            self.forge.remove_reaction(self.id, self.target)?;
        }
        for old in &self.replaced {
            self.forge.add_reaction(self.id, old)?;
        }
        Ok(())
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
    fn reaction_change(&self, outcome: Status) -> Result<ReactionChange<'_>> {
        let target = outcome
            .reaction()
            .context("No reaction for pending status")?;
        Ok(ReactionChange {
            forge: self.forge,
            id: self.item.id(),
            target,
            already_present: self.prior.reactions.iter().any(|r| r == target),
            replaced: self.prior.replaced(target),
        })
    }

    fn set_reactions(&self, outcome: Status) -> Result<(), UpdateError> {
        self.reaction_change(outcome)?.apply()
    }

    fn verify_target(&self) -> Result<(), UpdateError> {
        if let Some(original) = self.item.inline() {
            resolution::verify_inline_finding(self.forge, original)
                .map_err(UpdateError::Unchanged)?;
        } else {
            let id = self.item.id();
            let current = self
                .forge
                .issue(id)
                .map_err(UpdateError::Unchanged)?
                .and_then(|issue| issue.service_finding());
            let expected = self
                .item
                .service_finding()
                .expect("a disposition requires a confirmed service finding");
            if current.as_ref() != Some(expected) {
                return Err(UpdateError::Unchanged(anyhow::anyhow!(
                    "The review-service finding on comment #{id} changed. Check the original decision and the current comment in Forgejo before retrying."
                )));
            }
        }
        verify_unchanged_markers(
            self.item.id(),
            &self.prior,
            self.item.viewer_state(self.forge),
            "while recording the decision",
        )
    }
    fn complete(&self, intent: Completion) -> Result<(), UpdateError> {
        if let Source::Thread(thread) = &self.item.source {
            complete(self.forge, thread.root(), intent)?;
        }
        Ok(())
    }
    fn acknowledge(&self) -> Result<()> {
        let change = self.reaction_change(Status::Acknowledged)?;
        let result = change.apply().and_then(|()| {
            self.complete(Completion::Settle)
                .map_err(|error| match error {
                    UpdateError::Failed(_) => error.with_failure_guidance(|| {
                        self.item
                            .recovery(recovery::snapshot(self.forge))
                            .ack_failure()
                    }),
                    UpdateError::Unchanged(_) | UpdateError::AccountMismatch(_) => {
                        error.after_write()
                    }
                })
        });
        match result {
            Ok(()) => Ok(()),
            Err(UpdateError::AccountMismatch(error) | UpdateError::Unchanged(error)) => Err(error),
            Err(UpdateError::Failed(error)) => {
                if let Err(rollback) = change.restore() {
                    write_diagnostic(format_args!(
                        "Warning: Could not restore prior reactions after acknowledgement failed: {rollback:#}"
                    ));
                }
                Err(error)
            }
        }
    }
    fn start_plan(&self) -> Result<Start> {
        match &self.item.source {
            Source::Thread(thread) => thread.start(self.forge.viewer()?),
            Source::Review(_) | Source::Comment(..) => Ok(Start::React),
        }
    }

    fn dismiss(&self) -> Result<(), UpdateError> {
        self.verify_target()?;
        self.set_reactions(Status::Dismissed)?;
        if self.item.inline().is_some() {
            let current = self
                .item
                .viewer_state(self.forge)
                .map_err(UpdateError::Failed)?;
            if !current.has_only_status(Status::Dismissed) {
                return Err(UpdateError::Failed(anyhow::anyhow!(
                    "Unexpected status reactions on #{} (status: {}): expected only the dismissal reaction; skipped resolving its conversation. Review the current status before retrying.",
                    self.item.id(),
                    current.status.as_str()
                )));
            }
        }
        Ok(())
    }
    fn reopen(&self, action: Start, origin: ReopenOrigin) -> Result<bool, UpdateError> {
        if let Some(original) = self.item.inline() {
            return resolution::reopen(self.forge, original, action.ownership(), &self.prior)
                .map_err(|error| origin.reopen_error(error));
        }
        if let ReopenOrigin::Recorded = origin {
            self.verify_target()?;
        }
        Ok(false)
    }

    fn mark_in_progress(&self, reopened: bool) -> Result<(), UpdateError> {
        self.set_reactions(Status::InProgress).map_err(|error| {
            if !reopened {
                return error;
            }
            let id = self.item.id();
            error.after_write().map_report(|report| anyhow::anyhow!(
                "Reopened the conversation for #{id}, but could not confirm the reaction update: {report:#}\nCheck your reactions in Forgejo before retrying."
            ))
        })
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
    Kind::Reopened.preview()
}

fn settlement_preview(status: Status) -> String {
    format!("{}; {}", reaction_preview(status), resolution::preview())
}

#[derive(Clone, Copy)]
enum Step<T> {
    Reopen(T),
    MarkInProgress,
    MarkDismissed,
    Resolve,
}

fn reopen_steps<T>(plan: T) -> [Step<T>; 2] {
    [Step::Reopen(plan), Step::MarkInProgress]
}

fn dismissal_steps<T>() -> [Step<T>; 2] {
    [Step::MarkDismissed, Step::Resolve]
}

impl Kind {
    fn steps(self) -> [Step<()>; 2] {
        match self {
            Self::Reopened => reopen_steps(()),
            Self::Dismissed => dismissal_steps(),
        }
    }

    fn preview(self) -> String {
        preview_steps(self.steps(), |(), rest| format!("{REOPEN_FIRST}{rest}"))
    }
}

fn preview_steps<T>(steps: [Step<T>; 2], reopen: impl Fn(T, String) -> String) -> String {
    steps
        .into_iter()
        .rfold(String::new(), |rest, step| match step {
            Step::Reopen(plan) => reopen(plan, rest),
            Step::MarkInProgress => reaction_preview(Status::InProgress) + &rest,
            Step::MarkDismissed => reaction_preview(Status::Dismissed) + &rest,
            Step::Resolve => format!("; {}{rest}", resolution::preview()),
        })
}

struct Prepared<'a, 'b> {
    transition: &'a StatusTransition<'b>,
    steps: [Step<(Start, ReopenOrigin)>; 2],
}

#[derive(Clone, Copy)]
enum ReopenOrigin {
    Start,
    Recorded,
}

impl<'a, 'b> Prepared<'a, 'b> {
    fn start(transition: &'a StatusTransition<'b>) -> Result<Self> {
        Ok(Self {
            transition,
            steps: reopen_steps((
                transition
                    .start_plan()
                    .map_err(|error| OwnershipCheck::Start.refusal(error))?,
                ReopenOrigin::Start,
            )),
        })
    }

    fn preview(&self) -> String {
        preview_steps(self.steps, |(action, _), rest| action.preview(rest))
    }

    fn apply(self) -> Result<(), UpdateError> {
        let mut reopened = false;
        for step in self.steps {
            match step {
                Step::Reopen((action, origin)) => {
                    reopened = self.transition.reopen(action, origin)?
                }
                Step::MarkInProgress => self.transition.mark_in_progress(reopened)?,
                Step::MarkDismissed => self.transition.dismiss()?,
                Step::Resolve => self
                    .transition
                    .complete(Completion::Settle)
                    .map_err(UpdateError::after_write)?,
            }
        }
        Ok(())
    }
}

pub fn ack_preview() -> String {
    settlement_preview(Status::Acknowledged)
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
        let with_effect =
            |status, effect: &str| (status, format!("{}; {effect}", reaction_preview(status)));
        let (status, preview) = match self {
            Self::Agree => {
                let status = Status::Agreed;
                (status, settlement_preview(status))
            }
            Self::Disagree => with_effect(
                Status::Disagreed,
                "leaves its inline conversation, if any, for the reviewer to settle, reopening it only if you resolved it",
            ),
            Self::Ask => with_effect(Status::AwaitingReply, "conversation resolution unchanged"),
        };
        (status, format!("reply, {preview}"))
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
            let prepared = Prepared::start(&transition)?;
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
            let completion = match response {
                Response::Agree => Some(Completion::Settle),
                Response::Ask => None,
                Response::Disagree => Some(Completion::ReopenIfOwned(
                    transition
                        .start_plan()
                        .map_err(|error| OwnershipCheck::Disagree.refusal(error))?
                        .ownership(),
                )),
            };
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
                        "Warning: {} posted, but status update failed: {e:#}\nDo not repeat {name}. Before changing reactions, verify in Forgejo that the item still represents the finding you replied to. Stop if it changed or you cannot tell. Finish only the missing steps manually from the intended account: {}\n{}",
                        capital(noun),
                        item.recovery(recovery::snapshot(forge))
                            .manual_response(outcome, completion),
                        reply_reference(&reply)
                    );
                }
                if let Some(intent) = completion
                    && let Err(e) = transition.complete(intent)
                {
                    bail!(
                        "Warning: Reply posted and status set to {}, but the conversation state for this outcome is unconfirmed: {e:#}\nDo not repeat {name}. Run: {}\nCheck the conversation only in a stable snapshot (exit 0). {}\n{}",
                        outcome.as_str(),
                        recovery::snapshot(forge),
                        recovery::response_recovery(intent, &e),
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
