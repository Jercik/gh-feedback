use super::{Index, Reply, indent, location};
use crate::forge::Forge;
use crate::model::{Comments, Reaction};
use anyhow::{Result, bail};
use serde::Serialize;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ReactionGroup {
    content: String,
    count: usize,
    viewer_has_reacted: bool,
    users: Vec<String>,
}

fn group(viewer: &str, reactions: Vec<Reaction>) -> Vec<ReactionGroup> {
    let mut groups: Vec<ReactionGroup> = Vec::new();
    for reaction in reactions {
        let login = reaction.user.login.filter(|login| !login.is_empty());
        let own = login.as_deref() == Some(viewer);
        if let Some(group) = groups.iter_mut().find(|r| r.content == reaction.content) {
            group.count += 1;
            group.viewer_has_reacted |= own;
            group.users.extend(login);
        } else {
            groups.push(ReactionGroup {
                content: reaction.content,
                count: 1,
                viewer_has_reacted: own,
                users: login.into_iter().collect(),
            });
        }
    }
    groups
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ThreadComment<'a> {
    id: u64,
    author: &'a str,
    body: &'a str,
    created_at: &'a str,
    reactions: Vec<ReactionGroup>,
}

impl<'a> From<Reply<'a>> for ThreadComment<'a> {
    fn from(reply: Reply<'a>) -> Self {
        Self {
            id: reply.id,
            author: reply.author,
            body: reply.body,
            created_at: reply.created_at.unwrap_or_default(),
            reactions: Vec::new(),
        }
    }
}

#[derive(Serialize)]
#[serde(
    tag = "type",
    rename_all = "lowercase",
    rename_all_fields = "camelCase"
)]
enum Detail<'a> {
    Review {
        id: u64,
        author: &'a str,
        state: &'a str,
        url: &'a str,
        submitted_at: &'a str,
        body: &'a str,
        pr_comment_replies: Vec<Reply<'a>>,
        reactions: Vec<ReactionGroup>,
    },
    Comment {
        id: u64,
        author: &'a str,
        url: &'a str,
        created_at: &'a str,
        body: &'a str,
        pr_comment_replies: Vec<Reply<'a>>,
        reactions: Vec<ReactionGroup>,
    },
    Thread {
        id: u64,
        path: Option<&'a str>,
        line: Option<i64>,
        is_outdated: bool,
        is_resolved: bool,
        comments: Vec<ThreadComment<'a>>,
        pr_comment_replies: Vec<Reply<'a>>,
    },
}

fn project(comments: &Comments, id: u64) -> Result<Option<Detail<'_>>> {
    let mut index = Index::new(comments)?;
    if let Some(review) = comments
        .reviews
        .records
        .iter()
        .find(|r| r.backing_comment_id == Some(id))
    {
        return Ok(Some(Detail::Review {
            id,
            author: review.user.author(),
            state: &review.state,
            url: review.html_url.as_deref().unwrap_or_default(),
            submitted_at: review.submitted_at.as_deref().unwrap_or_default(),
            body: &review.body,
            pr_comment_replies: index.replies.remove(&id).unwrap_or_default().issue,
            reactions: Vec::new(),
        }));
    }
    if let Some(issue) = comments.issue_comments.records.iter().find(|c| c.id == id) {
        return Ok(Some(Detail::Comment {
            id,
            author: issue.user.author(),
            url: issue.html_url.as_deref().unwrap_or_default(),
            created_at: issue.created_at.as_deref().unwrap_or_default(),
            body: &issue.body,
            pr_comment_replies: index.replies.remove(&id).unwrap_or_default().issue,
            reactions: Vec::new(),
        }));
    }
    let find_inline = |id| {
        index
            .inline
            .iter()
            .copied()
            .find(|(comment, _)| comment.id == id)
    };
    let Some(target) = find_inline(id) else {
        return Ok(None);
    };
    let (root, is_resolved) = index
        .item_ids
        .get(&id)
        .and_then(|&id| find_inline(id))
        .unwrap_or(target);
    let replies = index.replies.remove(&root.id).unwrap_or_default();
    let comments = std::iter::once(Reply::inline(root))
        .chain(replies.thread)
        .map(ThreadComment::from)
        .collect();
    Ok(Some(Detail::Thread {
        id: root.id,
        path: (!root.path.is_empty()).then_some(root.path.as_str()),
        line: root.file_line(),
        is_outdated: false,
        is_resolved,
        comments,
        pr_comment_replies: replies.issue,
    }))
}

