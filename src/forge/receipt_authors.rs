use serde::de::{Deserialize, DeserializeSeed, Deserializer, IgnoredAny, MapAccess, Visitor};
use serde_json::value::RawValue;

// Invalid receipts cannot confirm a write. A complete login in the
// received prefix can still rule out further writes under that account.
pub(super) fn unconfirmed_authors(body: &[u8]) -> Vec<String> {
    // RawValue needs UTF-8 even for ignored fields. Replacement characters
    // can't occur in a valid login, so recovery cannot invent one.
    let text = String::from_utf8_lossy(body);
    let body = text.as_bytes();
    let mut authors = Vec::new();
    let mut parser = serde_json::Deserializer::from_slice(body);
    let mut receipt = ReceiptAuthors {
        authors: &mut authors,
        pending_user: None,
    };
    if parser.deserialize_map(&mut receipt).is_err()
        && let Some(index) = receipt.pending_user
    {
        let mut parser = serde_json::Deserializer::from_slice(body);
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the receipt is already known to be invalid; any logins read before the error have been collected"
        )]
        let _ = parser.deserialize_map(PartialUser {
            authors: &mut authors,
            index,
        });
    }
    authors.retain(|login| crate::tools::valid_login(login));
    authors
}

enum ReceiptKey {
    User,
    Login,
    Other,
}

impl<'de> Deserialize<'de> for ReceiptKey {
    fn deserialize<D: Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        struct Key;
        impl Visitor<'_> for Key {
            type Value = ReceiptKey;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a receipt field name")
            }
            fn visit_bytes<E>(self, key: &[u8]) -> Result<ReceiptKey, E> {
                Ok(match key {
                    b"user" => ReceiptKey::User,
                    b"login" => ReceiptKey::Login,
                    _ => ReceiptKey::Other,
                })
            }
        }
        // Unpaired surrogates in unrelated keys must not hide a later login.
        input.deserialize_bytes(Key)
    }
}

struct ReceiptAuthors<'a> {
    authors: &'a mut Vec<String>,
    pending_user: Option<usize>,
}
impl<'de> Visitor<'de> for &mut ReceiptAuthors<'_> {
    type Value = ();
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a Forgejo receipt")
    }
    fn visit_map<A: MapAccess<'de>>(self, mut input: A) -> Result<(), A::Error> {
        let mut index = 0;
        while let Some(key) = input.next_key::<ReceiptKey>()? {
            if matches!(key, ReceiptKey::User) {
                self.pending_user = Some(index);
                let value = input.next_value::<&RawValue>()?;
                self.pending_user = None;
                let mut user = serde_json::Deserializer::from_str(value.get());
                user.deserialize_map(Logins(self.authors))
                    .unwrap_or_default();
            } else {
                input.next_value::<IgnoredAny>()?;
            }
            index += 1;
        }
        Ok(())
    }
}

struct PartialUser<'a> {
    authors: &'a mut Vec<String>,
    index: usize,
}
impl<'de> Visitor<'de> for PartialUser<'_> {
    type Value = ();
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a Forgejo receipt")
    }
    fn visit_map<A: MapAccess<'de>>(self, mut input: A) -> Result<(), A::Error> {
        for _ in 0..self.index {
            input.next_entry::<ReceiptKey, IgnoredAny>()?;
        }
        if let Some(ReceiptKey::User) = input.next_key()? {
            input.next_value_seed(Logins(self.authors))?;
        }
        Ok(())
    }
}

struct Logins<'a>(&'a mut Vec<String>);
impl<'de> DeserializeSeed<'de> for Logins<'_> {
    type Value = ();
    fn deserialize<D: Deserializer<'de>>(self, input: D) -> Result<(), D::Error> {
        input.deserialize_map(self)
    }
}
impl<'de> Visitor<'de> for Logins<'_> {
    type Value = ();
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("an author object")
    }
    fn visit_map<A: MapAccess<'de>>(self, mut input: A) -> Result<(), A::Error> {
        while let Some((key, value)) = input.next_entry::<ReceiptKey, &RawValue>()? {
            if matches!(key, ReceiptKey::Login)
                && let Ok(login) = serde_json::from_str::<String>(value.get())
            {
                self.0.push(login);
            }
        }
        Ok(())
    }
}
