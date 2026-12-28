use anyhow::{Result, bail, ensure};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::{HashMap, HashSet};
mod conversation;
pub use conversation::{First, Matches, groups};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Status {
    Pending,
    InProgress,
    AwaitingReply,
    Agreed,
    Disagreed,
    Acknowledged,
    Dismissed,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::InProgress => "in-progress",
            Self::AwaitingReply => "awaiting-reply",
            Self::Agreed => "agreed",
            Self::Disagreed => "disagreed",
            Self::Acknowledged => "acknowledged",
            Self::Dismissed => "dismissed",
        }
    }
    pub fn done(self) -> bool {
        self.settled() || self == Self::Disagreed
    }
    pub const SETTLED: [Self; 3] = [Self::Agreed, Self::Acknowledged, Self::Dismissed];
    pub fn settled(self) -> bool {
        Self::SETTLED.contains(&self)
    }
    pub const ACK_REACTION: &str = "rocket";
    const REACTIONS: [(Self, &'static str); 6] = [
        (Self::InProgress, "eyes"),
        (Self::AwaitingReply, "confused"),
        (Self::Agreed, "+1"),
        (Self::Disagreed, "-1"),
        (Self::Acknowledged, Self::ACK_REACTION),
        (Self::Dismissed, "hooray"),
    ];
    pub fn reaction(self) -> Option<&'static str> {
        Self::REACTIONS
            .iter()
            .find(|(status, _)| *status == self)
            .map(|(_, name)| *name)
    }
    pub fn other_reactions(self) -> impl Iterator<Item = &'static str> {
        Self::REACTIONS
            .into_iter()
            .filter_map(move |(status, reaction)| (status != self).then_some(reaction))
    }
    pub fn owns_reaction(name: &str) -> bool {
        Self::REACTIONS
            .iter()
            .any(|(_, candidate)| name == *candidate)
    }
}

// Serde's struct decoder also accepts positional arrays. Use the remote
// derive for the fields and require an object at the Deserialize boundary.
macro_rules! object_record {
    (serialize $message:literal; $(#[$attr:meta])* $vis:vis struct $record:ident $fields:tt) => {
        object_record!($message; #[derive(serde::Serialize)] $(#[$attr])* $vis struct $record $fields);
        impl serde::Serialize for $record {
            fn serialize<S: serde::Serializer>(&self, output: S) -> Result<S::Ok, S::Error> {
                Self::serialize(self, output)
            }
        }
    };
    ($message:literal; $(#[$attr:meta])* $vis:vis struct $record:ident $fields:tt) => {
        #[derive(serde::Deserialize)]
        #[serde(remote = "Self")]
        $(#[$attr])*
        $vis struct $record $fields
        impl<'de> serde::Deserialize<'de> for $record {
            fn deserialize<D: serde::Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
                struct Object;
                impl<'de> serde::de::Visitor<'de> for Object {
                    type Value = $record;
                    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                        f.write_str($message.trim_start_matches("expected "))
                    }
                    fn visit_map<A: serde::de::MapAccess<'de>>(
                        self,
                        map: A,
                    ) -> Result<$record, A::Error> {
                        $record::deserialize(serde::de::value::MapAccessDeserializer::new(map))
                    }
                    fn visit_seq<A: serde::de::SeqAccess<'de>>(
                        self,
                        _seq: A,
                    ) -> Result<$record, A::Error> {
                        Err(serde::de::Error::custom($message))
                    }
                }
                input.deserialize_any(Object)
            }
        }
    };
}
pub(crate) use object_record;

object_record! {
    serialize "expected a user object or null";
    #[derive(Default, Debug, Clone, PartialEq, Eq)]
    pub struct User {
        pub id: Option<i64>,
        #[serde(deserialize_with = "login")]
        pub login: Option<String>,
    }
}
fn login<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    String::deserialize(d).map(Some)
}
impl User {
    pub fn identifiable(&self) -> bool {
        self.login.as_deref().is_some_and(crate::tools::valid_login)
    }
    pub fn author(&self) -> &str {
        self.login.as_deref().unwrap_or("ghost")
    }
    pub const IGNORED_LOGIN: &str = "vercel";
    pub fn ignored(&self) -> bool {
        self.login.as_deref() == Some(Self::IGNORED_LOGIN)
    }
}
pub fn nullable<'de, D: Deserializer<'de>, T: Deserialize<'de> + Default>(
    d: D,
) -> Result<T, D::Error> {
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}
pub const MAX_SAFE: u64 = 9_007_199_254_740_991;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ActionId(u64);

