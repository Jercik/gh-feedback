use super::*;
use crate::actions;
use httpmock::Then;
use httpmock::prelude::*;

fn prepare(server: &MockServer, reviews: Value) {
    server.mock(|when, then| {
        when.method(GET).path("/api/v1/settings/api");
        then.json_body(json!({"max_response_items":100}));
    });
    server.mock(|when, then| {
        when.method(GET)
            .path("/api/v1/repos/owner/repo/pulls/7/reviews");
        then.header("X-Total-Count", "2").json_body(reviews);
    });
}
fn issue_record(server: &MockServer) {
    prepare(server, json!([]));
    server.mock(|when,then|{
        when.method(GET).path("/api/v1/repos/owner/repo/issues/comments/401");
        then.json_body(json!({"id":401,"pull_request_url":"https://forge.test/owner/repo/pulls/7","user":{"login":"reviewer"}}));
    });
}

fn issue(server: &MockServer, reactions: Value) {
    issue_record(server);
    server.mock(|when, then| {
        when.method(GET)
            .path("/api/v1/repos/owner/repo/issues/comments/401/reactions");
        then.json_body(reactions);
    });
}
fn reply<'a>(server: &'a MockServer, user: &str) -> httpmock::Mock<'a> {
    server.mock(|when, then| {
        when.method(POST)
            .path("/api/v1/repos/owner/repo/issues/7/comments")
            .header("Content-Type", "application/json")
            .json_body(json!({"body":"> Replying to comment #401\n\nNoted"}));
        then.status(201).json_body(
            json!({"id":501,"html_url":"https://forge.test/reply","user":{"login":user}}),
        );
    })
}
fn reaction<'a>(
    server: &'a MockServer,
    method: Method,
    name: &str,
    status: u16,
) -> httpmock::Mock<'a> {
    server.mock(|when, then| {
        when.method(method)
            .path("/api/v1/repos/owner/repo/issues/comments/401/reactions")
            .json_body(json!({"content":name}));
        then.status(status);
    })
}

#[test]
fn agreement_replies_and_replaces_active_status_without_touching_other_reactions() -> Result<()> {
    let server = MockServer::start();
    issue(
        &server,
        json!([{"content":"eyes","user":{"login":"maintainer"}},{"content":"eyes","user":{"login":"maintainer"}},{"content":"heart","user":{"login":"maintainer"}},{"content":"rocket","user":{"login":"other"}}]),
    );
    let heart = reaction(&server, DELETE, "heart", 204);
    let rocket = reaction(&server, DELETE, "rocket", 204);
    let posted = reply(&server, "maintainer");
    let agreed = reaction(&server, POST, "+1", 204);
    let removed = reaction(&server, DELETE, "eyes", 204);
    actions::run(
        &fixture(&server),
        actions::Verb::Respond(actions::Response::Agree),
        401,
        "Noted",
        false,
    )?;
    posted.assert();
    agreed.assert();
    removed.assert();
    heart.assert_calls(0);
    rocket.assert_calls(0);
    Ok(())
}
#[test]
fn dry_run_neither_posts_nor_removes_the_viewers_reaction() -> Result<()> {
    let server = MockServer::start();
    issue(
        &server,
        json!([{"content":"eyes","user":{"login":"maintainer"}}]),
    );
    let deletes = server.mock(|when, then| {
        when.method(DELETE);
        then.status(204);
    });
    let writes = server.mock(|when, then| {
        when.method(POST);
        then.status(500);
    });
    actions::run(
        &fixture(&server),
        actions::Verb::Respond(actions::Response::Disagree),
        401,
        "Noted",
        true,
    )?;
    writes.assert_calls(0);
    deletes.assert_calls(0);
    Ok(())
}

#[test]
fn ask_rejects_an_agreed_comment_but_reply_succeeds() -> Result<()> {
    let server = MockServer::start();
    issue(
        &server,
        json!([{"content":"+1","user":{"login":"maintainer"}}]),
    );
    let posted = reply(&server, "maintainer");
    let forge = fixture(&server);
    assert_eq!(
        actions::run(
            &forge,
            actions::Verb::Respond(actions::Response::Ask),
            401,
            "Noted",
            false
        )
        .unwrap_err()
        .to_string(),
        "Error: Item #401 is already \"agreed\". 'start' can reopen a conversation you resolved. To clear your final status, use 'start 401' on the same PR first."
    );
    posted.assert_calls(0);
    actions::run(&forge, actions::Verb::Reply, 401, "Noted", false)?;
    posted.assert();
    Ok(())
}

#[test]
fn another_account_posting_stops_followup_reactions() {
    let server = MockServer::start();
    issue(&server, Value::Null);
    let posted = reply(&server, "other");
    let agreed = reaction(&server, POST, "+1", 204);
    let e = actions::run(
        &fixture(&server),
        actions::Verb::Respond(actions::Response::Agree),
        401,
        "Noted",
        false,
    )
    .unwrap_err();
    assert_eq!(
        e.to_string(),
        "Error: Forgejo POST repos/owner/repo/issues/7/comments landed as 'other' (ID 501), but fgj auth user names 'maintainer'. Do not repeat the POST. Before acting again, compare the token account with the login stored by fgj. Correct the login only if they differ."
    );
    posted.assert();
    agreed.assert_calls(0);
}
#[test]
fn a_failed_reaction_warns_against_repeating_the_post() {
    let server = MockServer::start();
    issue(&server, Value::Null);
    let posted = reply(&server, "maintainer");
    let rejected = reaction(&server, POST, "confused", 500);
    let e = actions::run(
        &fixture(&server),
        actions::Verb::Respond(actions::Response::Ask),
        401,
        "Noted",
        false,
    )
    .unwrap_err();
    assert!(e.to_string().contains("Warning: Question posted, but status update failed: Forgejo POST repos/owner/repo/issues/comments/401/reactions failed (500)"));
    let message = e.to_string();
    assert!(message.contains("Do not repeat ask. Before changing reactions, verify in Forgejo that the item still represents the finding you replied to. Stop if it changed or you cannot tell."));
    assert!(message.contains(
        "add confused. Remove your other status reactions (eyes, +1, -1, rocket, hooray)."
    ));
    assert!(!message.contains("conversation"));
    assert!(
        e.to_string()
            .ends_with("Reply URL: https://forge.test/reply")
    );
    posted.assert();
    rejected.assert();
}
#[test]
fn ack_restores_only_if_the_update_could_have_changed_reactions() {
    let server = MockServer::start();
    let writes = failed_ack(&server, AckFailure::AddRocket(403));
    writes.clear_eyes.assert_calls(0);
    writes.assert_rollback_calls(0);
}

#[test]
fn ack_restores_after_an_uncertain_add() {
    let server = MockServer::start();
    let writes = failed_ack(&server, AckFailure::AddRocket(500));
    writes.clear_eyes.assert_calls(0);
    writes.assert_rollback_calls(1);
}

#[test]
fn ack_restores_after_a_rejected_clear() {
    let server = MockServer::start();
    let writes = failed_ack(&server, AckFailure::ClearEyes(403));
    writes.clear_eyes.assert();
    writes.assert_rollback_calls(1);
}

enum AckFailure {
    AddRocket(u16),
    ClearEyes(u16),
}

struct AckWrites<'a> {
    clear_eyes: httpmock::Mock<'a>,
    remove_rocket: httpmock::Mock<'a>,
    restore_eyes: httpmock::Mock<'a>,
}

impl AckWrites<'_> {
    fn assert_rollback_calls(&self, expected: usize) {
        self.remove_rocket.assert_calls(expected);
        self.restore_eyes.assert_calls(expected);
    }
}

fn failed_ack(server: &MockServer, failure: AckFailure) -> AckWrites<'_> {
    let (add_status, clear_status) = match failure {
        AckFailure::AddRocket(status) => (status, 204),
        AckFailure::ClearEyes(status) => (204, status),
    };
    issue(
        server,
        json!([{"content":"eyes","user":{"login":"maintainer"}}]),
    );
    let add = reaction(server, POST, "rocket", add_status);
    let clear_eyes = reaction(server, DELETE, "eyes", clear_status);
    let remove_rocket = reaction(server, DELETE, "rocket", 204);
    let restore_eyes = reaction(server, POST, "eyes", 204);
    let error = actions::run(&fixture(server), actions::Verb::Ack, 401, "", false).unwrap_err();
    assert!(error.to_string().contains("failed ("), "{error}");
    add.assert();
    AckWrites {
        clear_eyes,
        remove_rocket,
        restore_eyes,
    }
}

