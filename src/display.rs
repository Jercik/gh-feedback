mod detail;
mod summary;

pub use detail::detail;
pub use summary::{snapshot, summary};

use crate::markers::{strip_issue, strip_thread};
use crate::model::{Comments, Inline, Kind};
use anyhow::Result;
use serde::Serialize;
use std::collections::HashMap;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Reply<'a> {
    id: u64,
    author: &'a str,
    created_at: Option<&'a str>,
    body: &'a str,
}

impl<'a> Reply<'a> {
    fn inline(comment: &'a Inline) -> Self {
        Self {
            id: comment.id,
            author: comment.user.author(),
            created_at: comment.created_at.as_deref(),
            body: strip_thread(&comment.body),
        }
    }
}

#[derive(Default)]
struct Replies<'a> {
    thread: Vec<Reply<'a>>,
    issue: Vec<Reply<'a>>,
}

struct Index<'a> {
    inline: Vec<(&'a Inline, bool)>,
    item_ids: HashMap<u64, u64>,
    replies: HashMap<u64, Replies<'a>>,
}

impl<'a> Index<'a> {
    fn new(comments: &'a Comments) -> Result<Self> {
        let item_ids = comments.item_ids()?;
        let mut inline: Vec<_> = comments
            .conversations
            .iter()
            .flat_map(|conversation| {
                let resolved = conversation.resolver.is_some();
                conversation
                    .comments
                    .iter()
                    .map(move |comment| (comment, resolved))
            })
            .collect();
        inline.sort_by_key(|(comment, _)| comment.id);

        let mut replies = HashMap::<u64, Replies>::new();
        for &(comment, _) in &inline {
            if comment.kind == Kind::Reply
                && let Some(&id) = item_ids.get(&comment.id)
            {
                replies
                    .entry(id)
                    .or_default()
                    .thread
                    .push(Reply::inline(comment));
            }
        }
        for comment in &comments.issue_comments.records {
            if comment.kind == Kind::Reply
                && let Some(&id) = item_ids.get(&comment.id)
            {
                replies.entry(id).or_default().issue.push(Reply {
                    id: comment.id,
                    author: comment.user.author(),
                    created_at: comment.created_at.as_deref(),
                    body: strip_issue(&comment.body),
                });
            }
        }
        Ok(Self {
            inline,
            item_ids,
            replies,
        })
    }
}

fn location(path: &str, line: Option<i64>) -> String {
    match line {
        Some(line) if !path.is_empty() => format!("{path}:{line}"),
        _ => path.to_owned(),
    }
}

fn indent(lines: &mut Vec<String>, body: &str, prefix: &str) {
    lines.extend(body.split('\n').map(|line| format!("{prefix}{line}")));
}

#[cfg(test)]
mod tests;