impl ActionId {
    pub const fn new(id: u64) -> Option<Self> {
        if id > 0 && id <= MAX_SAFE {
            Some(Self(id))
        } else {
            None
        }
    }

    pub fn get(self) -> u64 {
        self.0
    }

    pub fn expected() -> String {
        format!("expected 1..={MAX_SAFE}")
    }
}

pub struct ReplyRef {
    id: ActionId,
    url: Option<String>,
}

#[derive(Debug)]
pub struct InvalidReply {
    id: Option<u64>,
    url: Option<String>,
}

impl std::fmt::Display for InvalidReply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.id {
            None => write!(f, "missing or invalid reply ID"),
            Some(id) => write!(f, "invalid reply ID {id}"),
        }?;
        write!(f, " ({})", ActionId::expected())?;
        if let Some(url) = &self.url {
            write!(f, " at {url}")?;
        }
        Ok(())
    }
}

impl std::error::Error for InvalidReply {}

impl ReplyRef {
    pub fn new(id: impl Into<Option<u64>>, url: Option<String>) -> Result<Self, InvalidReply> {
        let url = url.filter(|url| !url.trim().is_empty());
        let id = id.into();
        match id.and_then(ActionId::new) {
            Some(id) => Ok(Self { id, url }),
            None => Err(InvalidReply { id, url }),
        }
    }

    pub fn id(&self) -> u64 {
        self.id.get()
    }

    pub fn url(&self) -> Option<&str> {
        self.url.as_deref()
    }
}

pub struct PriorReply {
    pub reference: ReplyRef,
    pub text: String,
    pub created_at: Option<String>,
}