#[test]
fn ack_restores_previous_status_even_on_partial_write() -> Result<()> {
    use std::{collections::BTreeSet, sync::Mutex};
    let server = MockServer::start();
    issue_record(&server);
    let reactions = Mutex::new(BTreeSet::from(["eyes".to_owned()]));
    server.mock(|when, then| {
        when.path("/api/v1/repos/owner/repo/issues/comments/401/reactions");
        then.respond_with(move |request| {
            let mut active = reactions.lock().unwrap();
            if request.method_str() == "GET" {
                let body: Vec<_> = active
                    .iter()
                    .map(|name| json!({"content":name,"user":{"login":"maintainer"}}))
                    .collect();
                return ureq::http::Response::new(json!(body).to_string()).into();
            }
            let data: Value = serde_json::from_slice(request.body_ref()).unwrap();
            let content = data["content"].as_str().unwrap();
            let code = match request.method_str() {
                "POST" => {
                    active.insert(content.to_owned());
                    204
                }
                "DELETE" => {
                    active.remove(content);
                    if content == "eyes" && active.contains("rocket") {
                        500
                    } else {
                        204
                    }
                }
                _ => 405,
            };
            ureq::http::Response::builder()
                .status(code)
                .body(String::new())
                .unwrap()
                .into()
        });
    });
    let forge = fixture(&server);
    let e = actions::run(&forge, actions::Verb::Ack, 401, "", false).unwrap_err();
    assert!(
        e.to_string()
            .contains("DELETE repos/owner/repo/issues/comments/401/reactions failed (500)")
    );
    let restored = forge.required_reactions(401)?;
    assert_eq!(restored.len(), 1);
    assert_eq!(restored[0].content, "eyes");
    Ok(())
}
#[test]
fn a_native_backing_id_wins_over_a_colliding_draft_id() -> Result<()> {
    let server = MockServer::start();
    prepare(
        &server,
        json!([
            {"id":91,"state":"PENDING","html_url":"pr#issuecomment-92","body":"Different review"},
            {"id":17,"state":"COMMENTED","html_url":"pr#issuecomment-91","body":"Looks good"}
        ]),
    );
    let posted = server.mock(|when, then| {
        when.method(POST)
            .path("/api/v1/repos/owner/repo/issues/7/comments")
            .json_body(json!({"body":"> Replying to review #91\n\nFixed"}));
        then.status(201)
            .json_body(json!({"id":501,"html_url":"url"}));
    });
    let forge = fixture(&server);
    actions::run(&forge, actions::Verb::Reply, 91, "Fixed", false)?;
    posted.assert();
    Ok(())
}

#[test]
fn viewer_reply_id_targets_the_original_finding_on_the_old_side() -> Result<()> {
    let server = MockServer::start();
    prepare(
        &server,
        json!([{"id":10,"state":"COMMENT"},{"id":11,"state":"PENDING"}]),
    );
    server.mock(|when, then| {
        when.method(GET)
            .path("/api/v1/repos/owner/repo/issues/comments/202");
        then.status(204);
    });
    server.mock(|when,then|{
        when.method(GET).path("/api/v1/repos/owner/repo/pulls/7/reviews/10/comments");
        then.json_body(json!([
            {"id":201,"body":"Please fix","path":"src/a","pull_request_review_id":10,"position":0,"original_position":42,"extra_lines_count":2},
            {"id":202,"body":"<!-- gh-feedback:reply-to:201 -->\n\nFirst reply","user":{"login":"maintainer"}}
        ]));
    });
    let posted=server.mock(|when,then|{
        when.method(POST).path("/api/v1/repos/owner/repo/pulls/7/reviews/10/comments")
        .json_body(json!({"body":"<!-- gh-feedback:reply-to:201 -->\n\nFixed","path":"src/a","old_position":42,"extra_lines_count":2}));
        then.status(201).json_body(json!({"id":501,"html_url":"url"}));
    });
    actions::run(&fixture(&server), actions::Verb::Reply, 202, "Fixed", false)?;
    posted.assert();
    Ok(())
}
fn orphan_inline_reply(server: &MockServer) {
    prepare(server, json!([{"id":10,"state":"COMMENT"}]));
    server.mock(|when, then| {
        when.method(GET)
            .path("/api/v1/repos/owner/repo/issues/comments/202");
        then.status(204);
    });
    server.mock(|when, then| {
        when.method(GET)
            .path("/api/v1/repos/owner/repo/pulls/7/reviews/10/comments");
        then.json_body(
            json!([{"id":202,"path":"src/a","position":3,"pull_request_review_id":10,
            "body":"<!-- gh-feedback:reply-to:201 -->\n\nMy reply","user":{"login":"maintainer"}}]),
        );
    });
}

#[test]
fn ack_cannot_mark_an_inline_reply_if_its_finding_disappeared() {
    let server = MockServer::start();
    orphan_inline_reply(&server);
    server.mock(|when, then| {
        when.method(GET)
            .path("/api/v1/repos/owner/repo/issues/comments/202/reactions");
        then.json_body(json!([]));
    });
    let writes = server.mock(|when, then| {
        when.method(POST);
        then.status(204);
    });
    let error = actions::run(&fixture(&server), actions::Verb::Ack, 202, "", false).unwrap_err();
    assert_eq!(
        error.to_string(),
        "Error: Inline reply #202 has no tracked finding. Use 'reply' to comment without changing status."
    );
    writes.assert_calls(0);
}

#[test]
fn an_inline_reply_without_a_finding_still_accepts_replies() -> Result<()> {
    let server = MockServer::start();
    orphan_inline_reply(&server);
    let posted=server.mock(|when,then|{
        when.method(POST).path("/api/v1/repos/owner/repo/pulls/7/reviews/10/comments")
            .json_body(json!({"body":"<!-- gh-feedback:reply-to:202 -->\n\nUpdated","path":"src/a","new_position":3}));
        then.status(201).json_body(json!({"id":501,"html_url":"https://forge.test/#501"}));
    });
    actions::run(
        &fixture(&server),
        actions::Verb::Reply,
        202,
        "Updated",
        false,
    )?;
    posted.assert();
    Ok(())
}

fn stable_inline_target(server: &MockServer, comments: &str) {
    inline_lookup(
        server,
        |then| then.body(comments),
        |then| then.json_body(json!([])),
    );
}

fn inline_lookup(
    server: &MockServer,
    comments: impl FnOnce(Then) -> Then,
    reactions: impl FnOnce(Then) -> Then,
) {
    prepare(server, json!([{"id":10,"state":"COMMENT"}]));
    server.mock(|when, then| {
        when.method(GET)
            .path("/api/v1/repos/owner/repo/issues/comments/401");
        then.status(204);
    });
    server.mock(|when, then| {
        when.method(GET)
            .path("/api/v1/repos/owner/repo/pulls/7/reviews/10/comments");
        comments(then);
    });
    server.mock(|when, then| {
        when.method(GET)
            .path("/api/v1/repos/owner/repo/issues/comments/401/reactions");
        reactions(then);
    });
}

#[test]
fn preview_refuses_an_unverifiable_reopen() {
    let server = MockServer::start();
    stable_inline_target(
        &server,
        &json!([
            {"id":401, "position":3, "pull_request_review_id":10,
             "resolver":{"login": "maintainer"}}
        ])
        .to_string(),
    );
    let error = actions::run(&fixture(&server), actions::Verb::Start, 401, "", true).unwrap_err();
    let report = error.to_string();
    assert!(
        report.starts_with("Refused 'start'. This attempt posted no reply and made no changes.")
            && report
                .contains("verify the first comment and who resolved the conversation in Forgejo")
            && report.contains(
                "Reason: Forgejo did not provide enough information to group the comments."
            ),
        "{report}"
    );
}

#[test]
fn disagree_preview_rejects_unverifiable_ownership_without_writing() {
    assert_disagreement_refused(true);
}

#[test]
fn disagree_checks_ownership_before_posting_a_reply() {
    assert_disagreement_refused(false);
}

