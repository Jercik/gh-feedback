use super::{Index, Replies, indent, location};
use crate::model::{Comments, Kind, Snapshot, Status};
use anyhow::{Result, bail};
use serde::Serialize;
use std::borrow::Cow;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Summary<'a> {
    pr_number: u64,
    pr_url: &'a str,
    pr_title: &'a str,
    items: Vec<Item<'a>>,
}

#[derive(Serialize)]
#[serde(untagged, rename_all_fields = "camelCase")]
enum Identity {
    Comment {
        id: u64,
    },
    Review {
        id: Option<u64>,
        actionable: bool,
        review_id: u64,
    },
}

#[derive(Serialize)]
struct Item<'a> {
    #[serde(flatten)]
    identity: Identity,
    timestamp: &'a str,
    status: Status,
    author: &'a str,
    location: String,
    body: &'a str,
    responses: Vec<Response<'a>>,
}

#[derive(Serialize)]
struct Response<'a> {
    author: &'a str,
    timestamp: &'a str,
    body: &'a str,
}

impl<'a> Replies<'a> {
    fn responses(&self) -> Vec<Response<'a>> {
        let mut responses: Vec<_> = self
            .thread
            .iter()
            .chain(&self.issue)
            .map(|r| Response {
                author: r.author,
                timestamp: r.created_at.unwrap_or_default(),
                body: r.body,
            })
            .collect();
        responses.sort_by_key(|r| r.timestamp);
        responses
    }
}

fn items(comments: &Comments, hide_resolved: bool) -> Result<Vec<Item<'_>>> {
    let index = Index::new(comments)?;
    let responses = |id| {
        index
            .replies
            .get(&id)
            .map(Replies::responses)
            .unwrap_or_default()
    };
    let mut items = Vec::new();
    for review in &comments.reviews.records {
        let status = review.finding.status.unwrap_or(Status::Pending);
        if !review.is_item() || review.user.ignored() || (hide_resolved && status.done()) {
            continue;
        }
        items.push(Item {
            identity: Identity::Review {
                id: review.backing_comment_id,
                actionable: review.backing_comment_id.is_some(),
                review_id: review.id,
            },
            timestamp: review.submitted_at.as_deref().unwrap_or_default(),
            status,
            author: review.user.author(),
            location: String::new(),
            body: &review.body,
            responses: review.backing_comment_id.map(responses).unwrap_or_default(),
        });
    }
    for (comment, resolved) in index.inline {
        let mut status = comment.finding.status.unwrap_or(Status::Pending);
        if comment.kind == Kind::Reply
            || crate::markers::trim_text(&comment.body).is_empty()
            || comment.user.ignored()
            || (hide_resolved && (resolved || status.settled()))
        {
            continue;
        }
        if resolved && !status.done() {
            status = Status::InProgress;
        }
        items.push(Item {
            identity: Identity::Comment { id: comment.id },
            timestamp: comment.created_at.as_deref().unwrap_or_default(),
            status,
            author: comment.user.author(),
            location: location(&comment.path, comment.file_line()),
            body: &comment.body,
            responses: responses(comment.id),
        });
    }
    for comment in &comments.issue_comments.records {
        let status = comment.finding.status.unwrap_or(Status::Pending);
        if comment.kind == Kind::Reply
            || crate::markers::trim_text(&comment.body).is_empty()
            || comment.user.ignored()
            || (hide_resolved && status.done())
        {
            continue;
        }
        items.push(Item {
            identity: Identity::Comment { id: comment.id },
            timestamp: comment.created_at.as_deref().unwrap_or_default(),
            status,
            author: comment.user.author(),
            location: String::new(),
            body: &comment.body,
            responses: responses(comment.id),
        });
    }
    items.sort_by_key(|item| item.timestamp);
    Ok(items)
}