object_record! {
    "expected a reaction object";
    #[derive(Debug)]
    pub struct Reaction {
        pub content: String,
        #[serde(default, deserialize_with = "nullable")]
        pub user: User,
    }
}
#[derive(Debug, Default, PartialEq, Eq, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct FindingState {
    pub viewer_reactions: Option<Vec<String>>,
    pub status: Option<Status>,
    pub conflicting_final_reactions: bool,
}
#[derive(Debug, Default, PartialEq, Eq, Serialize, Clone, Copy)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    #[default]
    Finding,
    Reply,
}
object_record! {
    serialize "expected an issue comment object";
    #[derive(Debug, Default, PartialEq, Eq, Clone)]
    #[serde(rename_all(serialize = "camelCase"))]
    pub struct Issue {
        pub id: u64,
        #[serde(skip_deserializing)]
        pub kind: Kind,
        #[serde(skip_deserializing)]
        pub reply_to: Option<u64>,
        #[serde(default, deserialize_with = "nullable")]
        pub user: User,
        #[serde(default, deserialize_with = "nullable")]
        pub body: String,
        pub created_at: Option<String>,
        pub updated_at: Option<String>,
        pub html_url: Option<String>,
        #[serde(skip_serializing)]
        pub pull_request_url: Option<String>,
        #[serde(skip_serializing)]
        pub issue_url: Option<String>,
        #[serde(flatten, skip_deserializing)]
        pub finding: FindingState,
    }
}
object_record! {
    serialize "expected a review object";
    #[derive(Debug, Default, PartialEq, Eq, Clone)]
    #[serde(rename_all(serialize = "camelCase"))]
    pub struct Review {
        pub id: u64,
        pub state: String,
        #[serde(skip_deserializing)]
        pub unpublished: bool,
        #[serde(default, deserialize_with = "nullable")]
        pub user: User,
        #[serde(default, deserialize_with = "nullable")]
        pub body: String,
        pub submitted_at: Option<String>,
        pub commit_id: Option<String>,
        pub html_url: Option<String>,
        #[serde(skip_deserializing)]
        pub backing_comment_id: Option<u64>,
        #[serde(flatten, skip_deserializing)]
        pub finding: FindingState,
    }
}
impl Review {
    pub fn is_item(&self) -> bool {
        !self.unpublished && !crate::markers::trim_text(&self.body).is_empty()
    }
}
#[derive(Debug, Default, PartialEq, Eq, Serialize, Clone, Copy)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    New,
    Old,
    #[default]
    Zero,
}
#[derive(Debug, Default, PartialEq, Eq, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Inline {
    pub id: u64,
    pub kind: Kind,
    pub reply_to: Option<u64>,
    pub user: User,
    pub body: String,
    pub created_at: Option<String>,
    pub path: String,
    pub position: i64,
    pub original_position: i64,
    pub extra_lines_count: i64,
    pub side: Side,
    pub display_line: i64,
    pub pull_request_review_id: u64,
    pub html_url: Option<String>,
    pub resolver: Option<ConfirmedResolver>,
    #[serde(flatten)]
    pub finding: FindingState,
    #[serde(skip)]
    pub native_line: Option<i64>,
    #[serde(skip)]
    pub native_review: Option<u64>,
    #[serde(skip)]
    pub service_finding: Option<crate::service::Finding>,
}
pub enum ReviewLine {
    New(i64),
    Old(i64),
}
impl ReviewLine {
    fn select(position: i64, original: i64) -> Option<Self> {
        if position > 0 {
            Some(Self::New(position))
        } else if original > 0 {
            Some(Self::Old(original))
        } else {
            None
        }
    }
}
impl Inline {
    pub fn review_line(&self) -> Option<ReviewLine> {
        ReviewLine::select(self.position, self.original_position)
    }
    pub fn file_line(&self) -> Option<i64> {
        let (ReviewLine::New(start) | ReviewLine::Old(start)) = self.review_line()?;
        let line = (start + self.extra_lines_count).abs();
        (line != 0).then_some(line)
    }
}
#[derive(Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Conversation {
    pub review_id: u64,
    pub path: String,
    pub side: Side,
    pub display_line: i64,
    pub anchor_id: u64,
    pub resolver: Option<User>,
    pub comments: Vec<Inline>,
}
#[derive(Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Reviews {
    pub total_count: u64,
    pub distinct_count: usize,
    pub count_gap: i64,
    pub records: Vec<Review>,
}
#[derive(Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Issues {
    pub total_count: u64,
    pub records: Vec<Issue>,
}
#[derive(Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Comments {
    pub reviews: Reviews,
    pub issue_comments: Issues,
    pub conversations: Vec<Conversation>,
    pub unpublished_inline_comments: Vec<Inline>,
}
object_record! {
    serialize "expected a pull request object";
    #[derive(Debug, PartialEq, Eq, Default)]
    pub struct Pull {
        pub number: u64,
        pub html_url: String,
        pub state: String,
        pub title: String,
        #[serde(default, deserialize_with = "nullable")]
        pub body: String,
        #[serde(
            default,
            deserialize_with = "present",
            skip_serializing_if = "Option::is_none"
        )]
        pub user: Option<Option<PullUser>>,
        #[serde(
            default,
            deserialize_with = "present",
            skip_serializing_if = "Option::is_none"
        )]
        pub head: Option<Option<Head>>,
        #[serde(
            default,
            deserialize_with = "present",
            skip_serializing_if = "Option::is_none"
        )]
        pub base: Option<Option<Base>>,
        #[serde(
            default,
            deserialize_with = "present",
            skip_serializing_if = "Option::is_none"
        )]
        pub draft: Option<Option<bool>>,
    }
}
fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}
object_record! {
    serialize "expected a pull request author object";
    #[derive(Debug, PartialEq, Eq)]
    pub struct PullUser {
        #[serde(
            default,
            deserialize_with = "present",
            skip_serializing_if = "Option::is_none"
        )]
        id: Option<Option<i64>>,
        login: String,
    }
}
object_record! {
    serialize "expected a pull request head object";
    #[derive(Debug, PartialEq, Eq)]
    pub struct Head {
        pub r#ref: String,
        sha: String,
        #[serde(
            default,
            deserialize_with = "present",
            skip_serializing_if = "Option::is_none"
        )]
        pub repo: Option<Option<Repo>>,
    }
}
object_record! {
    serialize "expected a repository object";
    #[derive(Debug, PartialEq, Eq)]
    pub struct Repo {
        pub full_name: String,
    }
}
object_record! {
    serialize "expected a pull request base object";
    #[derive(Debug, PartialEq, Eq)]
    pub struct Base {
        r#ref: String,
    }
}
#[derive(Debug, Serialize)]
pub struct Snapshot {
    pub schema: &'static str,
    pub version: u8,
    pub host: String,
    pub slug: String,
    pub pr: u64,
    pub viewer: String,
    pub limit: u64,
    pub stable: bool,
    pub diagnostics: Vec<String>,
    #[serde(flatten)]
    pub comments: Comments,
    pub pull: Pull,
}