fn assert_disagreement_refused(dry_run: bool) {
    let server = MockServer::start();
    stable_inline_target(
        &server,
        &json!([
            {"id":401, "position":3, "pull_request_review_id":10,
             "resolver":{"login": "maintainer"}}
        ])
        .to_string(),
    );
    let post = server.mock(|when, then| {
        when.method(POST);
        then.status(204);
    });
    let delete = server.mock(|when, then| {
        when.method(DELETE);
        then.status(204);
    });
    let error = actions::run(
        &fixture(&server),
        actions::Verb::Respond(actions::Response::Disagree),
        401,
        "Noted",
        dry_run,
    )
    .unwrap_err();
    let report = error.to_string();
    assert!(
        report.contains("Refused 'disagree'. This attempt posted no reply and made no changes.")
            && report.contains("verify the first comment and who resolved the conversation in Forgejo")
            && report.contains("Retry only when the conversation is open, someone else resolved it or the CLI can verify you resolved it.")
            && report.contains("Reason: Forgejo did not provide enough information to group the comments."),
        "{report}"
    );
    post.assert_calls(0);
    delete.assert_calls(0);
}

#[test]
fn start_checks_undated_ownership_before_changing_reactions() {
    let server = MockServer::start();
    stable_inline_target(
        &server,
        &json!([
            {"id":401, "path":"src/a", "position":3,
             "pull_request_review_id":10, "created_at":"2026-01-02T00:00:00Z"},
            {"id":402, "path":"src/a", "position":3,
             "pull_request_review_id":10, "resolver":{"login": "maintainer"}}
        ])
        .to_string(),
    );
    let post = server.mock(|when, then| {
        when.method(POST);
        then.status(204);
    });
    let delete = server.mock(|when, then| {
        when.method(DELETE);
        then.status(204);
    });
    let error = actions::run(&fixture(&server), actions::Verb::Start, 401, "", false).unwrap_err();
    assert!(
        format!("{error:#}").contains("Cannot verify the first comment"),
        "{error:#}"
    );
    post.assert_calls(0);
    delete.assert_calls(0);
}
#[test]
fn start_adds_eyes_to_the_finding_for_an_attached_reply_when_grouping_is_unknown() -> Result<()> {
    let server = MockServer::start();
    prepare(&server, json!([{"id":10,"state":"COMMENT"}]));
    server.mock(|when, then| {
        when.method(GET)
            .path("/api/v1/repos/owner/repo/issues/comments/399");
        then.status(204);
    });
    server.mock(|when,then|{
        when.method(GET).path("/api/v1/repos/owner/repo/pulls/7/reviews/10/comments");
        then.json_body(json!([
            {"id":401,"body":"Please fix","path":"src/a","position":3,"pull_request_review_id":10},
            {"id":400,"body":"<!-- gh-feedback:reply-to:401 -->","user":{"login":"maintainer"}},
            {"id":399,"body":"<!-- gh-feedback:reply-to:400 -->\n\nMy reply","user":{"login":"maintainer"}}
        ]));
    });
    server.mock(|when, then| {
        when.method(GET)
            .path("/api/v1/repos/owner/repo/issues/comments/401/reactions");
        then.json_body(json!([]));
    });
    let marked = reaction(&server, POST, "eyes", 204);
    actions::run(&fixture(&server), actions::Verb::Start, 399, "", false)?;
    marked.assert();
    Ok(())
}

#[test]
fn an_inline_reply_must_identify_one_addressable_finding_before_a_write() {
    reject_parent(
        json!([{"id":401},{"id":402},inline_reply_to(401),inline_reply_to(402)]),
        "conflicting copies of inline comment #399",
    )
}

#[test]
fn start_rejects_an_unaddressable_parent() {
    reject_parent(
        json!([{"id":MAX_SAFE + 1},inline_reply_to(MAX_SAFE + 1)]),
        "Invalid inline action target #9007199254740992",
    )
}
fn inline_reply_to(parent: u64) -> Value {
    json!({"id":399,"body":format!("<!-- gh-feedback:reply-to:{parent} -->"),"user":{"login":"maintainer"}})
}
fn reject_parent(records: Value, reason: &str) {
    let server = MockServer::start();
    prepare(&server, json!([{"id":10,"state":"COMMENT"}]));
    server.mock(|when, then| {
        when.method(GET)
            .path("/api/v1/repos/owner/repo/issues/comments/399");
        then.status(204);
    });
    server.mock(|when, then| {
        when.method(GET)
            .path("/api/v1/repos/owner/repo/pulls/7/reviews/10/comments");
        then.json_body(records);
    });
    let write = server.mock(|when, then| {
        when.method(POST);
        then.status(204);
    });
    let error = actions::run(&fixture(&server), actions::Verb::Start, 399, "", false).unwrap_err();
    assert!(error.to_string().contains(reason), "{error:#}");
    write.assert_calls(0);
}

#[test]
fn draft_and_unconfirmed_ids_never_authorize_writes() {
    let server = MockServer::start();
    prepare(
        &server,
        json!([{"id":91,"state":"PENDING","html_url":"pr#issuecomment-201"}]),
    );
    server.mock(|when, then| {
        when.method(GET)
            .path("/api/v1/repos/owner/repo/issues/comments/91");
        then.json_body(json!({"id":91,"issue_url":"https://forge.test/issues/17"}));
    });
    let writes = server.mock(|when, then| {
        when.method(POST);
        then.status(500);
    });
    let forge = fixture(&server);
    assert_eq!(
        actions::run(&forge, actions::Verb::Reply, 201, "Fixed", false)
            .unwrap_err()
            .to_string(),
        "Error: Could not find item #201 in Forgejo PR #7."
    );
    assert_eq!(
        actions::run(&forge, actions::Verb::Reply, 91, "Fixed", false)
            .unwrap_err()
            .to_string(),
        "Error: Could not find item #91 in Forgejo PR #7."
    );
    writes.assert_calls(0);
}

#[test]
fn starting_a_plain_item_clears_a_stray_dismissal_marker() -> Result<()> {
    let server = MockServer::start();
    issue(
        &server,
        json!([{"content":"hooray","user":{"login":"maintainer"}}]),
    );
    let started = reaction(&server, POST, "eyes", 204);
    let cleared = reaction(&server, DELETE, "hooray", 204);
    actions::run(&fixture(&server), actions::Verb::Start, 401, "", false)?;
    started.assert();
    cleared.assert();
    Ok(())
}

#[test]
fn a_status_update_on_a_pr_reply_names_its_root_without_writing() -> Result<()> {
    let server = MockServer::start();
    prepare(&server, json!([]));
    let attached = json!({"id":401,"pull_request_url":"https://forge.test/owner/repo/pulls/7","user":{"login":"maintainer"},"body":"> Replying to comment #400\n\nThanks"});
    server.mock(|when, then| {
        when.method(GET)
            .path("/api/v1/repos/owner/repo/issues/comments/401");
        then.json_body(attached.clone());
    });
    server.mock(|when, then| {
        when.method(GET)
            .path("/api/v1/repos/owner/repo/issues/7/comments");
        then.header("X-Total-Count", "3").json_body(json!([
            {"id":399,"user":{"login":"reviewer"},"body":"Please check"},
            {"id":400,"user":{"login":"maintainer"},"body":"> Replying to comment #399\n\nDone"},
            attached
        ]));
    });
    let writes = server.mock(|when, then| {
        when.method(POST).path_includes("/reactions");
        then.status(204);
    });
    let posted = reply(&server, "maintainer");
    let forge = fixture(&server);
    let error = actions::run(&forge, actions::Verb::Ack, 401, "", false).unwrap_err();
    assert_eq!(
        error.to_string(),
        "Error: Comment #401 is a reply, not a tracked item. Change the status of #399 instead."
    );
    writes.assert_calls(0);
    actions::run(&forge, actions::Verb::Reply, 401, "Noted", false)?;
    posted.assert();
    Ok(())
}

fn marker_comment(
    server: &MockServer,
    id: u64,
    comment: Value,
    comments: Value,
) -> httpmock::Mock<'_> {
    prepare(server, json!([]));
    server.mock(|when, then| {
        when.method(GET)
            .path("/api/v1/repos/owner/repo/issues/7/comments");
        then.header(
            "X-Total-Count",
            comments.as_array().unwrap().len().to_string(),
        )
        .json_body(comments);
    });
    let path = format!("/api/v1/repos/owner/repo/issues/comments/{id}");
    server.mock(|when, then| {
        when.method(GET).path(&path);
        then.json_body(comment);
    });
    server.mock(|when, then| {
        when.method(GET).path(format!("{path}/reactions"));
        then.json_body(json!([]));
    });
    server.mock(|when, then| {
        when.method(POST)
            .path(format!("{path}/reactions"))
            .json_body(json!({"content":"rocket"}));
        then.status(204);
    })
}

