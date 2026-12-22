//! Keep ordinary listings in one sorted vector. For a wide directory, sort
//! runs into one anonymous review store and merge one page per run. The
//! store checks every block before a name or stamp can enter the join.
use super::{Entries, Kind, Names, Stamp};
use crate::job::Cancellation;
use crate::sync::{store::Store, Action, Reason, Record, Row};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::File;
use std::io;
use std::ops::Range;

const RUN: usize = 32_768;
const HEAP_BYTES: usize = 8 * 1024 * 1024;
type Entry = (OsString, Stamp);

#[derive(Default)]
pub(in crate::sync) struct Siblings {
    rows: Entries,
    bytes: usize,
    runs: Vec<Range<usize>>,
    store: Store,
    /// Folders among the spilled entries.
    folders: Entries,
    paired: bool,
    #[cfg(target_os = "macos")]
    fold: bool,
}

fn duplicate(name: &OsString) -> io::Error {
    super::collision(name, name)
}

impl Siblings {
    pub(in crate::sync) fn len(&self) -> usize {
        self.store.len() + self.rows.len()
    }

    /// The whole sorted listing, unless it was too large to keep in memory.
    pub(in crate::sync) fn memory(&self) -> Option<&Entries> {
        self.runs.is_empty().then_some(&self.rows)
    }

    /// Every folder, however large the listing. In no particular order.
    pub(in crate::sync) fn folders(&self) -> impl Iterator<Item = &Entry> {
        let rows = self.rows.iter().filter(|(_, s)| s.kind == Kind::Dir);
        self.folders.iter().chain(rows)
    }

    /// Pair other spellings in listings that fit in memory. The join checks
    /// larger ones.
    pub(in crate::sync) fn pair_names(
        &self,
        other: &mut Self,
        names: Names,
        cancel: &Cancellation,
    ) -> io::Result<()> {
        if self.runs.is_empty() && other.runs.is_empty() && !other.paired {
            if super::pair_names(&self.rows, &mut other.rows, names, cancel)? {
                other.sort()?;
            }
            other.paired = true;
        }
        Ok(())
    }

    // Check wire order before sorting. A run is flushed only on the next
    // push, so the preceding name is still available across run boundaries.
    pub(in crate::sync) fn last_name(&self) -> Option<&OsString> {
        self.rows.last().map(|row| &row.0)
    }

    pub(in crate::sync) fn push(
        &mut self,
        name: OsString,
        stamp: Stamp,
        scratch: &dyn Fn() -> io::Result<File>,
        cancel: &Cancellation,
    ) -> io::Result<()> {
        if self.rows.len() == RUN || self.bytes >= HEAP_BYTES {
            self.spill(scratch, cancel)?;
        }
        self.bytes += name.len() + stamp.target.as_ref().map_or(0, |target| target.len());
        self.rows.push((name, stamp));
        Ok(())
    }

    fn sort(&mut self) -> io::Result<()> {
        self.rows.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        for pair in self.rows.windows(2) {
            if pair[0].0 == pair[1].0 {
                return Err(duplicate(&pair[0].0));
            }
        }
        Ok(())
    }

    #[cfg(target_os = "macos")]
    fn needs_fold(&self) -> bool {
        self.fold
            || self.rows.iter().any(|(name, _)| {
                name.as_encoded_bytes()
                    .iter()
                    .any(|b| !b.is_ascii() || b.is_ascii_uppercase())
            })
    }

    fn spill(
        &mut self,
        scratch: &dyn Fn() -> io::Result<File>,
        cancel: &Cancellation,
    ) -> io::Result<()> {
        self.sort()?;
        #[cfg(target_os = "macos")]
        {
            self.fold = self.needs_fold();
        }
        let start = self.store.len();
        for (name, stamp) in self.rows.drain(..) {
            cancel.check()?;
            if stamp.kind == Kind::Dir {
                self.folders.push((name.clone(), stamp.clone()));
            }
            let row = Row {
                path: name.into(),
                action: Action::Add,
                reason: Reason::SourceOnly,
                bytes_to_copy: 0,
                bytes_read_per_side: 0,
            };
            self.store.push(
                Record {
                    row,
                    source: Some(stamp),
                    destination: None,
                },
                scratch,
            )?;
        }
        self.runs.push(start..self.store.len());
        self.bytes = 0;
        Ok(())
    }

    pub(in crate::sync) fn finish(
        &mut self,
        scratch: &dyn Fn() -> io::Result<File>,
        cancel: &Cancellation,
    ) -> io::Result<()> {
        if self.runs.is_empty() {
            self.sort()?;
        } else {
            self.spill(scratch, cancel)?;
            self.rows = Vec::new();
            self.store.finish()?;
        }
        cancel.check()
    }

    fn sorted(self) -> io::Result<Sorted> {
        let mut sorted = Sorted {
            memory: self.rows.into_iter(),
            store: self.store,
            heads: BTreeMap::new(),
        };
        for range in self.runs {
            sorted.advance(Run {
                range,
                page: Default::default(),
            })?;
        }
        Ok(sorted)
    }

    pub(in crate::sync) fn chunks(
        self,
        size: usize,
        mut visit: impl FnMut(&[Entry]) -> io::Result<()>,
    ) -> io::Result<()> {
        if self.runs.is_empty() {
            return self.rows.chunks(size).try_for_each(visit);
        }
        let mut sorted = self.sorted()?;
        let mut page = Vec::with_capacity(size);
        while let Some(entry) = sorted.next()? {
            page.push(entry);
            if page.len() == size {
                visit(&page)?;
                page.clear();
            }
        }
        if !page.is_empty() {
            visit(&page)?;
        }
        Ok(())
    }