fn reaction_line(lines: &mut Vec<String>, prefix: &str, groups: &[ReactionGroup]) {
    if !groups.is_empty() {
        let counts = groups
            .iter()
            .map(|r| format!("{}: {}", r.content, r.count))
            .collect::<Vec<_>>()
            .join(", ");
        lines.push(format!("{prefix}Reactions: {counts}"));
    }
}

fn body_lines(lines: &mut Vec<String>, reactions: &[ReactionGroup], body: &str) {
    reaction_line(lines, "", reactions);
    lines.extend(["", "Body:", "---", body, "---"].map(str::to_owned));
}

impl Detail<'_> {
    fn pretty(&self) -> String {
        let mut lines = Vec::new();
        let replies = match self {
            Self::Review {
                id,
                author,
                state,
                url,
                submitted_at,
                body,
                pr_comment_replies,
                reactions,
            } => {
                lines.extend([
                    format!("Review #{id}"),
                    format!("State: {state}"),
                    format!("Author: @{author}"),
                    format!("Submitted: {submitted_at}"),
                    format!("URL: {url}"),
                ]);
                body_lines(
                    &mut lines,
                    reactions,
                    if body.is_empty() { "(no body)" } else { body },
                );
                pr_comment_replies
            }
            Self::Comment {
                id,
                author,
                url,
                created_at,
                body,
                pr_comment_replies,
                reactions,
            } => {
                lines.extend([
                    format!("Issue comment #{id}"),
                    format!("Author: @{author}"),
                    format!("Created: {created_at}"),
                    format!("URL: {url}"),
                ]);
                body_lines(&mut lines, reactions, body);
                pr_comment_replies
            }
            Self::Thread {
                id,
                path,
                line,
                is_resolved,
                comments,
                pr_comment_replies,
                ..
            } => {
                lines.push(format!("Review comment thread #{id}"));
                if let Some(path) = path {
                    lines.push(format!("Location: {}", location(path, *line)));
                }
                lines.push(format!(
                    "Status: {}",
                    if *is_resolved {
                        "resolved"
                    } else {
                        "unresolved"
                    }
                ));
                lines.push(format!("Comments: {}", comments.len()));
                for (i, comment) in comments.iter().enumerate() {
                    lines.push(String::new());
                    lines.push(if i == 0 {
                        format!("@{} (comment #{}):", comment.author, comment.id)
                    } else {
                        format!("Reply from @{} (#{}):", comment.author, comment.id)
                    });
                    lines.push(format!("  Created: {}", comment.created_at));
                    reaction_line(&mut lines, "  ", &comment.reactions);
                    lines.push(String::new());
                    indent(&mut lines, comment.body, "  ");
                }
                pr_comment_replies
            }
        };
        for reply in replies {
            lines.push(String::new());
            lines.push(format!(
                "PR comment reply from @{} (#{}):",
                reply.author, reply.id
            ));
            if let Some(created) = reply.created_at {
                lines.push(format!("  Created: {created}"));
            }
            lines.push(String::new());
            indent(&mut lines, reply.body, "  ");
        }
        lines.join("\n")
    }
}

pub fn detail(forge: &Forge, comments: &Comments, id: u64, json: bool) -> Result<String> {
    let Some(mut item) = project(comments, id)? else {
        bail!(
            "Error: Could not find item #{id} in Forgejo PR #{}.",
            forge.pr
        );
    };
    match &mut item {
        Detail::Review { reactions, .. } | Detail::Comment { reactions, .. } => {
            *reactions = group(forge.viewer()?, forge.reactions_or_empty_on_404(id)?);
        }
        Detail::Thread { comments, .. } => {
            for comment in comments {
                comment.reactions = group(
                    forge.viewer()?,
                    forge.reactions_or_empty_on_404(comment.id)?,
                );
            }
        }
    }
    Ok(if json {
        serde_json::to_string_pretty(&item)?
    } else {
        item.pretty()
    })
}