#[test]
fn an_orphan_marker_keeps_independent_status() -> Result<()> {
    let server = MockServer::start();
    let standalone = json!({"id":401,"user":{"login":"maintainer"},"body":"> Replying to comment #99\n\nMissing","pull_request_url":"https://forge.test/owner/repo/pulls/7"});
    let marked = marker_comment(&server, 401, standalone.clone(), json!([standalone]));
    actions::run(&fixture(&server), actions::Verb::Ack, 401, "", false)?;
    marked.assert();
    Ok(())
}

#[test]
fn another_authors_marker_keeps_independent_status() -> Result<()> {
    let server = MockServer::start();
    let other = json!({"id":402,"user":{"login":"someone"},"body":"> Replying to comment #401\n\nCopied","pull_request_url":"https://forge.test/owner/repo/pulls/7"});
    let marked = marker_comment(
        &server,
        402,
        other.clone(),
        json!([{"id":401,"user":{"login":"maintainer"},"body":"Root"},other]),
    );
    actions::run(&fixture(&server), actions::Verb::Ack, 402, "", false)?;
    marked.assert();
    Ok(())
}

fn disappearing_inline_target(server: &MockServer, reactions: Value) {
    changing_inline_target(
        server,
        reactions,
        json!([{"id":401,"path":"src/a","position":3,"pull_request_review_id":10,"resolver":{"login":"maintainer"}}]),
        json!([]),
    );
}

fn changing_inline_target(server: &MockServer, reactions: Value, before: Value, after: Value) {
    inline_lookup(server, successive_json(before, after), |then| {
        then.json_body(reactions)
    });
}

fn successive_json(before: Value, after: Value) -> impl FnOnce(Then) -> Then {
    use std::sync::atomic::{AtomicBool, Ordering};
    move |then| {
        let first = AtomicBool::new(true);
        then.respond_with(move |_| {
            let body = if first.swap(false, Ordering::Relaxed) {
                &before
            } else {
                &after
            };
            ureq::http::Response::new(body.to_string()).into()
        })
    }
}

#[test]
fn start_stops_if_a_concurrent_acknowledgment_changed_the_markers() {
    let server = MockServer::start();
    inline_lookup(
        &server,
        successive_json(
            json!([{"id":401,"path":"src/a","position":3,"pull_request_review_id":10}]),
            json!([{"id":401,"path":"src/a","position":3,"pull_request_review_id":10,"resolver":{"login":"maintainer"}}]),
        ),
        successive_json(
            json!([]),
            json!([{"content":"rocket","user":{"login":"maintainer"}}]),
        ),
    );
    let deletes = server.mock(|when, then| {
        when.method(DELETE);
        then.status(204);
    });
    let writes = server.mock(|when, then| {
        when.method(POST);
        then.status(204);
    });
    let error = actions::run(&fixture(&server), actions::Verb::Start, 401, "", false).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("Status reactions on #401 changed"),
        "{error:#}"
    );
    deletes.assert_calls(0);
    writes.assert_calls(0);
}
#[test]
fn start_reopens_a_newly_owned_conversation_before_adding_eyes() -> Result<()> {
    let server = MockServer::start();
    changing_inline_target(
        &server,
        json!([]),
        json!([{"id":401,"path":"src/a","position":3,"pull_request_review_id":10}]),
        json!([{"id":401,"path":"src/a","position":3,"pull_request_review_id":10,"resolver":{"login":"maintainer"}}]),
    );
    let (writer, events) = std::sync::mpsc::channel();
    let closed = writer.clone();
    server.mock(|when, then| {
        when.method(DELETE)
            .path("/api/v1/repos/owner/repo/pulls/7/reviews/10/comments/401/resolution");
        then.respond_with(move |_| {
            closed.send("reopen").unwrap();
            ureq::http::Response::new(
                json!({"id":401,"pull_request_review_id":10,"resolver":null}).to_string(),
            )
            .into()
        });
    });
    server.mock(|when, then| {
        when.method(POST)
            .path("/api/v1/repos/owner/repo/issues/comments/401/reactions")
            .json_body(json!({"content":"eyes"}));
        then.respond_with(move |_| {
            writer.send("eyes").unwrap();
            ureq::http::Response::new(json!({"user":{"login":"maintainer"}}).to_string()).into()
        });
    });
    actions::run(&fixture(&server), actions::Verb::Start, 401, "", false)?;
    assert_eq!(events.try_iter().collect::<Vec<_>>(), ["reopen", "eyes"]);
    Ok(())
}

#[test]
fn start_reports_a_confirmed_reopening_when_eyes_are_rejected() {
    let server = MockServer::start();
    let comments = json!([{"id":401,"path":"src/a","position":3,"pull_request_review_id":10,"resolver":{"login":"maintainer"}}]);
    changing_inline_target(
        &server,
        json!([{"content":"rocket","user":{"login":"maintainer"}}]),
        comments.clone(),
        comments,
    );
    let reopened = server.mock(|when, then| {
        when.method(DELETE)
            .path("/api/v1/repos/owner/repo/pulls/7/reviews/10/comments/401/resolution");
        then.status(200)
            .json_body(json!({"id":401,"pull_request_review_id":10,"resolver":null}));
    });
    let eyes = reaction(&server, POST, "eyes", 403);
    let remove = reaction(&server, DELETE, "rocket", 204);
    let error = actions::run(&fixture(&server), actions::Verb::Start, 401, "", false).unwrap_err();
    let report = error.to_string();
    assert!(
        report.contains(
            "Reopened the conversation for #401, but could not confirm the reaction update"
        ) && report.contains("403")
            && report.contains("Check your reactions in Forgejo before retrying."),
        "{report}"
    );
    reopened.assert();
    eyes.assert();
    remove.assert_calls(0);
}

#[test]
fn start_does_not_report_reopening_an_open_conversation_when_eyes_are_rejected() {
    let server = MockServer::start();
    let comments =
        json!([{"id":401,"path":"src/a","position":3,"pull_request_review_id":10,"resolver":null}]);
    inline_lookup(
        &server,
        |then| then.json_body(comments),
        |then| then.json_body(json!([])),
    );
    let eyes = reaction(&server, POST, "eyes", 403);
    let error = actions::run(&fixture(&server), actions::Verb::Start, 401, "", false).unwrap_err();
    let report = format!("{error:#}");
    assert!(report.contains("403"), "{report}");
    assert!(!report.contains("Reopened the conversation"), "{report}");
    assert!(
        !report.contains("Check your reactions in Forgejo before retrying."),
        "{report}"
    );
    eyes.assert();
}

#[test]
fn start_stops_if_the_second_listing_omits_only_the_resolver() {
    start_stops_before_writing(
        json!([{"id":401,"path":"src/a","position":3,"pull_request_review_id":10,"user":{"login":"maintainer"}}]),
        "Forgejo omitted the resolver for #401 after reporting that you resolved the conversation. Before retrying start, verify the first comment and who resolved the conversation in Forgejo. Stop if uncertain. If you resolved it but the CLI cannot verify that, restore missing grouping or resolver data, or reopen manually and confirm the conversation is open. Retry only when the conversation is open, someone else resolved it or the CLI can verify you resolved it.",
    );
}

#[test]
fn start_marks_an_explicitly_open_conversation_without_reopening_it() -> Result<()> {
    let server = MockServer::start();
    changing_inline_target(
        &server,
        json!([]),
        json!([{"id":401,"path":"src/a","position":3,"pull_request_review_id":10,"resolver":{"login":"maintainer"}}]),
        json!([{"id":401,"path":"src/a","position":3,"pull_request_review_id":10,"resolver":null}]),
    );
    let deletes = server.mock(|when, then| {
        when.method(DELETE);
        then.status(204);
    });
    let marked = reaction(&server, POST, "eyes", 204);
    actions::run(&fixture(&server), actions::Verb::Start, 401, "", false)?;
    deletes.assert_calls(0);
    marked.assert();
    Ok(())
}

