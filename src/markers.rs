use crate::model::Inline;
use regex::Regex;
use serde_json::{Value, json};
use std::sync::LazyLock;

static ISSUE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^> Replying to (?:review comment|comment|review) #([0-9]+)(?:(?:\r?\n)+|$)")
        .unwrap()
});
static THREAD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^<!-- gh-feedback:reply-to:([0-9]+) -->").unwrap());

pub fn issue(body: &str) -> Option<u64> {
    ISSUE.captures(body)?[1].parse().ok()
}
pub fn thread(body: &str) -> Option<u64> {
    THREAD.captures(body)?[1].parse().ok()
}
pub fn strip_issue(body: &str) -> &str {
    ISSUE.find(body).map_or(body, |m| &body[m.end()..])
}
pub fn strip_thread(body: &str) -> &str {
    let Some(m) = THREAD.find(body) else {
        return body;
    };
    let text = body[m.end()..].trim_start_matches([' ', '\t']);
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
pub fn issue_body(noun: &str, id: u64, message: &str) -> Value {
    json!({"body":format!("> Replying to {noun} #{id}\n\n{message}")})
}

impl Inline {
    pub fn thread_review(&self) -> Option<u64> {
        self.native_review
            .filter(|_| self.position > 0 || self.original_position > 0)
    }
    pub fn thread_body(&self, message: &str) -> Value {
        let mut data = json!({"body":format!("<!-- gh-feedback:reply-to:{} -->\n\n{message}",self.id),"path":self.path});
        if self.position > 0 {
            data["new_position"] = self.position.into()
        } else if self.original_position > 0 {
            data["old_position"] = self.original_position.into()
        }
        if self.extra_lines_count > 0 {
            data["extra_lines_count"] = self.extra_lines_count.into()
        }
        data
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