pub struct ViewerState {
    pub status: Status,
    pub reactions: Vec<String>,
    conflicting_final_reactions: bool,
}

impl From<ViewerState> for FindingState {
    fn from(feedback: ViewerState) -> Self {
        Self {
            status: Some(feedback.status),
            viewer_reactions: Some(feedback.reactions),
            conflicting_final_reactions: feedback.conflicting_final_reactions,
        }
    }
}

impl FindingState {
    pub fn summary_status(&self) -> Status {
        self.status.unwrap_or(Status::Pending)
    }
}

impl ViewerState {
    pub fn same_markers(&self, other: &Self) -> bool {
        fn markers(state: &ViewerState) -> impl Iterator<Item = &String> {
            state
                .reactions
                .iter()
                .filter(|name| Status::owns_reaction(name))
        }
        markers(self).eq(markers(other))
    }
    pub fn replaced(&self, new: &str) -> std::collections::BTreeSet<&str> {
        self.reactions
            .iter()
            .map(String::as_str)
            .filter(|r| *r != new && Status::owns_reaction(r))
            .collect()
    }

    pub fn for_viewer(reactions: Vec<Reaction>, viewer: &str, dismissible: bool) -> Self {
        let mut contents: Vec<_> = reactions
            .into_iter()
            .filter(|r| r.user.login.as_deref() == Some(viewer))
            .map(|r| r.content)
            .collect();
        contents.sort();
        Self::from_reactions(contents, dismissible)
    }
    fn from_reactions(contents: Vec<String>, dismissible: bool) -> Self {
        use Status::*;
        let has = |s: Status| contents.iter().any(|r| Some(r.as_str()) == s.reaction());
        let mut finals = Status::REACTIONS
            .into_iter()
            .map(|(status, _)| status)
            .filter(|s| s.done() && (*s != Dismissed || dismissible) && has(*s));
        let status = finals.next().unwrap_or_else(|| {
            if has(AwaitingReply) {
                AwaitingReply
            } else if has(InProgress) {
                InProgress
            } else {
                Pending
            }
        });
        let conflict = finals.next().is_some();
        Self {
            reactions: contents,
            status: if conflict { InProgress } else { status },
            conflicting_final_reactions: conflict,
        }
    }
}

impl Review {
    pub fn is_published_actions_review(&self) -> bool {
        self.state != "PENDING" && crate::service::is_actions(self.user.id)
    }

    pub fn normalize(&mut self) {
        self.unpublished = self.state == "PENDING";
        if !self.unpublished {
            self.backing_comment_id = self.anchor();
        }
    }
    pub fn anchor(&self) -> Option<u64> {
        self.html_url
            .as_deref()
            .and_then(|s| s.rsplit_once("#issuecomment-"))
            .map(|(_, n)| n)
            .filter(|n| n.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|n| n.parse().ok())
            .and_then(ActionId::new)
            .map(ActionId::get)
    }
}