#[test]
fn start_keeps_a_new_resolvers_resolution_and_adds_eyes() -> Result<()> {
    let server = MockServer::start();
    changing_inline_target(
        &server,
        json!([]),
        json!([{"id":401,"path":"src/a","position":3,"pull_request_review_id":10,"resolver":{"login":"maintainer"}}]),
        json!([{"id":401,"path":"src/a","position":3,"pull_request_review_id":10,"resolver":{"login":"other"}}]),
    );
    let deletes = server.mock(|when, then| {
        when.method(DELETE);
        then.status(204);
    });
    let marked = reaction(&server, POST, "eyes", 204);
    actions::run(&fixture(&server), actions::Verb::Start, 401, "", false)?;
    deletes.assert_calls(0);
    marked.assert();
    Ok(())
}

#[test]
fn start_stops_when_the_finding_becomes_an_orphan_reply() {
    start_stops_before_writing(
        json!([{"id":401,"path":"src/a","position":3,"pull_request_review_id":10,"user":{"login":"maintainer"},"body":"<!-- gh-feedback:reply-to:999 -->","resolver":{"login":"maintainer"}}]),
        "inline comment #401 is now a reply",
    );
}

#[test]
fn start_stops_when_the_second_listing_loses_ownership_evidence() {
    start_stops_before_writing(
        json!([{"id":401,"position":3,"pull_request_review_id":10}]),
        "not provide enough information to group the comments. Before retrying start",
    );
}

#[test]
fn start_explains_recovery_when_the_recheck_finds_an_undated_sibling() {
    start_stops_before_writing(
        json!([
            {"id":401,"path":"src/a","position":3,"pull_request_review_id":10,"created_at":"2026-01-02T00:00:00Z","resolver":{"login":"maintainer"}},
            {"id":402,"path":"src/a","position":3,"pull_request_review_id":10}
        ]),
        "missing or invalid created_at on #402. Check that comment in Forgejo before retrying. Before retrying start, verify the first comment and who resolved the conversation in Forgejo.",
    );
}

fn start_stops_before_writing(after: Value, reason: &str) {
    let server = MockServer::start();
    changing_inline_target(
        &server,
        json!([]),
        json!([{"id":401,"path":"src/a","position":3,"pull_request_review_id":10,"user":{"login":"maintainer"},"resolver":{"login":"maintainer"}}]),
        after,
    );
    let deletes = server.mock(|when, then| {
        when.method(DELETE);
        then.status(204);
    });
    let writes = server.mock(|when, then| {
        when.method(POST);
        then.status(204);
    });
    let error = actions::run(&fixture(&server), actions::Verb::Start, 401, "", false).unwrap_err();
    assert!(error.to_string().contains(reason), "{error:#}");
    writes.assert_calls(0);
    deletes.assert_calls(0);
}

#[test]
fn a_missing_target_on_the_reopen_read_stops_start_before_reactions() {
    let server = MockServer::start();
    disappearing_inline_target(
        &server,
        json!([{"content":"rocket","user":{"login":"maintainer"}}]),
    );
    let deletes = server.mock(|when, then| {
        when.method(DELETE);
        then.status(204);
    });
    let writes = server.mock(|when, then| {
        when.method(POST);
        then.status(204);
    });
    let error = actions::run(&fixture(&server), actions::Verb::Start, 401, "", false).unwrap_err();
    assert_eq!(
        error.to_string(),
        "Stopped before reopening or changing reactions: could not find inline comment #401"
    );
    writes.assert_calls(0);
    deletes.assert_calls(0);
}

#[test]
fn a_missing_target_after_disagreement_reports_the_completed_writes() {
    let server = MockServer::start();
    disappearing_inline_target(&server, json!([]));
    let error = disagreement_failure(&server);
    assert_eq!(
        error.to_string(),
        "Warning: Reply posted and status set to disagreed, but the conversation state for this outcome is unconfirmed: could not find inline comment #401\nDo not repeat disagree. Run: PR_FEEDBACK_FORGEJO_API_HOST='forge.test' pr-feedback snapshot --repo owner/repo --pr 7\nCheck the conversation only in a stable snapshot (exit 0). Stop and review the original finding in Forgejo. Do not change the conversation unless you can confirm that the target is still the same finding, not a reply or a different claim, and that your status matches your posted reply. Verify which comments belong together, then verify the first comment and who resolved the conversation in Forgejo. Stop if uncertain. A null resolver in the snapshot may mean the server omitted it. Reopen only if you are still the resolver.\nReply URL: https://forge.test/reply"
    );
}

#[test]
fn a_changed_finding_after_disagreement_asks_for_a_comment_comparison() {
    let server = MockServer::start();
    prepare(
        &server,
        json!([{"id":10,"state":"COMMENT","user":{"id":-2,"login":"forgejo-actions"}}]),
    );
    server.mock(|when, then| {
        when.method(GET)
            .path("/api/v1/repos/owner/repo/issues/comments/401");
        then.status(204);
    });
    let before = json!([{"id":401,"path":"src/a","position":3,"pull_request_review_id":10,"user":{"id":-2,"login":"forgejo-actions"},"body":"Plain comment","resolver":{"login":"maintainer"}}]);
    let mut after = before.clone();
    after[0]["body"] = crate::service::finding_body(crate::service::CLAIM_ID).into();
    server.mock(|when, then| {
        when.method(GET)
            .path("/api/v1/repos/owner/repo/pulls/7/reviews/10/comments");
        successive_json(before, after)(then);
    });
    server.mock(|when, then| {
        when.method(GET)
            .path("/api/v1/repos/owner/repo/issues/comments/401/reactions");
        then.json_body(json!([]));
    });
    let error = disagreement_failure(&server).to_string();
    assert!(
        error.contains("The review-service finding on inline comment #401 changed. Stop and compare the current comment in Forgejo with the original finding.\nDo not repeat disagree."),
        "{error}"
    );
}

fn finding_becomes_reply(server: &MockServer) {
    changing_inline_target(
        server,
        json!([]),
        json!([{"id":401,"path":"src/a","position":3,"pull_request_review_id":10,"user":{"login":"maintainer"},"resolver":{"login":"maintainer"}}]),
        json!([{"id":401,"path":"src/a","position":3,"pull_request_review_id":10,"user":{"login":"maintainer"},"body":"<!-- gh-feedback:reply-to:999 -->","resolver":{"login":"maintainer"}}]),
    );
}

#[test]
fn ack_restores_reactions_when_a_finding_becomes_a_reply() {
    let server = MockServer::start();
    finding_becomes_reply(&server);
    let add = reaction(&server, POST, "rocket", 204);
    let remove = reaction(&server, DELETE, "rocket", 204);
    let error = actions::run(&fixture(&server), actions::Verb::Ack, 401, "", false).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("inline comment #401 is now a reply"),
        "{error:#}"
    );
    assert!(
        !error.to_string().contains("may already have resolved"),
        "{error:#}"
    );
    add.assert();
    remove.assert();
}

#[test]
fn agreement_warns_about_the_posted_reply_when_the_target_becomes_a_reply() {
    let server = MockServer::start();
    finding_becomes_reply(&server);
    let reply = server.mock(|when, then| {
        when.method(POST)
            .path("/api/v1/repos/owner/repo/pulls/7/reviews/10/comments");
        then.status(201).json_body(
            json!({"id":501,"html_url":"https://forge.test/reply","user":{"login":"maintainer"}}),
        );
    });
    let added = reaction(&server, POST, "+1", 204);
    let error = actions::run(
        &fixture(&server),
        actions::Verb::Respond(actions::Response::Agree),
        401,
        "Noted",
        false,
    )
    .unwrap_err();
    let warning = error.to_string();
    assert!(
        warning.contains("Reply posted and status set to agreed")
            && warning.contains("inline comment #401 is now a reply")
            && warning.contains("Do not repeat agree.")
            && warning.contains("Stop and review the original finding")
            && warning.ends_with("Stop and review the original finding in Forgejo. Do not change the conversation unless you can confirm that the target is still the same finding, not a reply or a different claim, and that your status matches your posted reply. Verify that the selected snapshot conversation contains exactly the same comments as the Forgejo conversation, including replies, and that its anchorId identifies the first comment. Stop if grouping or order is uncertain. Verify in Forgejo that the conversation is open. A null resolver in the snapshot may mean the server omitted it. Confirm that the target is not from vercel and your status on every other non-vercel finding in that conversation is one of: agreed, acknowledged, dismissed. Leave the conversation open if any check fails or is uncertain.\nReply URL: https://forge.test/reply")
            && !warning.contains("Resolve only if"),
        "{warning}"
    );
    reply.assert();
    added.assert();
}

