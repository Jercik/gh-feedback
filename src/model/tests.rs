use super::*;
use serde_json::{Value, json};

fn issue(id: u64, author: &str, body: &str) -> Issue {
    serde_json::from_value(json!({"id":id,"user":{"login":author},"body":body})).unwrap()
}
fn inline(raw: Value) -> Inline {
    Inline::in_review(
        raw,
        &crate::model::Review {
            id: 7,
            ..Default::default()
        },
        "me",
    )
    .unwrap()
}
fn assert_inline_error(value: Value, review_id: u64, expected: &str) {
    let error = Inline::in_review(
        value,
        &Review {
            id: review_id,
            ..Review::default()
        },
        "me",
    )
    .unwrap_err();
    assert_eq!(error.to_string(), expected);
}

#[test]
fn inline_validation_rejects_zero_identity_fields() {
    assert_inline_error(
        json!({"id":0,"pull_request_review_id":10}),
        10,
        "Inline comment ID is zero",
    );
    assert_inline_error(
        json!({"id":10,"pull_request_review_id":0}),
        0,
        "Enclosing review ID is zero",
    );
}

#[test]
fn inline_validation_rejects_malformed_records() {
    assert_inline_error(
        json!({"id":401,"resolver":{"login":"  "}}),
        10,
        "expected a valid resolver login for inline comment #401",
    );
    assert_inline_error(
        json!({"id":401,"resolver":{"login":"a\nb"}}),
        10,
        "expected a valid resolver login for inline comment #401",
    );
    assert_inline_error(
        json!([401,null,"body","src/a",3,null,null,null,10,null,{"login":"maintainer"}]),
        10,
        "expected a comment object",
    );
    assert_inline_error(
        json!({"id":401,"pull_request_review_id":10,"path":"src/a","position":3,"resolver":[null,"maintainer"]}),
        10,
        "invalid resolver: expected a user object or null",
    );
}

#[test]
fn chains_link_only_the_viewers_replies_and_keep_immediate_targets() -> Result<()> {
    let mut comments = Comments::default();
    comments.issue_comments.records = vec![
        issue(1, "reviewer", "Finding"),
        issue(2, "me", "> Replying to comment #3\n\nOne"),
        issue(3, "me", "> Replying to comment #1\n\nTwo"),
        issue(4, "other", "> Replying to comment #1\n\nImitation"),
        issue(5, "me", "> Replying to comment #4\n\nThree"),
        issue(6, "me", "> Replying to comment #6"),
        issue(7, "me", "> Replying to comment #8"),
        issue(8, "me", "> Replying to comment #7"),
        issue(9, "me", "> Replying to comment #404"),
    ];
    comments.classify("me");
    assert_eq!(comments.issue_comments.records[1].reply_to, Some(3));
    assert_eq!(comments.issue_comments.records[2].reply_to, Some(1));
    assert_eq!(comments.issue_comments.records[7].kind, Kind::Finding);
    assert_eq!(
        comments.item_ids()?,
        HashMap::from([
            (1, 1),
            (2, 1),
            (3, 1),
            (4, 4),
            (5, 4),
            (6, 6),
            (7, 8),
            (8, 8),
            (9, 9)
        ])
    );
    Ok(())
}
#[test]
fn published_review_and_inline_reply_ids_are_valid_targets_but_orphans_are_not() -> Result<()> {
    let mut comments = Comments::default();
    comments.reviews.records = vec![
        Review {
            body: "General".into(),
            backing_comment_id: Some(10),
            ..Review::default()
        },
        Review {
            body: "  ".into(),
            backing_comment_id: Some(11),
            ..Review::default()
        },
        Review {
            body: "Draft".into(),
            backing_comment_id: Some(12),
            unpublished: true,
            ..Review::default()
        },
    ];
    comments.conversations.push(Conversation {
        comments: vec![
            inline(
                json!({"id":21,"user":{"login":"me"},"body":"<!-- gh-feedback:reply-to:10 -->"}),
            ),
            inline(
                json!({"id":19,"user":{"login":"me"},"body":"<!-- gh-feedback:reply-to:20 -->"}),
            ),
            inline(
                json!({"id":20,"user":{"login":"other"},"body":"<!-- gh-feedback:reply-to:10 -->"}),
            ),
            inline(
                json!({"id":18,"user":{"login":"me"},"body":"<!-- gh-feedback:reply-to:19 -->"}),
            ),
            inline(
                json!({"id":24,"user":{"login":"me"},"body":"<!-- gh-feedback:reply-to:25 -->"}),
            ),
            inline(
                json!({"id":25,"user":{"login":"me"},"body":"<!-- gh-feedback:reply-to:24 -->"}),
            ),
            inline(
                json!({"id":23,"user":{"login":"me"},"body":"<!-- gh-feedback:reply-to:404 -->"}),
            ),
        ],
        ..Conversation::default()
    });
    comments.issue_comments.records = vec![
        issue(31, "me", "> Replying to review #10"),
        issue(32, "me", "> Replying to review #11"),
        issue(33, "me", "> Replying to review #12"),
        issue(34, "me", "> Replying to comment #18"),
        issue(35, "me", "> Replying to review comment #23"),
    ];
    comments.classify("me");
    assert_eq!(
        comments.item_ids()?,
        HashMap::from([
            (10, 10),
            (20, 20),
            (19, 20),
            (18, 20),
            (31, 10),
            (32, 32),
            (33, 33),
            (34, 20),
            (35, 35)
        ])
    );
    Ok(())
}
#[test]
fn invalid_classified_reply_chains_are_not_silently_discarded() {
    let mut comments = Comments::default();
    comments.issue_comments.records = vec![Issue {
        id: 42,
        kind: Kind::Reply,
        reply_to: Some(42),
        ..Issue::default()
    }];
    assert_eq!(
        comments.item_ids().unwrap_err().to_string(),
        "Snapshot reply chain through comment 42 reaches no feedback item"
    );
    comments.issue_comments.records[0].reply_to = Some(999);
    assert_eq!(
        comments.item_ids().unwrap_err().to_string(),
        "Snapshot reply chain through comment 999 reaches no feedback item"
    );
}
#[test]
fn final_reactions_outrank_questions_and_conflicts_are_not_settlement() {
    let state = |reactions: &[&str], service| {
        ViewerState::from_reactions(reactions.iter().map(|s| s.to_string()).collect(), service)
    };
    assert_eq!(
        state(&["eyes", "confused"], false).status,
        Status::AwaitingReply
    );
    assert_eq!(state(&["confused", "-1"], false).status, Status::Disagreed);
    assert_eq!(state(&["-1", "confused"], false).status, Status::Disagreed);
    assert_eq!(
        state(&["confused", "eyes"], false).status,
        Status::AwaitingReply
    );
    assert_eq!(state(&["hooray"], false).status, Status::Pending);
    assert_eq!(state(&["hooray"], true).status, Status::Dismissed);
    assert_eq!(
        state(&["rocket", "rocket"], false).status,
        Status::Acknowledged
    );
    assert_eq!(state(&["+1", "hooray"], false).status, Status::Agreed);
    let conflict = state(&["hooray", "+1"], true);
    assert_eq!(conflict.status, Status::InProgress);
    assert!(conflict.conflicting_final_reactions);
}
#[test]
fn raw_coordinates_do_not_invent_native_metadata() {
    let missing = inline(json!({"id":1,"path":"a","pull_request_review_id":7}));
    assert_eq!(missing.native_key(), None);
    let no_review = inline(json!({"id":2,"path":"a","position":5}));
    assert_eq!(no_review.native_key(), None);
    assert_eq!(no_review.thread_review(), None);
    let negative = inline(
        json!({"id":3,"path":"a","pull_request_review_id":7,"position":-1,"original_position":5}),
    );
    assert_eq!(negative.side, Side::New);
    assert_eq!(negative.display_line, -1);
    assert_eq!(negative.native_key(), Some((7, -5, "a")));
    assert_eq!(negative.file_line(), Some(5));
    let zero = inline(
        json!({"id":4,"path":"a","pull_request_review_id":7,"position":0,"original_position":0,"extra_lines_count":2}),
    );
    assert_eq!(zero.native_key(), Some((7, 2, "a")));
    assert_eq!(zero.file_line(), None);
    assert_eq!(zero.thread_review(), None);
    let range = inline(
        json!({"id":5,"path":"a","pull_request_review_id":7,"position":20,"extra_lines_count":3}),
    );
    assert_eq!(range.native_key(), Some((7, 23, "a")));
    assert_eq!(range.file_line(), Some(23));
    assert_eq!(
        range.thread_body("Done"),
        json!({"body":"<!-- gh-feedback:reply-to:5 -->\n\nDone","path":"a","new_position":20,"extra_lines_count":3})
    );
}