object_record! {
    "expected a comment object";
    struct RawInline {
        id: u64,
        #[serde(default, deserialize_with = "nullable")]
        user: User,
        #[serde(default, deserialize_with = "nullable")]
        body: String,
        #[serde(default, deserialize_with = "nullable")]
        path: String,
        position: Option<i32>,
        original_position: Option<i32>,
        extra_lines_count: Option<i32>,
        created_at: Option<String>,
        pull_request_review_id: Option<u64>,
        html_url: Option<String>,
        #[serde(default, deserialize_with = "present")]
        resolver: Option<ConfirmedResolver>,
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum ConfirmedResolver {
    Resolved(User),
    Open,
}

impl<'de> Deserialize<'de> for ConfirmedResolver {
    fn deserialize<D: Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        struct Resolver;
        impl<'de> serde::de::Visitor<'de> for Resolver {
            type Value = ConfirmedResolver;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a user object or null")
            }
            fn visit_unit<E: serde::de::Error>(self) -> Result<ConfirmedResolver, E> {
                Ok(ConfirmedResolver::Open)
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                map: A,
            ) -> Result<ConfirmedResolver, A::Error> {
                User::deserialize(serde::de::value::MapAccessDeserializer::new(map))
                    .map(ConfirmedResolver::Resolved)
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                _seq: A,
            ) -> Result<ConfirmedResolver, A::Error> {
                Err(serde::de::Error::custom("expected a user object or null"))
            }
        }
        input
            .deserialize_any(Resolver)
            .map_err(|error| serde::de::Error::custom(format!("invalid resolver: {error}")))
    }
}
impl RawInline {
    fn checked(self, review: &Review, viewer: &str) -> Result<Inline> {
        ensure!(
            self.pull_request_review_id.is_none_or(|id| id == review.id),
            "Received a comment from another review while reading review #{}",
            review.id
        );
        ensure!(self.id > 0, "Inline comment ID is zero");
        ensure!(review.id > 0, "Enclosing review ID is zero");
        if let Some(ConfirmedResolver::Resolved(resolver)) = &self.resolver {
            ensure!(
                resolver.identifiable(),
                "expected a valid resolver login for inline comment #{}",
                self.id
            );
        }
        Ok(self.into_inline(review, viewer))
    }

    fn into_inline(self, review: &Review, viewer: &str) -> Inline {
        let position = i64::from(self.position.unwrap_or_default());
        let original_position = i64::from(self.original_position.unwrap_or_default());
        let extra_lines_count = i64::from(self.extra_lines_count.unwrap_or_default());
        let side = if position != 0 {
            Side::New
        } else if original_position != 0 {
            Side::Old
        } else {
            Side::Zero
        };
        let display_line = if position != 0 {
            position
        } else {
            original_position
        } + extra_lines_count;
        let native_line = match ReviewLine::select(position, original_position) {
            Some(ReviewLine::New(start)) => Some(start + extra_lines_count),
            Some(ReviewLine::Old(start)) => Some(-(start + extra_lines_count)),
            None if self.position == Some(0) && self.original_position == Some(0) => {
                Some(extra_lines_count)
            }
            None => None,
        };
        let reply_to = if self.user.login.as_deref() == Some(viewer) {
            crate::markers::thread(&self.body)
        } else {
            None
        };
        let service_finding = if self.pull_request_review_id == Some(review.id)
            && review.is_published_actions_review()
        {
            crate::service::parse_inline_finding(self.user.id, &self.path, &self.body)
        } else {
            None
        };
        Inline {
            service_finding,
            id: self.id,
            kind: if reply_to.is_some() {
                Kind::Reply
            } else {
                Kind::Finding
            },
            reply_to,
            user: self.user,
            body: self.body,
            created_at: self.created_at,
            path: self.path,
            position,
            original_position,
            extra_lines_count,
            side,
            display_line,
            pull_request_review_id: self.pull_request_review_id.unwrap_or(review.id),
            html_url: self.html_url,
            resolver: self.resolver,
            finding: FindingState::default(),
            native_line,
            native_review: self.pull_request_review_id,
        }
    }
}

impl Inline {
    pub fn resolved_by(&self) -> Option<&User> {
        match &self.resolver {
            Some(ConfirmedResolver::Resolved(user)) => Some(user),
            Some(ConfirmedResolver::Open) | None => None,
        }
    }
    pub fn in_review(value: serde_json::Value, review: &Review, viewer: &str) -> Result<Self> {
        serde_json::from_value::<RawInline>(value)?.checked(review, viewer)
    }
    pub fn native_key(&self) -> Option<(u64, i64, &str)> {
        if self.path.is_empty() {
            return None;
        }
        Some((self.native_review?, self.native_line?, &self.path))
    }
    pub(super) fn may_share_thread(&self, other: &Self) -> bool {
        self.pull_request_review_id == other.pull_request_review_id
            && (self.path.is_empty() || other.path.is_empty() || self.path == other.path)
            && self
                .native_line
                .zip(other.native_line)
                .is_none_or(|(a, b)| a == b)
    }
    pub fn dated_order(&self) -> Option<(chrono::DateTime<chrono::Utc>, u64)> {
        let date = chrono::DateTime::parse_from_rfc3339(self.created_at.as_deref()?).ok()?;
        Some((date.to_utc(), self.id))
    }
    fn order(&self) -> (chrono::DateTime<chrono::Utc>, u64) {
        self.dated_order()
            .unwrap_or((chrono::DateTime::<chrono::Utc>::MAX_UTC, self.id))
    }
}
pub fn inline_roots<'a>(comments: impl Iterator<Item = &'a Inline>) -> HashMap<u64, u64> {
    let mut ids = HashMap::new();
    let mut children = HashMap::<u64, Vec<u64>>::new();
    for comment in comments {
        if comment.kind == Kind::Finding {
            ids.insert(comment.id, comment.id);
        } else if let Some(parent) = comment.reply_to {
            children.entry(parent).or_default().push(comment.id);
        }
    }
    let mut pending: Vec<_> = ids.keys().map(|&id| (id, id)).collect();
    while let Some((parent, root)) = pending.pop() {
        if let Some(replies) = children.remove(&parent) {
            for id in replies {
                if let std::collections::hash_map::Entry::Vacant(slot) = ids.entry(id) {
                    slot.insert(root);
                    pending.push((id, root));
                }
            }
        }
    }
    ids
}
impl Issue {
    pub fn reply_marker(&self, viewer: &str) -> Option<u64> {
        if self.user.login.as_deref() == Some(viewer) {
            crate::markers::issue(&self.body)
        } else {
            None
        }
    }
}