#[cfg(test)]
mod tests {
    use super::{group, project};
    use crate::display::tests::example;
    use crate::model::{Inline, Kind, Reaction, User};
    use serde_json::json;

    #[test]
    fn inline_reply_selects_root_and_keeps_pr_replies_separate() {
        let snapshot = example();
        let item = project(&snapshot.comments, 31).unwrap().unwrap();
        assert_eq!(
            serde_json::to_value(&item).unwrap(),
            json!({
                "type":"thread","id":30,"path":"a\tb.md","line":6,"isOutdated":false,"isResolved":false,
                "comments":[
                    {"id":30,"author":"dev","body":"Question?\nPlease","createdAt":"2026-02-01","reactions":[]},
                    {"id":31,"author":"dev","body":"First","createdAt":"2026-03-03","reactions":[]}
                ],
                "prCommentReplies":[{"id":44,"author":"dev","createdAt":"2026-03-01","body":"Sent | here"}]
            })
        );
        assert_eq!(
            item.pretty(),
            concat!(
                "Review comment thread #30\nLocation: a\tb.md:6\nStatus: unresolved\nComments: 2\n",
                "\n@dev (comment #30):\n  Created: 2026-02-01\n\n  Question?\n  Please\n",
                "\nReply from @dev (#31):\n  Created: 2026-03-03\n\n  First\n",
                "\nPR comment reply from @dev (#44):\n  Created: 2026-03-01\n\n  Sent | here"
            )
        );
    }

    #[test]
    fn orphan_inline_reply_selects_only_itself_even_in_a_shared_conversation() {
        let mut snapshot = example();
        let thread = &mut snapshot.comments.conversations[0];
        thread.resolver = Some(User::default());
        thread.comments.push(Inline {
            id: 32,
            kind: Kind::Reply,
            reply_to: Some(99),
            path: "notes.txt".into(),
            body: "<!-- gh-feedback:reply-to:99 -->\nDone".into(),
            ..Inline::default()
        });
        let item = project(&snapshot.comments, 32).unwrap().unwrap();
        assert_eq!(
            serde_json::to_value(item).unwrap(),
            json!({
                "type":"thread","id":32,"path":"notes.txt","line":null,"isOutdated":false,"isResolved":true,
                "comments":[{"id":32,"author":"ghost","body":"Done","createdAt":"","reactions":[]}],
                "prCommentReplies":[]
            })
        );
    }

    #[test]
    fn review_uses_backing_comment_not_review_record_id() {
        let snapshot = example();
        assert!(project(&snapshot.comments, 8).unwrap().is_none());
        let item = project(&snapshot.comments, 25).unwrap().unwrap();
        assert_eq!(
            item.pretty(),
            concat!(
                "Review #25\nState: COMMENT\nAuthor: @dev\nSubmitted: 2026-03-02\nURL: \n",
                "\nBody:\n---\nReview\n---\n\nPR comment reply from @dev (#45):\n\n  Updated"
            )
        );
    }

    #[test]
    fn direct_issue_reply_lookup_preserves_quote_marker() {
        let snapshot = example();
        let item = project(&snapshot.comments, 44).unwrap().unwrap();
        assert_eq!(
            item.pretty(),
            concat!(
                "Issue comment #44\nAuthor: @dev\nCreated: 2026-03-01\nURL: \n",
                "\nBody:\n---\n> Replying to review comment #31\n\nSent | here\n---"
            )
        );
    }

    #[test]
    fn reactions_preserve_first_seen_order_and_count_missing_users() {
        let groups = group(
            "dev",
            vec![
                Reaction {
                    content: "eyes".into(),
                    user: User::default(),
                },
                Reaction {
                    content: "+1".into(),
                    user: User {
                        id: None,
                        login: Some("reviewer".into()),
                    },
                },
                Reaction {
                    content: "eyes".into(),
                    user: User {
                        id: None,
                        login: Some("dev".into()),
                    },
                },
            ],
        );
        assert_eq!(
            serde_json::to_value(groups).unwrap(),
            json!([
                {"content":"eyes","count":2,"viewerHasReacted":true,"users":["dev"]},
                {"content":"+1","count":1,"viewerHasReacted":false,"users":["reviewer"]}
            ])
        );
    }
}
