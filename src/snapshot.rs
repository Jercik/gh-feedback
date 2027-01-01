use crate::{
    forge::Forge,
    model::{Comments, Conversation, Inline, Issues, Kind, Pull, Reviews, Snapshot},
};
use anyhow::Result;
use std::collections::HashSet;

fn conversations(comments: Vec<Inline>) -> Vec<Conversation> {
    let mut result: Vec<_> = crate::model::groups(comments)
        .map(|group| {
            let anchor = group.first();
            Conversation {
                review_id: anchor.pull_request_review_id,
                path: anchor.path.clone(),
                side: anchor.side,
                display_line: anchor.display_line,
                anchor_id: anchor.id,
                resolver: anchor.resolved_by().cloned(),
                comments: group.into_comments(),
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

pub fn sweep(forge: &Forge, viewer: &str) -> Result<(Comments, Vec<String>)> {
    let mut diagnostics = Vec::new();
    let (total_count, records) = forge.reviews()?;
    let distinct_count = records.len();
    let count_gap = total_count as i64 - distinct_count as i64;
    let published = forge.published(&records, viewer)?;
    let unpublished = forge.inline(records.iter().filter(|r| r.unpublished), viewer)?;
    for r in &records {
        if !r.unpublished && r.backing_comment_id.is_none() {
            diagnostics.push(format!("review {}: cannot determine status because html_url has no usable #issuecomment- ID",r.id));
        }
    }
    let ids: HashSet<_> = published.iter().map(|c| c.id).collect();
    for c in &published {
        if let Some(parent) = c.reply_to
            && !ids.contains(&parent)
        {
            diagnostics.push(format!(
                "reply {} references comment {parent}, which was absent from the published inline comments in this sweep",
                c.id
            ));
        }
    }
    if count_gap > 0 {
        diagnostics.push(format!("X-Total-Count ({total_count}) exceeds the number of distinct visible reviews ({distinct_count}) by {count_gap}. Other users' unpublished drafts may explain the gap."));
    } else if count_gap < 0 {
        diagnostics.push(format!("The number of distinct visible reviews ({distinct_count}) exceeds X-Total-Count ({total_count}). The list may have changed during retrieval."));
    }
    let issues = forge.issues()?;
    let mut comments = Comments {
        reviews: Reviews {
            total_count,
            distinct_count,
            count_gap,
            records,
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
fn pass(forge: &Forge, viewer: &str, pass: usize) -> Result<(Pull, Comments, Vec<String>)> {
    let pull = forge.pull()?;
    let (mut comments, diagnostics) = sweep(forge, viewer)?;
    verbose!(
        "pass {pass} finished fetching reviews (X-Total-Count {})",
        comments.reviews.total_count
    );
    for r in &mut comments.reviews.records {
        if let Some(id) = r.backing_comment_id {
            r.finding = forge.viewer_state(id, None, Some(viewer))?.into();
        }
    }
    for c in comments
        .conversations
        .iter_mut()
        .flat_map(|group| &mut group.comments)
    {
        if c.kind == Kind::Finding {
            c.finding = forge
                .viewer_state(c.id, c.service_finding.as_ref(), Some(viewer))?
                .into();
        }
    }
    for c in &mut comments.issue_comments.records {
        if c.kind == Kind::Finding {
            c.finding = forge
                .viewer_state(c.id, c.service_finding().as_ref(), Some(viewer))?
                .into();
        }
    }
    verbose!(
        "pass {pass}: {} reviews ({} unpublished), {} published inline comments in {} conversations, {} issue comments",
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
    let (first_pull, first, _) = pass(forge, viewer, 1)?;
    let (pull, comments, mut diagnostics) = pass(forge, viewer, 2)?;
    let stable = pull == first_pull && comments == first;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::fixtures;

    #[test]
    fn anchor_order_preserves_submillisecond_precision() {
        let [conversation]: [_; 1] = conversations(fixtures::submillisecond_comments().into())
            .try_into()
            .unwrap();
        assert_eq!(conversation.anchor_id, 9);
    }

    #[test]
    fn earliest_tie_uses_lowest_id_despite_an_invalid_timestamp() {
        let [conversation]: [_; 1] =
            conversations(fixtures::tied_comments_with_invalid_timestamp().into())
                .try_into()
                .unwrap();
        assert_eq!(conversation.anchor_id, 3);
        assert_eq!(conversation.resolver.unwrap().author(), "maintainer");
    }
}
