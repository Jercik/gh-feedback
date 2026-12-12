mod resolution;
use crate::{
    forge::Forge,
    markers,
    model::{self, FindingState, Inline, Status, User},
    service::{self, Kind},
    success,
};
use anyhow::{Context, Result, bail, ensure};
use resolution::{complete, resolver};
use std::collections::HashMap;

pub struct Reply {
    pub id: u64,
    pub url: String,
    pub text: String,
    pub created_at: String,
}

enum Source {
    Thread { comments: Vec<Inline>, index: usize },
    Review(User),
    Comment(User),
}
struct State {
    current: Status,
    reactions: Vec<String>,
}
pub struct Item {
    pub id: u64,
    source: Source,
    state: Option<State>,
}
fn status(forge: &Forge, id: u64, inline: Option<&Inline>) -> Result<State> {
    let viewer = forge.viewer()?;
    let mut reactions = Vec::new();
    for r in forge.reactions(id)? {
        if r.user.login.as_deref() == Some(viewer) && !reactions.contains(&r.content) {
            reactions.push(r.content);
        }
    }
    let finding = FindingState::from_reactions(
        reactions.clone(),
        inline.and_then(Inline::service_finding).is_some(),
    );
    Ok(State {
        current: finding.status.unwrap(),
        reactions,
    })
}
impl Item {
    fn detect(forge: &Forge, id: u64) -> Result<Self> {
        verbose!("Detecting item type for #{id}...");
        let (_, reviews) = forge.reviews(forge.limit()?)?;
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
            Source::Comment(issue.user)
        } else {
            let comments = forge.published(&reviews)?;
            let mut ids = HashMap::new();
            model::inline_roots(comments.iter(), &mut ids);
            let root = ids.get(&id).copied().unwrap_or(id);
            let index = comments
                .iter()
                .position(|c| c.id == root)
                .with_context(missing)?;
            return Ok(Self {
                id: root,
                source: Source::Thread { comments, index },
                state: None,
            });
        };
        Ok(Self {
            id,
            source,
            state: None,
        })
    }
    fn inline(&self) -> Option<&Inline> {
        match &self.source {
            Source::Thread { comments, index } => Some(&comments[*index]),
            _ => None,
        }
    }
    fn owner(&self) -> Option<&User> {
        match &self.source {
            Source::Thread { comments, index } => resolver(comments, &comments[*index]),
            _ => None,
        }
    }
    fn service_finding(&self, forge: &Forge) -> Result<Option<service::Finding>> {
        let Some(comment) = self.inline() else {
            return Ok(None);
        };
        let Some(id) = comment.native_review else {
            return Ok(None);
        };
        let review = forge.review(id)?;
        if !service::is_actions(review.user.id) || review.state == "PENDING" {
            return Ok(None);
        }
        Ok(comment.service_finding())
    }
    fn found(&self) {
        let (kind, user) = match &self.source {
            Source::Thread { comments, index } => ("thread", &comments[*index].user),
            Source::Review(u) => ("review", u),
            Source::Comment(u) => ("comment", u),
        };
        verbose!("Found {kind} #{} by @{}", self.id, user.author());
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
    pub fn preview(&self, actions: &str, noun: &str, message: &str) {
        self.found();
        verbose!(
            "{}:\n---\n{message}\n---\n\nActions: {actions}",
            capital(noun)
        );
    }
    pub fn reply(&self, forge: &Forge, message: &str) -> Result<Reply> {
        let (review, body) = if let Some(c) = self.inline()
            && let Some(review) = c.thread_review()
        {
            (Some(review), c.thread_body(message))
        } else {
            let noun = match self.source {
                Source::Thread { .. } => "review comment",
                Source::Review(_) => "review",
                Source::Comment(_) => "comment",
            };
            (None, markers::issue_body(noun, self.id, message))
        };
        let (id, url) = forge.post_reply(review, body)?;
        Ok(Reply {
            id,
            url,
            text: message.to_owned(),
            created_at: String::new(),
        })
    }
    pub fn own_replies(&self, forge: &Forge) -> Result<Vec<Reply>> {
        let Source::Thread { comments, index } = &self.source else {
            bail!("Expected an inline finding");
        };
        if comments[*index].thread_review().is_some() {
            let mut ids = HashMap::new();
            model::inline_roots(comments.iter(), &mut ids);
            let mut replies: Vec<_> = comments
                .iter()
                .filter(|c| c.id != self.id && ids.get(&c.id) == Some(&self.id))
                .map(|c| Reply {
                    id: c.id,
                    url: c.html_url.clone().unwrap_or_default(),
                    text: markers::strip_thread(&c.body).to_owned(),
                    created_at: c.created_at.clone().unwrap_or_default(),
                })
                .collect();
            replies.sort_by_key(|r| r.id);
            return Ok(replies);
        }
        let viewer = forge.viewer()?;
        Ok(forge
            .issues()?
            .into_iter()
            .filter(|c| {
                c.user.login.as_deref() == Some(viewer) && markers::issue(&c.body) == Some(self.id)
            })
            .map(|c| Reply {
                id: c.id,
                url: c.html_url.unwrap_or_default(),
                text: markers::strip_issue(&c.body).to_owned(),
                created_at: c.created_at.unwrap_or_default(),
            })
            .collect())
    }
    fn prior(&self) -> Result<&State> {
        self.state.as_ref().context("Current status was not read")
    }
    fn change(&self, forge: &Forge, outcome: Status) -> Result<()> {
        let state = self.prior()?;
        let new = outcome
            .reaction()
            .context("No reaction for pending status")?;
        forge.react(self.id, new, true)?;
        for old in state.replaced(new) {
            forge.react(self.id, old, false)?;
        }
        Ok(())
    }
    fn restore(&self, forge: &Forge) -> Result<()> {
        let state = self.prior()?;
        if !state.reactions.iter().any(|r| r == "rocket") {
            forge.react(self.id, "rocket", false)?;
        }
        for old in state.replaced("rocket") {
            forge.react(self.id, old, true)?;
        }
        Ok(())
    }
    fn complete(&self, forge: &Forge, outcome: Status) -> Result<()> {
        if self.inline().is_some() {
            complete(forge, self.id, outcome)?;
        }
        Ok(())
    }
    fn may_reopen(&self, forge: &Forge) -> Result<bool> {
        Ok(self.owner().and_then(|u| u.login.as_deref()) == Some(forge.viewer()?))
    }
    fn start(&self, forge: &Forge) -> Result<()> {
        if self.may_reopen(forge)? {
            self.complete(forge, Status::InProgress)?;
        }
        self.change(forge, Status::InProgress)
    }
    pub fn finish(&self, forge: &Forge, kind: Kind) -> Result<()> {
        match kind {
            Kind::Dismissed => {
                self.change(forge, Status::Dismissed)?;
                self.complete(forge, Status::Dismissed)
            }
            Kind::Reopened => self.start(forge),
        }
    }
    fn acknowledge(&self, forge: &Forge) -> Result<()> {
        if let Err(error) = self
            .change(forge, Status::Acknowledged)
            .and_then(|()| self.complete(forge, Status::Acknowledged))
        {
            if let Err(rollback) = self.restore(forge) {
                eprintln!(
                    "Warning: Could not restore prior reactions after completion failed: {rollback:#}"
                );
            }
            return Err(error);
        }
        Ok(())
    }
}
impl State {
    fn replaced<'a>(&'a self, new: &'a str) -> impl Iterator<Item = &'a str> {
        self.reactions.iter().map(String::as_str).filter(move |r| {
            *r != new && matches!(*r, "eyes" | "+1" | "-1" | "rocket" | "hooray" | "confused")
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
fn refusal(id: u64, status: Status) -> String {
    let hint = if status == Status::Dismissed {
        "Use 'reopen' to reconsider the dismissal before changing status."
    } else {
        "Use 'start' first to re-open it before changing status."
    };
    format!(
        "Error: Item #{id} is already \"{}\". {hint}",
        status.as_str()
    )
}
fn dispose(forge: &Forge, mut item: Item, kind: Kind, message: &str, dry_run: bool) -> Result<()> {
    let id = item.id;
    let not_dismissed = || {
        format!(
            "Error: Item #{id} is not dismissed; 'reopen' reconsiders a dismissal. Use 'start' for other items."
        )
    };
    let finding = item.service_finding(forge)?.with_context(|| match kind {
        Kind::Dismissed => format!("Error: #{id} is not a review-service finding; use 'disagree'."),
        Kind::Reopened => not_dismissed(),
    })?;
    let state = status(forge, id, item.inline())?;
    let only_recorded = match (kind, state.current) {
        (Kind::Dismissed, Status::Dismissed) => Some(format!(
            "Error: Item #{id} is already \"dismissed\". Use 'reopen' to reconsider it."
        )),
        (Kind::Dismissed, s) if s.done() => bail!(refusal(id, s)),
        (Kind::Reopened, Status::Dismissed) => None,
        (Kind::Reopened, s) if s.done() => bail!(not_dismissed()),
        (Kind::Reopened, _) => Some(not_dismissed()),
        _ => None,
    };
    item.state = Some(state);
    service::dispose(forge, &item, finding, kind, message, dry_run, only_recorded)
}
pub const RESOLVE: &str = "resolves its inline conversation, if any, once every item in it is agreed, acknowledged, or dismissed";
pub const DISAGREE: &str = "reply + thumbs_down; leaves its inline conversation, if any, for the reviewer to settle, reopening it only if you resolved it";
pub fn run(forge: &Forge, verb: &str, id: u64, message: &str, dry_run: bool) -> Result<()> {
    let disposition = match verb {
        "dismiss" => Some(Kind::Dismissed),
        "reopen" => Some(Kind::Reopened),
        _ => None,
    };
    if disposition.is_some() {
        service::rationale(message)?;
    }
    let mut item = Item::detect(forge, id)?;
    if let Some(kind) = disposition {
        return dispose(forge, item, kind, message, dry_run);
    }
    if verb != "reply" {
        let state = status(forge, item.id, item.inline())?;
        if verb == "start" {
            if state.current == Status::Dismissed && item.service_finding(forge)?.is_some() {
                bail!(
                    "Error: Item #{} is dismissed with the review service. Use 'reopen {} -m <why>' to reconsider it.",
                    item.id,
                    item.id
                );
            }
        } else if state.current.done() {
            bail!(refusal(item.id, state.current));
        }
        item.state = Some(state);
    }
    match verb {
        "start" => {
            item.found();
            if item.may_reopen(forge)? {
                verbose!("Actions: reopen + eyes reaction (in-progress)");
            } else {
                verbose!("Action: add eyes reaction (in-progress)");
                if item.owner().is_some() {
                    eprintln!("Note: reopen skipped - {}.", resolution::PRESERVED);
                }
            }
        }
        "ack" => {
            item.found();
            verbose!("Actions: rocket; {RESOLVE}");
        }
        "reply" => item.preview("reply (status unchanged)", "reply", message),
        "agree" => item.preview(&format!("reply + thumbs_up; {RESOLVE}"), "reply", message),
        "disagree" => item.preview(DISAGREE, "reply", message),
        "ask" => item.preview("reply + confused (item stays open)", "question", message),
        _ => bail!("Unknown command {verb}"),
    }
    if dry_run {
        eprintln!("Dry run: no changes made.");
        return Ok(());
    }
    if verb == "start" {
        if item.may_reopen(forge)? {
            verbose!("Reopening...");
        }
        item.start(forge)?;
        verbose!("{} Marked #{id} as in-progress.", success());
    } else if verb == "ack" {
        verbose!("Updating reaction and completion state...");
        item.acknowledge(forge)?;
        verbose!("{} Acknowledged #{id}.", success());
    } else {
        let noun = if verb == "ask" { "question" } else { "reply" };
        verbose!("Posting {noun}...");
        let reply = item.reply(forge, message)?;
        let outcome = match verb {
            "agree" => Some(Status::Agreed),
            "disagree" => Some(Status::Disagreed),
            "ask" => Some(Status::AwaitingReply),
            _ => None,
        };
        if let Some(outcome) = outcome {
            verbose!("Adding reaction...");
            if let Err(e) = item.change(forge, outcome) {
                bail!(
                    "Warning: {} posted, but status update failed: {e:#}\nDo not repeat {verb}; inspect the item in the forge and complete its missing status changes manually.\nReply URL: {}",
                    capital(noun),
                    reply.url
                );
            }
            if outcome.done() {
                verbose!("Applying conversation policy...");
                if let Err(e) = item.complete(forge, outcome) {
                    bail!(
                        "Warning: Reply posted and status set to {}, but the conversation state for this outcome is unconfirmed: {e:#}\nDo not repeat {verb}; inspect the item in the forge and retry only its expected conversation transition if needed.\nReply URL: {}",
                        outcome.as_str(),
                        reply.url
                    );
                }
            }
        }
        match verb {
            "ask" => verbose!("{} Asked for clarification on #{id}.", success()),
            "reply" => verbose!("{} Replied to #{id}.", success()),
            _ => verbose!("{} Marked #{id} as {verb}d.", success()),
        }
        println!("{}", reply.url);
    }
    Ok(())
}
