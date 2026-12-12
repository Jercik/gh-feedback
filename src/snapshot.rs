use crate::{
    forge::Forge,
    model::{Comments, Conversation, FindingState, Inline, Issues, Kind, Pull, Reviews, Snapshot},
};
use anyhow::Result;
use std::collections::{BTreeMap, HashMap, HashSet};

fn conversations(comments: Vec<Inline>) -> Vec<Conversation> {
    let mut groups = HashMap::new();
    for comment in comments {
        let key = comment
            .native_key()
            .map(|(review, line, path)| (review, line, path.to_owned()))
            .ok_or(comment.id);
        groups.entry(key).or_insert_with(Vec::new).push(comment);
    }
    let mut result: Vec<_> = groups
        .into_values()
        .map(|mut comments| {
            comments.sort_by_key(Inline::order);
            let anchor = &comments[0];
            Conversation {
                review_id: anchor.pull_request_review_id,
                path: anchor.path.clone(),
                side: anchor.side,
                display_line: anchor.display_line,
                anchor_id: anchor.id,
                resolver: anchor.resolver.clone(),
                comments,
            }
        })
        .collect();
    result.sort_by(|a, b| {
        a.path
            .encode_utf16()
            .cmp(b.path.encode_utf16())
            .then_with(|| {
                (a.display_line, a.review_id, a.anchor_id).cmp(&(
                    b.display_line,
                    b.review_id,
                    b.anchor_id,
                ))
            })
    });
    result
}
pub fn sweep(forge: &Forge, viewer: &str, limit: u64) -> Result<(Comments, Vec<String>)> {
    let mut diagnostics = Vec::new();
    let (total_count, records) = forge.reviews(limit)?;
    let records: BTreeMap<_, _> = records.into_iter().map(|r| (r.id, r)).collect();
    let distinct_count = records.len();
    let count_gap = total_count as i64 - distinct_count as i64;
    let mut published = Vec::new();
    let mut unpublished = Vec::new();
    for r in records.values() {
        let inline = forge.inline(r.id, viewer)?;
        if r.unpublished {
            unpublished.extend(inline);
        } else {
            published.extend(inline);
            if r.backing_comment_id.is_none() {
                diagnostics.push(format!("review {}: html_url carries no #issuecomment anchor, so its status is underivable",r.id));
            }
        }
    }
    let ids: HashSet<_> = published.iter().map(|c| c.id).collect();
    for c in &published {
        if let Some(parent) = c.reply_to
            && !ids.contains(&parent)
        {
            diagnostics.push(format!(
                "reply {} references comment {parent}, which this sweep did not return",
                c.id
            ));
        }
    }
    if count_gap > 0 {
        diagnostics.push(format!("reviews: X-Total-Count {total_count} vs {distinct_count} distinct visible — a gap of {count_gap} is another user's unpublished draft"));
    } else if count_gap < 0 {
        diagnostics.push(format!("reviews: {distinct_count} distinct visible exceed X-Total-Count {total_count} — the list moved mid-fetch"));
    }
    unpublished.sort_by_key(|c| c.id);
    let issues = forge.counted_issues()?;
    let mut comments = Comments {
        reviews: Reviews {
            total_count,
            distinct_count,
            count_gap,
            records: records.into_values().collect(),
        },
        issue_comments: Issues {
            total_count: issues.len() as u64,
            records: issues,
        },
        conversations: conversations(published),
        unpublished_inline_comments: unpublished,
    };
    comments.classify(viewer);
    Ok((comments, diagnostics))
}
fn pass(
    forge: &Forge,
    viewer: &str,
    limit: u64,
    pass: usize,
) -> Result<(Pull, Comments, Vec<String>)> {
    let pull = forge.pull()?;
    let (mut comments, diagnostics) = sweep(forge, viewer, limit)?;
    verbose!(
        "pass {pass}: reviews complete (X-Total-Count {})",
        comments.reviews.total_count
    );
    let finding = |id, dismissible| -> Result<FindingState> {
        let mut contents: Vec<_> = forge
            .snapshot_reactions(id)?
            .into_iter()
            .filter(|r| r.user.login.as_deref() == Some(viewer))
            .map(|r| r.content)
            .collect();
        contents.sort();
        Ok(FindingState::from_reactions(contents, dismissible))
    };
    for r in &mut comments.reviews.records {
        if let Some(id) = r.backing_comment_id {
            r.finding = finding(id, false)?;
        }
    }
    for c in comments
        .conversations
        .iter_mut()
        .flat_map(|group| &mut group.comments)
    {
        if c.kind == Kind::Finding {
            c.finding = finding(c.id, c.service_finding().is_some())?;
        }
    }
    for c in &mut comments.issue_comments.records {
        if c.kind == Kind::Finding {
            c.finding = finding(c.id, false)?;
        }
    }
    verbose!(
        "pass {pass}: {} reviews ({} unpublished), {} inline comments in {} conversations, {} issue comments",
        comments.reviews.distinct_count,
        comments
            .reviews
            .records
            .iter()
            .filter(|r| r.unpublished)
            .count(),
        comments
            .conversations
            .iter()
            .map(|c| c.comments.len())
            .sum::<usize>(),
        comments.conversations.len(),
        comments.issue_comments.total_count
    );
    Ok((pull, comments, diagnostics))
}
pub fn snapshot(forge: &Forge, requested: Option<&str>) -> Result<Snapshot> {
    let viewer = match requested {
        Some(login) => login,
        None => forge.viewer()?,
    };
    let limit = forge.limit()?;
    let (first_pull, first, _) = pass(forge, viewer, limit, 1)?;
    let (pull, comments, mut diagnostics) = pass(forge, viewer, limit, 2)?;
    let stable =
        pull == first_pull && serde_json::to_value(&comments)? == serde_json::to_value(first)?;
    if !stable {
        diagnostics
            .push("snapshot unstable: two complete passes differ; rerun until exit 0".into());
    }
    Ok(Snapshot {
        schema: "pr-feedback.snapshot",
        version: 1,
        host: forge.host.clone(),
        slug: forge.slug.clone(),
        pr: forge.pr,
        viewer: viewer.to_owned(),
        limit,
        stable,
        diagnostics,
        comments,
        pull,
    })
}