#[test]
fn disagree_rejects_an_omitted_resolver_after_verified_ownership() {
    let server = MockServer::start();
    changing_inline_target(
        &server,
        json!([]),
        json!([{"id":401,"path":"src/a","position":3,"pull_request_review_id":10,"user":{"login":"maintainer"},"resolver":{"login":"maintainer"}}]),
        json!([{"id":401,"path":"src/a","position":3,"pull_request_review_id":10,"user":{"login":"maintainer"}}]),
    );
    let warning = disagreement_failure(&server).to_string();
    assert!(warning.contains("Forgejo omitted the resolver for #401 after reporting that you resolved the conversation.")
        && warning.contains("Do not repeat disagree.")
        && !warning.contains("retrying start"), "{warning}");
}

#[test]
fn disagreement_never_reopens_a_finding_that_became_a_reply() {
    let server = MockServer::start();
    finding_becomes_reply(&server);
    let error = disagreement_failure(&server);
    let warning = error.to_string();
    assert!(
        warning.contains("Reply posted and status set to disagreed")
            && warning.contains("inline comment #401 is now a reply")
            && warning.contains("Do not repeat disagree.")
            && warning.contains("Stop and review the original finding")
            && warning.contains("Reopen only if you are still the resolver")
            && warning.contains("A null resolver in the snapshot may mean the server omitted it.")
            && !warning.contains("Leave the conversation open if")
            && !warning.contains("Resolve only if"),
        "{warning}"
    );
}

fn disagreement_failure(server: &MockServer) -> anyhow::Error {
    let deletes = server.mock(|when, then| {
        when.method(DELETE);
        then.status(204);
    });
    let posted = server.mock(|when, then| {
        when.method(POST)
            .path("/api/v1/repos/owner/repo/pulls/7/reviews/10/comments");
        then.status(201).json_body(
            json!({"id":501,"html_url":"https://forge.test/reply","user":{"login":"maintainer"}}),
        );
    });
    let marked = reaction(server, POST, "-1", 204);
    let error = actions::run(
        &fixture(server),
        actions::Verb::Respond(actions::Response::Disagree),
        401,
        "Noted",
        false,
    )
    .unwrap_err();
    deletes.assert_calls(0);
    posted.assert();
    marked.assert();
    error
}

#[test]
fn a_review_comment_without_a_file_path_uses_a_pr_reply() -> Result<()> {
    let server = MockServer::start();
    prepare(&server, json!([{"id":7,"state":"COMMENT"}]));
    server.mock(|when, then| {
        when.method(GET)
            .path("/api/v1/repos/owner/repo/issues/comments/202");
        then.status(204);
    });
    server.mock(|when, then| {
        when.method(GET)
            .path("/api/v1/repos/owner/repo/pulls/7/reviews/7/comments");
        then.json_body(
            json!([{"id":202,"body":"Please fix","position":5,"pull_request_review_id":7}]),
        );
    });
    let posted = server.mock(|when, then| {
        when.method(POST)
            .path("/api/v1/repos/owner/repo/issues/7/comments")
            .json_body(json!({"body":"> Replying to review comment #202\n\nUpdated"}));
        then.status(201)
            .json_body(json!({"id":501,"html_url":"https://forge.test/#501"}));
    });
    actions::run(
        &fixture(&server),
        actions::Verb::Reply,
        202,
        "Updated",
        false,
    )?;
    posted.assert();
    Ok(())
}

#[test]
fn a_reply_with_an_id_but_no_url_still_completes_the_status_change() -> Result<()> {
    let server = MockServer::start();
    issue(&server, json!([]));
    let posted = server.mock(|when, then| {
        when.method(POST)
            .path("/api/v1/repos/owner/repo/issues/7/comments")
            .json_body(json!({"body":"> Replying to comment #401\n\nNoted"}));
        then.status(201)
            .json_body(json!({"id":501,"html_url":"","user":{"login":"maintainer"}}));
    });
    let agreed = reaction(&server, POST, "+1", 204);
    actions::run(
        &fixture(&server),
        actions::Verb::Respond(actions::Response::Agree),
        401,
        "Noted",
        false,
    )?;
    posted.assert();
    agreed.assert();
    Ok(())
}

#[test]
fn a_reply_without_an_id_stops_before_changing_reactions() {
    let receipt = json!({"html_url":"https://forge.test/#501"});
    let expected = "Forgejo POST repos/owner/repo/issues/7/comments: missing or invalid reply ID (expected 1..=9007199254740991) at https://forge.test/#501; the reply may already exist";
    let server = MockServer::start();
    issue(&server, json!([]));
    let posted = server.mock(|when, then| {
        when.method(POST)
            .path("/api/v1/repos/owner/repo/issues/7/comments");
        then.status(201).json_body(receipt);
    });
    let writes = server.mock(|when, then| {
        when.method(POST)
            .path("/api/v1/repos/owner/repo/issues/comments/401/reactions");
        then.status(204);
    });
    let error = actions::run(
        &fixture(&server),
        actions::Verb::Respond(actions::Response::Agree),
        401,
        "Noted",
        false,
    )
    .unwrap_err();
    assert_eq!(error.to_string(), expected);
    posted.assert();
    writes.assert_calls(0);
}

#[test]
fn forbidden_reply_is_a_definite_rejection() {
    assert_eq!(
        refused_post(403),
        "Forgejo POST repos/owner/repo/issues/7/comments failed (403): refused"
    );
}

#[test]
fn unavailable_service_does_not_confirm_rejection() {
    assert_eq!(
        refused_post(503),
        "Forgejo POST repos/owner/repo/issues/7/comments failed (503): refused. Check the item before retrying: the POST may already have landed."
    );
}

fn refused_post(status: u16) -> String {
    let server = MockServer::start();
    let posted = server.mock(|when, then| {
        when.method(POST)
            .path("/api/v1/repos/owner/repo/issues/7/comments");
        then.status(status).body("refused");
    });
    let error = fixture(&server)
        .post_reply(None, json!({}))
        .err()
        .unwrap()
        .to_string();
    posted.assert();
    error
}

#[test]
fn a_missing_reaction_target_stops_agreement_before_posting_a_reply() {
    let server = MockServer::start();
    issue_record(&server);
    server.mock(|when, then| {
        when.method(GET)
            .path("/api/v1/repos/owner/repo/issues/comments/401/reactions");
        then.status(404).body("comment not found");
    });
    let writes = server.mock(|when, then| {
        when.method(POST);
        then.status(204);
    });
    let error = actions::run(
        &fixture(&server),
        actions::Verb::Respond(actions::Response::Agree),
        401,
        "Noted",
        false,
    )
    .unwrap_err();
    assert_eq!(
        error.to_string(),
        "Forgejo GET repos/owner/repo/issues/comments/401/reactions failed (404): comment not found"
    );
    writes.assert_calls(0);
}

#[test]
fn a_direct_reply_requires_a_viewer_before_posting_even_with_a_token() {
    let server = MockServer::start();
    issue_record(&server);
    let posted = reply(&server, "maintainer");
    let mut forge = fixture(&server);
    forge.api.viewer.take();
    forge.api.host = "cannot-spawn\0".to_owned();
    let error = actions::run(&forge, actions::Verb::Reply, 401, "Noted", false).unwrap_err();
    assert!(error.to_string().contains("auth user"), "{error:#}");
    posted.assert_calls(0);
}

#[test]
fn an_unreadable_successful_reply_response_warns_against_blind_retries() {
    let server = MockServer::start();
    issue_record(&server);
    let posted = server.mock(|when, then| {
        when.method(POST)
            .path("/api/v1/repos/owner/repo/issues/7/comments");
        then.status(201).body("{");
    });
    let error =
        actions::run(&fixture(&server), actions::Verb::Reply, 401, "Noted", false).unwrap_err();
    posted.assert();
    assert!(
        error.to_string().contains("invalid JSON")
            && error.to_string().contains("POST may already have landed"),
        "{error:#}"
    );
}