impl Comments {
    fn review_ids(&self) -> HashMap<u64, u64> {
        let mut ids = inline_roots(self.conversations.iter().flat_map(|group| &group.comments));
        ids.extend(
            self.reviews
                .records
                .iter()
                .filter(|r| r.is_item())
                .filter_map(|r| r.backing_comment_id)
                .map(|id| (id, id)),
        );
        ids
    }

    pub fn classify(&mut self, viewer: &str) {
        let known = self.review_ids();
        let comments = &mut self.issue_comments.records;
        let positions: HashMap<_, _> = comments
            .iter()
            .enumerate()
            .map(|(i, c)| (c.id, i))
            .collect();
        let mut settled = HashSet::new();
        for start in 0..comments.len() {
            let mut visiting = HashSet::new();
            let mut current = start;
            while settled.insert(current) {
                visiting.insert(current);
                let comment = comments
                    .get_mut(current)
                    .expect("a reply chain stays within the issue comments");
                let Some(parent) = comment.reply_marker(viewer) else {
                    break;
                };
                let target = positions.get(&parent);
                if target.map_or_else(|| !known.contains_key(&parent), |n| visiting.contains(n)) {
                    break;
                }
                comment.kind = Kind::Reply;
                comment.reply_to = Some(parent);
                let Some(&next) = target else {
                    break;
                };
                current = next;
            }
        }
    }
    pub fn item_ids(&self) -> Result<HashMap<u64, u64>> {
        let mut ids = self.review_ids();
        let mut parents = HashMap::new();
        for c in &self.issue_comments.records {
            if c.kind == Kind::Finding {
                ids.insert(c.id, c.id);
            } else {
                parents.insert(c.id, c.reply_to);
            }
        }
        for c in &self.issue_comments.records {
            let mut next = c.id;
            let mut path = HashSet::new();
            let root = loop {
                if let Some(&root) = ids.get(&next) {
                    break root;
                }
                let Some(parent) = parents
                    .get(&next)
                    .copied()
                    .flatten()
                    .filter(|_| path.insert(next))
                else {
                    bail!("Snapshot reply chain through comment {next} reaches no feedback item")
                };
                next = parent;
            };
            ids.extend(path.into_iter().map(|id| (id, root)));
        }
        Ok(ids)
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
fn published_anchor(id: u64) -> Option<u64> {
    let mut review = Review {
        state: "COMMENT".into(),
        body: "Feedback".into(),
        html_url: Some(format!("url#issuecomment-{id}")),
        ..Review::default()
    };
    review.normalize();
    review.backing_comment_id
}

#[test]
fn published_reviews_only_use_anchors_the_status_commands_accept() {
    assert_eq!(
        published_anchor(9_007_199_254_740_991),
        Some(9_007_199_254_740_991)
    );
}

#[test]
fn zero_is_not_a_published_review_anchor() {
    assert_eq!(published_anchor(0), None);
}

#[test]
fn published_review_anchors_stop_at_the_safe_integer_limit() {
    assert_eq!(published_anchor(9_007_199_254_740_992), None);
}
