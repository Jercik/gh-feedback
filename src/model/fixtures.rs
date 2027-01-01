use super::Inline;
use serde_json::{Value, json};

pub(crate) fn comment(raw: Value) -> Inline {
    let enclosing = raw
        .get("pull_request_review_id")
        .map_or(7, |id| id.as_u64().unwrap());
    Inline::in_review(
        raw,
        &crate::model::Review {
            id: enclosing,
            ..Default::default()
        },
        "viewer",
    )
    .unwrap()
}

pub(crate) fn submillisecond_comments() -> [Inline; 2] {
    [
        comment(
            json!({"id":8,"path":"a","position":2,"pull_request_review_id":7,"created_at":"2026-01-01T00:00:00.0002Z","resolver":{"login":"later"}}),
        ),
        comment(
            json!({"id":9,"path":"a","position":2,"pull_request_review_id":7,"created_at":"2026-01-01T00:00:00.0001Z","resolver":{"login":"earlier"}}),
        ),
    ]
}

pub(crate) fn tied_comments_with_invalid_timestamp() -> [Inline; 5] {
    [
        comment(
            json!({"id":1,"path":"a","position":2,"pull_request_review_id":7,"created_at":"invalid"}),
        ),
        comment(
            json!({"id":4,"path":"a","position":2,"pull_request_review_id":7,"created_at":"2026-01-01T00:00:00Z","resolver":{"login":"first"}}),
        ),
        comment(
            json!({"id":3,"path":"a","position":0,"original_position":0,"extra_lines_count":2,"pull_request_review_id":7,"created_at":"2026-01-01T00:00:00Z","resolver":{"login":"maintainer"}}),
        ),
        comment(
            json!({"id":5,"path":"a","position":2,"pull_request_review_id":7,"created_at":"2026-01-01T00:00:00Z","resolver":{"login":"last-tied"}}),
        ),
        comment(
            json!({"id":2,"path":"a","position":2,"pull_request_review_id":7,"created_at":"2026-01-02T00:00:00Z","resolver":{"login":"later"}}),
        ),
    ]
}
