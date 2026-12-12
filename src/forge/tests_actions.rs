use super::*;
use crate::actions;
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
fn issue(server: &MockServer, reactions: Value) {
    prepare(server, json!([]));
    server.mock(|when,then|{
        when.method(GET).path("/api/v1/repos/owner/repo/issues/comments/401");
        then.json_body(json!({"id":401,"pull_request_url":"https://forge.test/owner/repo/pulls/7","user":{"login":"reviewer"}}));
    });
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
    let posted = reply(&server, "maintainer");
    let agreed = reaction(&server, POST, "+1", 204);
    let removed = reaction(&server, DELETE, "eyes", 204);
    actions::run(&fixture(&server), "agree", 401, "Noted", false)?;
    posted.assert();
    agreed.assert();
    removed.assert();
    Ok(())
}
#[test]
fn dry_run_posts_neither_reply_nor_reaction() -> Result<()> {
    let server = MockServer::start();
    issue(&server, Value::Null);
    let writes = server.mock(|when, then| {
        when.method(POST);
        then.status(500);
    });
    actions::run(&fixture(&server), "disagree", 401, "Noted", true)?;
    writes.assert_calls(0);
    Ok(())
}

#[test]
fn only_reply_can_comment_on_a_done_item() -> Result<()> {
    let server = MockServer::start();
    issue(
        &server,
        json!([{"content":"+1","user":{"login":"maintainer"}}]),
    );
    let posted = reply(&server, "maintainer");
    let forge = fixture(&server);
    assert_eq!(
        actions::run(&forge, "ask", 401, "Noted", false)
            .unwrap_err()
            .to_string(),
        "Error: Item #401 is already \"agreed\". Use 'start' first to re-open it before changing status."
    );
    posted.assert_calls(0);
    actions::run(&forge, "reply", 401, "Noted", false)?;
    posted.assert();
    Ok(())
}

#[test]
fn another_account_posting_stops_followup_reactions() {
    let server = MockServer::start();
    issue(&server, Value::Null);
    let posted = reply(&server, "other");
    let agreed = reaction(&server, POST, "+1", 204);
    let e = actions::run(&fixture(&server), "agree", 401, "Noted", false).unwrap_err();
    assert_eq!(
        e.to_string(),
        "Error: Forgejo POST repos/owner/repo/issues/7/comments landed as 'other', but fgj auth user names 'maintainer'; make fgj store the token's own login before acting again"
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
    let e = actions::run(&fixture(&server), "ask", 401, "Noted", false).unwrap_err();
    assert!(e.to_string().contains("Warning: Question posted, but status update failed: Forgejo POST repos/owner/repo/issues/comments/401/reactions failed (500)"));
    assert!(e.to_string().contains("Do not repeat ask;"));
    assert!(
        e.to_string()
            .ends_with("Reply URL: https://forge.test/reply")
    );
    posted.assert();
    rejected.assert();
}
#[test]
fn ack_restores_previous_status_even_on_partial_write() {
    let server = MockServer::start();
    issue(
        &server,
        json!([{"content":"eyes","user":{"login":"maintainer"}}]),
    );
    let added = reaction(&server, POST, "rocket", 204);
    let failed = reaction(&server, DELETE, "eyes", 500);
    let rollback = reaction(&server, DELETE, "rocket", 204);
    let restored = reaction(&server, POST, "eyes", 204);
    let e = actions::run(&fixture(&server), "ack", 401, "", false).unwrap_err();
    assert!(
        e.to_string()
            .contains("DELETE repos/owner/repo/issues/comments/401/reactions failed (500)")
    );
    added.assert();
    failed.assert();
    rollback.assert();
    restored.assert();
}
#[test]
fn a_native_backing_id_wins_over_a_colliding_entity_id() -> Result<()> {
    let server = MockServer::start();
    prepare(
        &server,
        json!([
            {"id":17,"state":"COMMENTED","html_url":"pr#issuecomment-91","body":"Looks good"},
            {"id":91,"state":"COMMENTED","html_url":"pr#issuecomment-92","body":"Different review"}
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
    actions::run(&forge, "reply", 91, "Fixed", false)?;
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
    actions::run(&fixture(&server), "reply", 202, "Fixed", false)?;
    posted.assert();
    Ok(())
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
        actions::run(&forge, "reply", 201, "Fixed", false)
            .unwrap_err()
            .to_string(),
        "Error: Could not find item #201 in Forgejo PR #7."
    );
    assert_eq!(
        actions::run(&forge, "reply", 91, "Fixed", false)
            .unwrap_err()
            .to_string(),
        "Error: Could not find item #91 in Forgejo PR #7."
    );
    writes.assert_calls(0);
}
