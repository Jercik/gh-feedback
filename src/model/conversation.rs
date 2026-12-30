use super::Inline;
use anyhow::{Result, bail};
use std::{borrow::Borrow, collections::HashMap};

pub struct Grouped<T>(Vec<T>);

pub fn groups<T: Borrow<Inline>>(
    items: impl IntoIterator<Item = T>,
) -> impl Iterator<Item = Grouped<T>> {
    let mut groups = HashMap::new();
    for item in items {
        let comment = item.borrow();
        let key = comment
            .native_key()
            .map(|(review, line, path)| (review, line, path.to_owned()))
            .ok_or(comment.id);
        groups.entry(key).or_insert_with(Vec::new).push(item);
    }
    groups.into_values().map(Grouped::ordered)
}

impl<T: Borrow<Inline>> Grouped<T> {
    fn ordered(mut items: Vec<T>) -> Self {
        assert!(!items.is_empty());
        items.sort_by_cached_key(|item| item.borrow().order());
        Self(items)
    }
    pub fn first(&self) -> &T {
        self.0.first().expect("groups contain at least one comment")
    }

    pub fn into_comments(self) -> Vec<T> {
        self.0
    }
}

pub struct Matches<'a> {
    group: Grouped<&'a Inline>,
    complete: bool,
    possible: Vec<&'a Inline>,
}

pub struct VerifiedAnchor<'a>(&'a Inline);

impl<'a> VerifiedAnchor<'a> {
    pub fn comment(&self) -> &'a Inline {
        self.0
    }
}

pub enum First<'a> {
    Verified(VerifiedAnchor<'a>),
    Possible(Vec<&'a Inline>),
}

impl<'a> Matches<'a> {
    pub fn containing(all: &'a [Inline], target: &'a Inline) -> Self {
        let key = target.native_key();
        let mut members = vec![target];
        let mut possible = Vec::new();
        for comment in all.iter().filter(|comment| comment.id != target.id) {
            if let Some(target_key) = key
                && comment.native_key() == Some(target_key)
            {
                members.push(comment);
            } else if (key.is_none() || comment.native_key().is_none())
                && comment.may_share_thread(target)
            {
                possible.push(comment);
            }
        }
        Self {
            group: Grouped::ordered(members),
            complete: key.is_some() && possible.is_empty(),
            possible,
        }
    }
    pub fn first(&self) -> Result<First<'a>> {
        let members = &self.group.0;
        if members.len() > 1
            && let Some(comment) = members.iter().find(|c| c.dated_order().is_none())
        {
            bail!(
                "Cannot verify the first comment: missing or invalid created_at on #{}. Check that comment in Forgejo before retrying",
                comment.id
            );
        }
        let first = *self.group.first();
        if self.complete {
            return Ok(First::Verified(VerifiedAnchor(first)));
        }
        let order = first.dated_order();
        let candidates = self.possible.iter().copied().filter(|candidate| {
            candidate
                .dated_order()
                .zip(order)
                .is_none_or(|(a, b)| a < b)
        });
        Ok(First::Possible(candidates.chain([first]).collect()))
    }
    pub fn comments(&self) -> impl Iterator<Item = &'a Inline> {
        self.group.0.iter().copied()
    }
}