    // A matching name must stay in the same window on both sides. Check
    // aliases across the full union, even outside an explicit selection.
    pub(in crate::sync) fn windows(
        self,
        mut other: Self,
        names: Names,
        cancel: &Cancellation,
        _scratch: &dyn Fn() -> io::Result<File>,
        mut visit: impl FnMut(Entries, Entries) -> io::Result<()>,
    ) -> io::Result<()> {
        if self.runs.is_empty() && other.runs.is_empty() {
            self.pair_names(&mut other, names, cancel)?;
            return visit(self.rows, other.rows);
        }
        #[cfg(target_os = "macos")]
        let mut keys = (self.needs_fold() || other.needs_fold()).then(Self::default);
        #[cfg(target_os = "macos")]
        let fold = names == Names::Caseless;
        let (mut left, mut right) = (self.sorted()?, other.sorted()?);
        let (mut a, mut b) = (left.next()?, right.next()?);
        while a.is_some() || b.is_some() {
            let (mut x, mut y) = (Vec::new(), Vec::new());
            while (a.is_some() || b.is_some()) && x.len().max(y.len()) < 1024 {
                cancel.check()?;
                let order = match (&a, &b) {
                    (Some(l), Some(r)) => l.0.cmp(&r.0),
                    (None, _) => std::cmp::Ordering::Greater,
                    (_, None) => std::cmp::Ordering::Less,
                };
                #[cfg(target_os = "macos")]
                if let Some(keys) = &mut keys {
                    let (name, stamp) = if order.is_gt() {
                        b.as_ref()
                    } else {
                        a.as_ref()
                    }
                    .unwrap();
                    let key = String::from_utf16(&super::darwin::key(name, fold)?)
                        .map_err(io::Error::other)?;
                    keys.push(key.into(), stamp.clone(), _scratch, cancel)?;
                }
                if !order.is_gt() {
                    x.push(a.take().unwrap());
                    a = left.next()?;
                }
                if !order.is_lt() {
                    y.push(b.take().unwrap());
                    b = right.next()?;
                }
            }
            visit(x, y)?;
        }
        #[cfg(target_os = "macos")]
        if let Some(mut keys) = keys {
            keys.finish(_scratch, cancel)?;
            keys.chunks(256, |_| cancel.check())?;
        }
        Ok(())
    }
}

struct Run {
    range: Range<usize>,
    page: std::vec::IntoIter<Record>,
}

struct Sorted {
    memory: std::vec::IntoIter<Entry>,
    store: Store,
    heads: BTreeMap<OsString, (Stamp, Run)>,
}

impl Sorted {
    fn advance(&mut self, mut run: Run) -> io::Result<()> {
        if run.page.len() == 0 && !run.range.is_empty() {
            let count = run.range.len().min(256);
            run.page = self.store.page(run.range.start, count)?.into_iter();
            if run.page.len() != count {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            run.range.start += count;
        }
        if let Some(row) = run.page.next() {
            let stamp = row.source.ok_or(io::ErrorKind::InvalidData)?;
            let head = self.heads.entry(row.row.path.into_os_string());
            if let std::collections::btree_map::Entry::Occupied(e) = head {
                return Err(duplicate(e.key()));
            }
            head.or_insert((stamp, run));
        }
        Ok(())
    }

    fn next(&mut self) -> io::Result<Option<Entry>> {
        if let Some((name, (stamp, run))) = self.heads.pop_first() {
            self.advance(run)?;
            Ok(Some((name, stamp)))
        } else {
            Ok(self.memory.next())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::scan::Root;

    #[test]
    fn merge_runs_in_byte_order_and_reject_cross_run_duplicates() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let stamp = Root::open(&tmp.path().canonicalize()?)?.initial;
        let cancel = Cancellation::default();
        let scratch = tempfile::tempfile;
        for repeated in [false, true] {
            let mut listing = Siblings::default();
            for i in (0..RUN + 3).rev() {
                let n = if repeated && i == 1 { RUN } else { i };
                listing.push(format!("f{n:06}").into(), stamp.clone(), &scratch, &cancel)?;
            }
            listing.finish(&scratch, &cancel)?;
            assert!(listing.store.spilled());
            assert_eq!(listing.runs.len(), 2);
            let mut count = 0;
            let result = listing.chunks(128, |page| {
                for (name, item) in page {
                    if !repeated {
                        assert_eq!(name.to_str().unwrap(), format!("f{count:06}"));
                        assert_eq!(item, &stamp);
                    }
                    count += 1;
                }
                Ok(())
            });
            if repeated {
                assert!(result.unwrap_err().to_string().contains("same name"));
            } else {
                result?;
                assert_eq!(count, RUN + 3);
            }
        }
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn unselected_unicode_alias_on_the_small_side_still_blocks_the_join() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let stamp = Root::open(&tmp.path().canonicalize()?)?.initial;
        let cancel = Cancellation::default();
        let scratch = tempfile::tempfile;
        let mut left = Siblings::default();
        let mut right = Siblings::default();
        for i in 0..=RUN {
            left.push(format!("k{i:06}").into(), stamp.clone(), &scratch, &cancel)?;
        }
        right.push("K032768".into(), stamp, &scratch, &cancel)?;
        left.finish(&scratch, &cancel)?;
        right.finish(&scratch, &cancel)?;
        let result = left.windows(right, Names::Caseless, &cancel, &scratch, |_, _| Ok(()));
        assert!(result.unwrap_err().to_string().contains("same name"));
        Ok(())
    }
}
