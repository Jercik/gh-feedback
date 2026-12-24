use crate::model::{Inline, ReviewLine};
use regex::Regex;
use serde_json::{Map, Value, json};
use std::sync::LazyLock;

#[derive(Clone, Copy)]
pub enum Subject {
    Inline,
    Review,
    Comment,
}
impl Subject {
    fn label(self) -> &'static str {
        match self {
            Self::Inline => "review comment",
            Self::Review => "review",
            Self::Comment => "comment",
        }
    }
    pub fn reply(self, id: u64, message: &str) -> Value {
        json!({"body":format!("> Replying to {} #{id}\n\n{message}",self.label())})
    }
}
static ISSUE: LazyLock<Regex> = LazyLock::new(|| {
    let labels = [Subject::Inline, Subject::Review, Subject::Comment]
        .map(Subject::label)
        .join("|");
    Regex::new(&format!(
        r"^> Replying to (?:{labels}) #([0-9]+)(?:(?:\r?\n)+|$)"
    ))
    .expect("valid reply header pattern")
});
static THREAD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^<!-- gh-feedback:reply-to:([0-9]+) -->").expect("valid thread marker pattern")
});

fn marked_id(marker: &Regex, body: &str) -> Option<u64> {
    let (_, [id]) = marker.captures(body)?.extract();
    id.parse().ok()
}
fn after_marker<'a>(marker: &Regex, body: &'a str) -> Option<&'a str> {
    body.get(marker.find(body)?.end()..)
}
pub fn issue(body: &str) -> Option<u64> {
    marked_id(&ISSUE, body)
}
pub fn thread(body: &str) -> Option<u64> {
    marked_id(&THREAD, body)
}
pub fn strip_issue(body: &str) -> &str {
    after_marker(&ISSUE, body).unwrap_or(body)
}
pub fn strip_thread(body: &str) -> &str {
    let Some(marked) = after_marker(&THREAD, body) else {
        return body;
    };
    let text = marked.trim_start_matches([' ', '\t']);
    let Some(rest) = text
        .strip_prefix("\r\n")
        .or_else(|| text.strip_prefix('\n'))
    else {
        return body;
    };
    rest.strip_prefix("\r\n")
        .or_else(|| rest.strip_prefix('\n'))
        .unwrap_or(rest)
}
pub fn trim_text(text: &str) -> &str {
    text.trim_matches(|c: char| c == '\u{feff}' || c.is_whitespace() && c != '\u{85}')
}
impl Inline {
    pub fn thread_review(&self) -> Option<u64> {
        self.native_review
            .filter(|_| !self.path.is_empty() && self.review_line().is_some())
    }
    pub fn thread_body(&self, message: &str) -> Value {
        let body = format!("<!-- gh-feedback:reply-to:{} -->\n\n{message}", self.id);
        let mut fields = Map::from_iter([
            ("body".to_owned(), body.into()),
            ("path".to_owned(), self.path.clone().into()),
        ]);
        if let Some(position) = self.review_line() {
            let (key, line) = match position {
                ReviewLine::New(line) => ("new_position", line),
                ReviewLine::Old(line) => ("old_position", line),
            };
            fields.insert(key.into(), line.into());
        }
        if self.extra_lines_count > 0 {
            fields.insert("extra_lines_count".into(), self.extra_lines_count.into());
        }
        Value::Object(fields)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn published_reply_headers_round_trip() {
        let review = Subject::Review.reply(7, "Thanks");
        let inline = Subject::Inline.reply(8, "Done");
        let comment = Subject::Comment.reply(9, "Agreed");
        assert_eq!(review["body"], "> Replying to review #7\n\nThanks");
        assert_eq!(inline["body"], "> Replying to review comment #8\n\nDone");
        assert_eq!(comment["body"], "> Replying to comment #9\n\nAgreed");
        assert_eq!(issue(review["body"].as_str().unwrap()), Some(7));
        assert_eq!(issue(inline["body"].as_str().unwrap()), Some(8));
        assert_eq!(issue(comment["body"].as_str().unwrap()), Some(9));
    }
    #[test]
    fn inline_marker_is_anchored_and_preserves_indentation() {
        assert_eq!(
            thread("<!-- gh-feedback:reply-to:11 -->\r\n\r\nFixed"),
            Some(11)
        );
        assert_eq!(thread("quoted <!-- gh-feedback:reply-to:11 -->"), None);
        assert_eq!(thread("<!-- gh-feedback:reply-to:١١ -->"), None);
        assert_eq!(
            strip_thread("<!-- gh-feedback:reply-to:11 -->  \r\n\r\n    code"),
            "    code"
        );
        assert_eq!(
            strip_thread("<!-- gh-feedback:reply-to:11 -->\nFixed"),
            "Fixed"
        );
        assert_eq!(strip_thread("unmarked"), "unmarked");
    }
    #[test]
    fn pr_replies_require_a_whole_marker_line() {
        assert_eq!(
            issue("> Replying to review comment #101\r\n\r\nNoted"),
            Some(101)
        );
        assert_eq!(issue("> Replying to review #2"), Some(2));
        assert_eq!(issue("> Replying to comment #42x"), None);
        assert_eq!(issue("> Replying to comment #42 trailing"), None);
        assert_eq!(issue(" > Replying to comment #42"), None);
        assert_eq!(
            strip_issue("> Replying to review #10\r\n\r\n\n    Code"),
            "    Code"
        );
        assert_eq!(strip_issue("No marker"), "No marker");
    }
    #[test]
    fn persisted_message_whitespace_is_stable() {
        assert_eq!(
            trim_text("\u{feff}  first\nsecond \u{feff}"),
            "first\nsecond"
        );
        assert_eq!(trim_text("\u{85}value\u{85}"), "\u{85}value\u{85}");
    }
}