fn preview(body: &str) -> Cow<'_, str> {
    const LIMIT: usize = 500;
    const GAP: &str = " [TRUNCATED] ";
    if body.encode_utf16().take(LIMIT + 1).count() <= LIMIT {
        return Cow::Borrowed(body);
    }
    let units: Vec<_> = body.encode_utf16().collect();
    let available = LIMIT - GAP.len();
    Cow::Owned(format!(
        "{}{GAP}{}",
        String::from_utf16_lossy(&units[..available.div_ceil(2)]),
        String::from_utf16_lossy(&units[units.len() - available / 2..])
    ))
}

fn escape(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace('\t', "\\t")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
        .replace('|', "\\|")
}

impl Item<'_> {
    fn tsv(&self) -> String {
        let responses = self
            .responses
            .iter()
            .map(|r| {
                escape(&format!(
                    "@{} {}: {}",
                    r.author,
                    r.timestamp,
                    preview(r.body)
                ))
            })
            .collect::<Vec<_>>()
            .join("|");
        format!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}",
            match self.identity {
                Identity::Comment { id } | Identity::Review { id: Some(id), .. } => id.to_string(),
                Identity::Review { id: None, .. } => String::new(),
            },
            escape(self.timestamp),
            self.status.as_str(),
            escape(self.author),
            escape(&self.location),
            escape(&preview(self.body)),
            responses
        )
    }

    fn pretty(&self, lines: &mut Vec<String>) {
        let label = match self.identity {
            Identity::Comment { id } | Identity::Review { id: Some(id), .. } => format!("#{id}"),
            Identity::Review { review_id, .. } => format!("nonactionable review #{review_id}"),
        };
        let mut header = format!(
            "{label}  {}  {}  @{}",
            self.timestamp,
            self.status.as_str(),
            self.author
        );
        if !self.location.is_empty() {
            header.push_str("  ");
            header.push_str(&self.location);
        }
        lines.push(header);
        indent(lines, &preview(self.body), "  ");
        for r in &self.responses {
            lines.push(format!("  > @{} {}:", r.author, r.timestamp));
            indent(lines, r.body, "    ");
        }
        lines.push(String::new());
    }
}

impl Summary<'_> {
    fn pretty(&self) -> String {
        let (done, pending): (Vec<_>, Vec<_>) =
            self.items.iter().partition(|item| item.status.done());
        let mut lines = vec![
            format!("PR #{}: {}", self.pr_number, self.pr_title),
            self.pr_url.to_owned(),
            String::new(),
            format!("PENDING ({})", pending.len()),
            String::new(),
        ];
        if pending.is_empty() {
            lines.extend(["  (none)".to_owned(), String::new()]);
        }
        for item in pending {
            item.pretty(&mut lines);
        }
        lines.extend([format!("DONE ({})", done.len()), String::new()]);
        if done.is_empty() {
            lines.push("  (none)".to_owned());
        }
        for item in done {
            item.pretty(&mut lines);
        }
        lines.join("\n")
    }

    fn tsv(&self) -> String {
        let mut lines = vec!["ID\tTIMESTAMP\tSTATUS\tAUTHOR\tLOCATION\tBODY\tRESPONSES".to_owned()];
        lines.extend(self.items.iter().map(Item::tsv));
        lines.join("\n")
    }
}

pub fn summary(
    snapshot: &Snapshot,
    hide_resolved: bool,
    json: bool,
    porcelain: bool,
) -> Result<String> {
    if !snapshot.stable {
        bail!(
            "Feedback changed between complete passes; rerun summary or inspect snapshot (exit 3)."
        );
    }
    let summary = Summary {
        pr_number: snapshot.pr,
        pr_url: &snapshot.pull.html_url,
        pr_title: &snapshot.pull.title,
        items: items(&snapshot.comments, hide_resolved)?,
    };
    Ok(if json {
        serde_json::to_string_pretty(&summary)?
    } else if porcelain {
        summary.tsv()
    } else {
        summary.pretty()
    })
}

#[cfg(test)]
mod tests {
    use super::preview;

    #[test]
    fn preview_truncates_in_utf16_units_and_replaces_split_surrogates() {
        let body = format!("{}💬{}", "a".repeat(243), "b".repeat(256));
        let short = preview(&body);
        assert_eq!(short.chars().count(), 500);
        assert!(short.contains("a� [TRUNCATED] b"));
    }
}
