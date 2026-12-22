//! Check a finished review before anything changes.
use super::scan::{self, Kind, Stamp};
use super::{records, store::Store, Action, Mode, Record, Request, Review};
use std::collections::HashMap;
use std::io;

/// Agreement to one exact review. Extras are removed only when the number of
/// deletions matches it.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Consent {
    pub deletions: usize,
    /// The source has nothing to copy, so this would only delete.
    pub confirm_empty: bool,
}

#[derive(Clone, Copy)]
pub(super) enum Approval {
    /// A new copy. Names that are taken are left alone and listed.
    New,
    Sync(Consent),
}

/// A review that may be applied, and its number of changes.
pub(super) struct Approved {
    pub(super) review: Review,
    pub(super) count: usize,
}

fn require(ok: bool, message: &str) -> io::Result<()> {
    if ok {
        Ok(())
    } else {
        Err(io::Error::other(message.to_owned()))
    }
}

/// Records from last to first, so contents come before their folders.
pub(super) fn reverse(store: &Store) -> impl Iterator<Item = io::Result<Record>> + '_ {
    let mut end = store.len();
    let mut batch = Vec::new();
    std::iter::from_fn(move || {
        if batch.is_empty() && end != 0 {
            let start = end.saturating_sub(256);
            match store.page(start, end - start) {
                Ok(rows) => batch = rows,
                Err(e) => {
                    end = 0;
                    return Some(Err(e));
                }
            }
            end = start;
        }
        batch.pop().map(Ok)
    })
}

impl Review {
    pub(super) fn current(&self, current: &Request) -> io::Result<()> {
        self.cancel.check()?;
        require(
            self.request.same(current),
            "request changed after comparison",
        )
    }

    pub(super) fn approve(self, current: &Request, approval: Approval) -> io::Result<Approved> {
        self.current(current)?;
        let new = match approval {
            Approval::New => {
                require(current.mode == Mode::Copy, "requires a Copy review")?;
                true
            }
            Approval::Sync(consent) => {
                require(
                    current.mode != Mode::Copy && self.summary.conflicts == 0,
                    "requires an unblocked sync review",
                )?;
                require(
                    consent.deletions == self.summary.deletions
                        && (consent.deletions == 0
                            || (current.mode == Mode::Mirror
                                && (!self.summary.empty_source || consent.confirm_empty))),
                    "deletion consent does not match the review",
                )?;
                false
            }
        };
        let mut count = 0;
        let mut aliases = HashMap::new();
        for record in records(&self.records) {
            self.cancel.check()?;
            let record = record?;
            match record.row.action {
                Action::Keep | Action::Protect | Action::Skip => continue,
                Action::Conflict if new => continue,
                Action::Replace | Action::Metadata | Action::Delete if !new => {
                    require(replaceable(&record), "invalid change in the review")?;
                    let old = record.destination.as_ref().unwrap();
                    let shared = old.kind == Kind::File && old.links > 1;
                    if shared && record.row.action == Action::Metadata {
                        let left = aliases.entry((old.dev, old.ino)).or_insert(old.links);
                        *left = left
                            .checked_sub(1)
                            .ok_or_else(|| io::Error::other("duplicate hard-link alias"))?;
                    }
                }
                Action::Add => {
                    let source = record.source.as_ref();
                    let kinds = |s: &Stamp| matches!(s.kind, Kind::Dir | Kind::File | Kind::Link);
                    let ok = source.is_some_and(kinds) && record.destination.is_none();
                    require(ok, "invalid addition in the review")?;
                }
                _ => return Err(io::Error::other("invalid change in the review")),
            }
            scan::check_path(&record.row.path)?;
            count += 1;
        }
        require(
            aliases.values().all(|&n| n == 0),
            "unreviewed destination aliases",
        )?;
        Ok(Approved {
            review: self,
            count,
        })
    }

    /// Apply this review in one pass. An item that has changed since is copied
    /// as it is now, or left alone and listed.
    pub fn apply(self, current: &Request, consent: Consent) -> io::Result<super::Outcome> {
        let approved = self.approve(current, Approval::Sync(consent))?;
        super::direct::run(&approved)
    }
}

/// Whether the reviewed destination item may be changed or removed.
fn replaceable(item: &Record) -> bool {
    let Some(d) = &item.destination else {
        return false;
    };
    if d.privileged_mode()
        || item.source.as_ref().is_some_and(Stamp::privileged_mode)
        || d.kind.skipped().is_some()
    {
        return false;
    }
    match (item.row.action, &item.source) {
        (Action::Delete, None) => true,
        (Action::Metadata, Some(s)) => s.kind == d.kind,
        (Action::Replace, Some(s)) => {
            matches!(s.kind, Kind::File | Kind::Link) && d.kind != Kind::Dir
        }
        _ => false,
    }
}