#[test]
fn a_failed_read_of_a_posted_reply_is_not_a_rejected_post() {
    let server = MockServer::start();
    let posted = server.mock(|when, then| {
        when.method(POST)
            .path("/api/v1/repos/owner/repo/issues/7/comments");
        then.status(303).header("Location", "/created");
    });
    let read = server.mock(|when, then| {
        when.method(GET).path("/created");
        then.status(404).body("missing");
    });
    let error = fixture(&server)
        .post_reply(None, json!({}))
        .err()
        .unwrap()
        .to_string();
    posted.assert();
    read.assert();
    assert!(
        error.contains("GET redirect target")
            && error.contains("404")
            && error.contains("POST may already have landed"),
        "{error}"
    );
}

#[test]
fn losing_the_response_to_a_complete_post_warns_before_retrying() {
    let text = post_with_response("");
    assert!(
        text.contains("Check the item before retrying: the POST may already have landed."),
        "{text}"
    );
}

#[test]
fn a_short_reaction_response_rules_out_rollback_without_confirming_the_write() {
    use std::io::{self, Read};

    struct InterruptedBody;
    impl Read for InterruptedBody {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other(
                "connection closed before advertised length",
            ))
        }
    }

    let hop = Hop {
        attempt: Attempt {
            original: Request::Post {
                body: &json!({"content":"rocket"}),
                viewer: "maintainer",
            },
            path: "issues/comments/401/reactions",
            target: Target::Original,
        },
        url: Url::parse("https://forge.test/api/v1/issues/comments/401/reactions").unwrap(),
        same_origin: true,
    };
    let prefix = br#"{"user":{"login":"other"}}"#.as_slice();
    let response = ureq::http::Response::builder()
        .status(201)
        .body(ureq::Body::builder().reader(prefix.chain(InterruptedBody)))
        .unwrap();

    let Err(UpdateError::AccountMismatch(error)) = hop.receive(response) else {
        panic!("ack must not restore reactions under another account");
    };
    let text = error.to_string();
    assert!(
        text.contains("names 'other', but fgj auth user names 'maintainer'"),
        "{text}"
    );
    assert!(text.contains("POST may already have landed"), "{text}");
    assert!(!text.contains("landed as"), "{text}");
}

#[test]
fn a_truncated_rejection_still_confirms_rejection() {
    let text = post_with_response("HTTP/1.1 403 Forbidden\r\nContent-Length: 128\r\n\r\npartial");
    assert!(
        text.contains("Forgejo POST repos/owner/repo/issues/7/comments (403)")
            && !text.contains("may already have landed"),
        "{text}"
    );
}

fn post_with_response(response: &'static str) -> String {
    use nix::poll::{PollFd, PollFlags, poll};
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::os::fd::AsFd;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let forge = super::fixture_at(format!("http://{}/api/v1/", listener.local_addr().unwrap()));
    let received = std::thread::spawn(move || {
        let mut fds = [PollFd::new(listener.as_fd(), PollFlags::POLLIN)];
        if poll(&mut fds, 5000_u16).unwrap() == 0 {
            return false;
        }
        listener.set_nonblocking(true).unwrap();
        let (stream, _) = listener.accept().unwrap();
        stream.set_nonblocking(false).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut reader = BufReader::new(stream);
        let mut headers = String::new();
        while !headers.ends_with("\r\n\r\n") {
            assert_ne!(reader.read_line(&mut headers).unwrap(), 0);
        }
        assert!(
            headers.starts_with("POST /api/v1/repos/owner/repo/issues/7/comments HTTP/1.1\r\n")
        );
        let mut payload = [0; 2];
        reader.read_exact(&mut payload).unwrap();
        assert_eq!(&payload, b"{}");
        reader.get_mut().write_all(response.as_bytes()).unwrap();
        true
    });
    let error = forge.post_reply(None, json!({})).err().unwrap();
    assert!(received.join().unwrap(), "no POST received: {error:#}");
    format!("{error:#}")
}

#[test]
fn a_redirected_read_cannot_supply_an_agreement_receipt() {
    let server = MockServer::start();
    issue(&server, Value::Null);
    server.mock(|when, then| {
        when.method(POST)
            .path("/api/v1/repos/owner/repo/issues/7/comments");
        then.status(302).header("Location", "/moved");
    });
    let read = server.mock(|when, then| {
        when.method(GET).path("/moved");
        then.json_body(json!({"id":501,"user":{"login":"maintainer"}}));
    });
    let agreed = reaction(&server, POST, "+1", 204);
    let error = actions::run(
        &fixture(&server),
        actions::Verb::Respond(actions::Response::Agree),
        401,
        "Noted",
        false,
    )
    .unwrap_err();
    let text = error.to_string();
    read.assert();
    agreed.assert_calls(0);
    assert!(
        text.contains("A redirected GET cannot confirm the POST. Check the item")
            && text.contains("may already have landed"),
        "{text}"
    );
}

#[test]
fn ack_stops_all_reaction_writes_after_an_account_mismatch() {
    let server = MockServer::start();
    issue(
        &server,
        json!([{"content":"eyes","user":{"login":"maintainer"}}]),
    );
    let add = server.mock(|when, then| {
        when.method(POST)
            .path("/api/v1/repos/owner/repo/issues/comments/401/reactions");
        then.status(201)
            .json_body(json!({"id":501,"user":{"login":"other"}}));
    });
    let remove = server.mock(|when, then| {
        when.method(DELETE);
        then.status(204);
    });
    let error = actions::run(&fixture(&server), actions::Verb::Ack, 401, "", false).unwrap_err();
    assert!(error.to_string().contains("landed as 'other'"));
    add.assert();
    remove.assert_calls(0);
}

