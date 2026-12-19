use super::summary;
use crate::model::{
    Comments, Conversation, FindingState, Inline, Issue, Issues, Kind, Pull, Review, Reviews,
    Snapshot, Status, User,
};
use serde_json::{Value, json};

pub(super) fn example() -> Snapshot {
    let dev = User {
        login: Some("dev".into()),
        ..User::default()
    };
    let reviews = Reviews {
        records: vec![
            Review {
                id: 7,
                body: "Missing".into(),
                ..Review::default()
            },
            Review {
                id: 8,
                user: dev.clone(),
                body: "Review".into(),
                state: "COMMENT".into(),
                submitted_at: Some("2026-03-02".into()),
                backing_comment_id: Some(25),
                ..Review::default()
            },
        ],
        ..Reviews::default()
    };
    let issue_comments = Issues {
        records: vec![
            Issue {
                id: 44,
                kind: Kind::Reply,
                user: dev.clone(),
                reply_to: Some(31),
                body: "> Replying to review comment #31\n\nSent | here".into(),
                created_at: Some("2026-03-01".into()),
                ..Issue::default()
            },
            Issue {
                id: 45,
                kind: Kind::Reply,
                user: dev.clone(),
                reply_to: Some(25),
                body: "> Replying to review #25\n\nUpdated".into(),
                ..Issue::default()
            },
        ],
        ..Issues::default()
    };
    let conversation = Conversation {
        comments: vec![
            Inline {
                id: 30,
                user: dev.clone(),
                path: "a\tb.md".into(),
                original_position: 4,
                extra_lines_count: 2,
                body: "Question?\nPlease".into(),
                created_at: Some("2026-02-01".into()),
                finding: FindingState {
                    status: Some(Status::Disagreed),
                    ..FindingState::default()
                },
                ..Inline::default()
            },
            Inline {
                id: 31,
                kind: Kind::Reply,
                user: dev,
                reply_to: Some(30),
                body: "<!-- gh-feedback:reply-to:30 -->\n\nFirst".into(),
                created_at: Some("2026-03-03".into()),
                ..Inline::default()
            },
        ],
        ..Conversation::default()
    };
    Snapshot {
        schema: "pr-feedback.snapshot",
        version: 1,
        host: "example.test".into(),
        slug: "org/demo".into(),
        pr: 5,
        viewer: "dev".into(),
        limit: 30,
        stable: true,
        diagnostics: Vec::new(),
        comments: Comments {
            reviews,
            issue_comments,
            conversations: vec![conversation],
            ..Comments::default()
        },
        pull: Pull {
            number: 5,
            title: "Change".into(),
            html_url: "https://example.test/5".into(),
            ..Pull::default()
        },
    }
}

#[test]
fn tsv_escapes_cells_and_merges_nested_replies_in_time_order() {
    assert_eq!(
        summary(&example(), true, false, true).unwrap(),
        concat!(
            "ID\tTIMESTAMP\tSTATUS\tAUTHOR\tLOCATION\tBODY\tRESPONSES\n",
            "\t\tpending\tghost\t\tMissing\t\n",
            "30\t2026-02-01\tdisagreed\tdev\ta\\tb.md:6\tQuestion?\\nPlease\t@dev 2026-03-01: Sent \\| here|@dev 2026-03-03: First\n",
            "25\t2026-03-02\tpending\tdev\t\tReview\t@dev : Updated"
        )
    );
}

#[test]
fn pretty_shows_unresolved_disagreement_as_done_even_with_hide_resolved() {
    assert_eq!(
        summary(&example(), true, false, false).unwrap(),
        concat!(
            "PR #5: Change\nhttps://example.test/5\n\nPENDING (2)\n\n",
            "nonactionable review #7    pending  @ghost\n  Missing\n\n",
            "#25  2026-03-02  pending  @dev\n  Review\n  > @dev :\n    Updated\n\n",
            "DONE (1)\n\n#30  2026-02-01  disagreed  @dev  a\tb.md:6\n  Question?\n  Please\n",
            "  > @dev 2026-03-01:\n    Sent | here\n  > @dev 2026-03-03:\n    First\n"
        )
    );
}

#[test]
fn json_uses_native_ids_and_omits_resolved_threads_and_done_issues() {
    let mut snapshot = example();
    snapshot.comments.conversations[0].resolver = Some(User::default());
    snapshot.comments.issue_comments.records.push(Issue {
        id: 49,
        body: "Done".into(),
        finding: FindingState {
            status: Some(Status::Disagreed),
            ..FindingState::default()
        },
        ..Issue::default()
    });
    let text = summary(&snapshot, true, true, true).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&text).unwrap(),
        json!({
            "prNumber":5,"prUrl":"https://example.test/5","prTitle":"Change",
            "items":[
                {"id":null,"actionable":false,"reviewId":7,"timestamp":"","status":"pending","author":"ghost","location":"","body":"Missing","responses":[]},
                {"id":25,"actionable":true,"reviewId":8,"timestamp":"2026-03-02","status":"pending","author":"dev","location":"","body":"Review",
                    "responses":[{"author":"dev","timestamp":"","body":"Updated"}]}
            ]
        })
    );
}

#[test]
fn resolved_thread_without_final_reaction_stays_in_progress() {
    let mut snapshot = example();
    let thread = &mut snapshot.comments.conversations[0];
    thread.resolver = Some(User::default());
    thread.comments[0].finding.status = Some(Status::AwaitingReply);
    let text = summary(&snapshot, false, true, false).unwrap();
    let output: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(output["items"][1]["status"], "in-progress");
}

#[test]
fn unstable_summary_reports_recovery_instead_of_partial_results() {
    let snapshot = Snapshot {
        stable: false,
        diagnostics: vec!["changed".into()],
        ..example()
    };
    let output: Value = serde_json::from_str(&super::snapshot(&snapshot, true).unwrap()).unwrap();
    assert_eq!(output["stable"], false);
    assert_eq!(output["diagnostics"], json!(["changed"]));
    assert!(output.get("summary").is_none());
    assert_eq!(
        summary(&snapshot, false, true, false)
            .unwrap_err()
            .to_string(),
        "Feedback changed between complete passes; rerun summary or inspect snapshot."
    );
}

#[test]
fn tsv_escapes_control_characters_in_metadata_and_entire_reply_once() {
    let mut snapshot = example();
    let comments = &mut snapshot.comments;
    comments.reviews.records.clear();
    comments.conversations.clear();
    comments.issue_comments.records = vec![
        Issue {
            id: 501,
            user: User {
                login: Some("a\tb".into()),
                ..User::default()
            },
            created_at: Some("date\ntime".into()),
            body: "Finding".into(),
            finding: FindingState {
                status: Some(Status::Pending),
                ..FindingState::default()
            },
            ..Issue::default()
        },
        Issue {
            id: 502,
            user: User {
                login: Some("a|b".into()),
                ..User::default()
            },
            created_at: Some("t\tz".into()),
            kind: Kind::Reply,
            reply_to: Some(501),
            body: "> Replying to comment #501\n\nline\nnext\r\tpipe|slash\\".into(),
            ..Issue::default()
        },
    ];
    assert_eq!(
        summary(&snapshot, false, false, true).unwrap(),
        concat!(
            "ID\tTIMESTAMP\tSTATUS\tAUTHOR\tLOCATION\tBODY\tRESPONSES\n",
            "501\tdate\\ntime\tpending\ta\\tb\t\tFinding\t@a\\|b t\\tz: line\\nnext\\r\\tpipe\\|slash\\\\"
        )
    );
}