fn marked_comment(review: &Review, native_id: Option<u64>) -> Result<Inline> {
    Inline::in_review(
        json!({
            "id": 21, "path":"src/a","pull_request_review_id": native_id,
            "user":{"id":-2,"login":"actions"},
            "body":crate::service::finding_body(crate::service::CLAIM_ID)
        }),
        review,
        "me",
    )
}

fn actions_review() -> Review {
    serde_json::from_value(json!({"id":7,"state":"COMMENT","user":{"id":-2,"login":"actions"}}))
        .unwrap()
}

fn hooray_status(comment: &Inline) -> Status {
    let reaction =
        serde_json::from_value(json!({"content":"hooray","user":{"login":"me"}})).unwrap();
    ViewerState::for_viewer(vec![reaction], "me", comment.service_finding.is_some()).status
}

#[test]
fn a_published_actions_finding_counts_the_viewers_dismissal() {
    let comment = marked_comment(&actions_review(), Some(7)).unwrap();
    assert!(comment.service_finding.is_some());
    assert_eq!(hooray_status(&comment), Status::Dismissed);
    assert!(json!(comment).get("serviceFinding").is_none());
}

#[test]
fn a_display_review_id_does_not_authorize_a_dismissal() {
    let comment = marked_comment(&actions_review(), None).unwrap();
    assert_eq!(comment.pull_request_review_id, 7);
    assert!(comment.service_finding.is_none());
    assert_eq!(hooray_status(&comment), Status::Pending);
}

#[test]
fn a_marker_for_another_review_cannot_count_as_a_dismissal() {
    let error = marked_comment(&actions_review(), Some(8)).unwrap_err();
    assert!(error.to_string().contains("another review"));
}

#[test]
fn an_actions_marker_under_a_human_review_is_not_dismissible() {
    let mut review = actions_review();
    review.user.id = Some(10);
    review.user.login = Some("reviewer".into());
    assert_eq!(
        hooray_status(&marked_comment(&review, Some(7)).unwrap()),
        Status::Pending
    );
}

#[test]
fn a_draft_review_cannot_supply_a_dismissal() {
    let mut review = actions_review();
    review.state = "PENDING".into();
    assert_eq!(
        hooray_status(&marked_comment(&review, Some(7)).unwrap()),
        Status::Pending
    );
}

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
fn published_review_accepts_the_maximum_safe_anchor() {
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