#[test]
fn unrelated_invalid_keys_cannot_hide_a_reaction_author() {
    unexpected_author(r#"{"\uD800":0,"us\u0065r":{"login":"other"}}"#);
}

#[test]
fn invalid_user_keys_cannot_hide_a_reaction_author() {
    unexpected_author(r#"{"user":{"\uD800":0,"log\u0069n":"other"}}"#);
}

#[test]
fn truncated_user_after_invalid_key_cannot_hide_a_reaction_author() {
    unexpected_author(r#"{"\uD800":0,"user":{"login":"other","#);
}

#[test]
fn truncated_user_field_cannot_hide_a_reaction_author() {
    unexpected_author(r#"{"user":{"login":"other","id":"#);
}

#[test]
fn truncated_later_user_after_overflow_cannot_hide_a_reaction_author() {
    unexpected_author(
        r#"{"extra":1e400,"user":1e400,"user":{"login":"maintainer"},"user":{"login":"other","id":"#,
    );
}

#[test]
fn overflowing_number_after_user_cannot_hide_a_reaction_author() {
    unexpected_author(r#"{"user":{"login":"other"},"extra":1e400}"#);
}

#[test]
fn duplicate_login_field_cannot_hide_a_reaction_author() {
    unexpected_author(r#"{"user":{"login":"other","login":"other"}}"#);
}

#[test]
fn duplicate_user_object_cannot_hide_an_earlier_reaction_author() {
    unexpected_author(r#"{"user":{"login":"other"},"user":{"login":"maintainer"}}"#);
}

#[test]
fn duplicate_login_field_cannot_hide_an_earlier_reaction_author() {
    unexpected_author(r#"{"user":{"login":"other","login":"maintainer"}}"#);
}

#[test]
fn duplicate_login_field_cannot_hide_a_later_reaction_author() {
    unexpected_author(r#"{"user":{"login":"maintainer","login":"other"}}"#);
}

#[test]
fn invalid_bytes_inside_user_data_cannot_hide_a_later_reaction_author() {
    unexpected_author(b"{\"user\":{\"extra\":\"\xff\",\"login\":\"other\"}}");
}

fn unexpected_author(receipt: impl AsRef<[u8]>) {
    let receipt = receipt.as_ref();
    strict_json::read(receipt).unwrap_err();
    let request = Request::Post {
        body: &Value::Null,
        viewer: "maintainer",
    };
    assert_eq!(
        request.wrong_author(AuthorEvidence::Unconfirmed(receipt)),
        Some(("other".into(), "maintainer"))
    );
}

#[test]
fn ack_skips_rollback_when_an_invalid_receipt_names_another_account() {
    let receipt = r#"{"user":{"login":"other"},"id":501,"id":501}"#;
    let server = MockServer::start();
    issue(&server, Value::Null);
    let add = server.mock(|when, then| {
        when.method(POST)
            .path("/api/v1/repos/owner/repo/issues/comments/401/reactions");
        then.status(201).body(receipt);
    });
    let remove = reaction(&server, DELETE, "rocket", 204);
    let error = actions::run(&fixture(&server), actions::Verb::Ack, 401, "", false).unwrap_err();
    add.assert();
    remove.assert_calls(0);
    let message = error.to_string();
    assert!(
        message.contains("names 'other', but fgj auth user names 'maintainer'")
            && message.contains("invalid receipt"),
        "{message}"
    );
}

#[test]
fn a_malformed_reply_rejection_reports_the_account_and_status_without_claiming_uncertainty() {
    let server = MockServer::start();
    let post = server.mock(|when, then| {
        when.method(POST)
            .path("/api/v1/repos/owner/repo/issues/7/comments");
        then.status(403)
            .body(r#"{"user":{"login":"other"},"id":501,"id":501}"#);
    });
    let error = fixture(&server)
        .post_reply(None, json!({}))
        .err()
        .unwrap()
        .to_string();
    post.assert();
    assert!(
        error.contains("403 Forbidden naming 'other', but fgj auth user names 'maintainer'")
            && !error.contains("may already have landed"),
        "{error}"
    );
}

#[test]
fn ack_stops_restoration_when_an_error_names_another_account() {
    let server = MockServer::start();
    issue(&server, Value::Null);
    let add = server.mock(|when, then| {
        when.method(POST)
            .path("/api/v1/repos/owner/repo/issues/comments/401/reactions");
        then.status(500)
            .json_body(json!({"user":{"login":"other"}}));
    });
    let remove = reaction(&server, DELETE, "rocket", 204);
    let error = actions::run(&fixture(&server), actions::Verb::Ack, 401, "", false).unwrap_err();
    add.assert();
    remove.assert_calls(0);
    let message = error.to_string();
    assert!(
        message.contains(
            "500 Internal Server Error naming 'other', but fgj auth user names 'maintainer'"
        ) && message.contains("may already have landed"),
        "{message}"
    );
}

#[test]
fn ack_checks_the_author_before_following_or_rejecting_a_redirect() {
    reject_redirect_by_another_author("/moved")
}
#[test]
fn an_invalid_redirect_cannot_mask_another_author() {
    reject_redirect_by_another_author("https://[")
}
fn reject_redirect_by_another_author(location: &str) {
    let server = MockServer::start();
    issue(&server, Value::Null);
    let add = server.mock(|when, then| {
        when.method(POST)
            .path("/api/v1/repos/owner/repo/issues/comments/401/reactions");
        then.status(303)
            .header("Location", location)
            .json_body(json!({"user":{"login":"other"}}));
    });
    let receipt = server.mock(|when, then| {
        when.method(GET).path("/moved");
        then.status(204);
    });
    let remove = reaction(&server, DELETE, "rocket", 204);
    let error = actions::run(&fixture(&server), actions::Verb::Ack, 401, "", false).unwrap_err();
    add.assert();
    remove.assert_calls(0);
    receipt.assert_calls(0);
    let message = error.to_string();
    assert!(
        message.contains("other") && message.contains("may already have landed"),
        "{message}"
    );
}

#[test]
fn ack_stops_reaction_writes_when_a_redirect_names_another_account() {
    let server = MockServer::start();
    issue(
        &server,
        json!([{"content":"rocket","user":{"login":"other"}}]),
    );
    let add = server.mock(|when, then| {
        when.method(POST)
            .path("/api/v1/repos/owner/repo/issues/comments/401/reactions");
        then.status(303).header("Location", "/moved");
    });
    let receipt = server.mock(|when, then| {
        when.method(GET).path("/moved");
        then.json_body(json!({"id":501,"user":{"login":"other"}}));
    });
    let remove = server.mock(|when, then| {
        when.method(DELETE);
        then.status(204);
    });
    let error = actions::run(&fixture(&server), actions::Verb::Ack, 401, "", false).unwrap_err();
    let message = error.to_string();
    assert!(
        message.contains("It names 'other', but fgj auth user names 'maintainer'.")
            && message.contains("may already have landed"),
        "{message}"
    );
    add.assert();
    receipt.assert();
    remove.assert_calls(0);
}

#[test]
fn ack_stops_when_a_reaction_removal_names_another_account() {
    let server = MockServer::start();
    let remove = server.mock(|when, then| {
        when.method(DELETE)
            .path("/api/v1/repos/owner/repo/issues/comments/401/reactions")
            .json_body(json!({"content":"eyes"}));
        then.json_body(json!({"user":{"login":"other"}}));
    });
    issue(
        &server,
        json!([{"content":"eyes","user":{"login":"maintainer"}}]),
    );
    let add = reaction(&server, POST, "rocket", 204);
    let undo = reaction(&server, DELETE, "rocket", 204);
    let restore = reaction(&server, POST, "eyes", 204);
    let result = actions::run(&fixture(&server), actions::Verb::Ack, 401, "", false);
    add.assert();
    undo.assert_calls(0);
    restore.assert_calls(0);
    let message = result.unwrap_err().to_string();
    remove.assert();
    assert!(
        message.contains("DELETE") && message.contains("other"),
        "{message}"
    );
}

#[test]
fn a_queued_agreement_cannot_replace_the_active_status() {
    let server = MockServer::start();
    issue(
        &server,
        json!([{"content":"eyes","user":{"login":"maintainer"}}]),
    );
    let posted = reply(&server, "maintainer");
    let queued = reaction(&server, POST, "+1", 202);
    let removed = reaction(&server, DELETE, "eyes", 204);
    let result = actions::run(
        &fixture(&server),
        actions::Verb::Respond(actions::Response::Agree),
        401,
        "Noted",
        false,
    );
    posted.assert();
    queued.assert();
    removed.assert_calls(0);
    let message = result.unwrap_err().to_string();
    assert!(message.contains(
        "add +1. Remove your other status reactions (eyes, confused, -1, rocket, hooray).\nReply URL: https://forge.test/reply"
    ));
    assert!(!message.contains("inline conversation"), "{message}");
    assert!(
        message.contains("202") && message.contains("before retrying"),
        "{message}"
    );
}

#[test]
fn an_incomplete_reaction_read_cannot_authorize_an_agreement() {
    reject_incomplete_reaction_read(200, None, "empty response instead of JSON");
    reject_incomplete_reaction_read(204, None, "204 No Content");
    reject_incomplete_reaction_read(202, None, "202 Accepted");
    reject_incomplete_reaction_read(
        206,
        Some(json!([{"content":"+1","user":{"login":"other"}}])),
        "206 Partial Content",
    );
}

fn reject_incomplete_reaction_read(status: u16, body: Option<Value>, expected: &str) {
    let server = MockServer::start();
    issue_record(&server);
    let queued = server.mock(|when, then| {
        when.method(GET)
            .path("/api/v1/repos/owner/repo/issues/comments/401/reactions");
        let response = then.status(status);
        if let Some(body) = body {
            response.json_body(body);
        }
    });
    let posted = reply(&server, "maintainer");
    let added = reaction(&server, POST, "+1", 204);
    let error = actions::run(
        &fixture(&server),
        actions::Verb::Respond(actions::Response::Agree),
        401,
        "Noted",
        false,
    )
    .unwrap_err();
    queued.assert();
    posted.assert_calls(0);
    added.assert_calls(0);
    let message = format!("{error:#}");
    assert!(
        message.contains(expected) && !message.contains("POST may"),
        "{message}"
    );
}

#[test]
fn an_acknowledged_item_that_disappears_cannot_count_as_resolved() {
    let server = MockServer::start();
    disappearing_inline_target(&server, json!([]));
    let added = reaction(&server, POST, "rocket", 204);
    let restored = reaction(&server, DELETE, "rocket", 204);
    let result = actions::run(&fixture(&server), actions::Verb::Ack, 401, "", false);
    added.assert();
    restored.assert();
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("could not find inline comment #401")
    );
}

#[test]
fn duplicate_resolvers_stop_start_before_any_reopening() {
    let server = MockServer::start();
    stable_inline_target(
        &server,
        r#"[
            {"id":401, "path":"src/a", "position":3,
             "pull_request_review_id":10, "resolver":{"login": "other"}, "resolver":{"login": "maintainer"}}
        ]"#,
    );
    let delete = server.mock(|when, then| {
        when.method(DELETE);
        then.status(500);
    });
    let error = actions::run(&fixture(&server), actions::Verb::Start, 401, "", false).unwrap_err();
    assert!(
        format!("{error:#}").contains("duplicate field"),
        "{error:#}"
    );
    delete.assert_calls(0);
}
