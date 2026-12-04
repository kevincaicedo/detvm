//! A list that only grows, and whose copies share what they have in common.
//!
//! A board keeps journals: every packet through its switch, every message the guest sent
//! the monitor. They grow for as long as the run lasts. A snapshot holds the board, and so
//! the journals as they were. If that were a copy of every line, a snapshot late in a run
//! would cost more than one early in it, for no reason the guest gives: the first
//! measurement of milestone M7 showed exactly that, a quarter of a millisecond per snapshot
//! after one second of a database's workload, all of it journal lines.
//!
//! So a journal is a [`Log`]: its lines sit in pieces of 64, and a copy of the log holds
//! the same pieces. Only the last, unfinished piece is copied when one of the two goes on
//! writing. A copy costs one pointer for every 64 lines, and no line.

use std::ops::Index;
use std::sync::Arc;

/// How many items a piece holds.
const PIECE: usize = 64;

/// A list that only grows: see the top of this module.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Log<T> {
    /// Every piece but the last is full.
    pieces: Vec<Arc<Vec<T>>>,
    len: usize,
}

impl<T> Default for Log<T> {
    fn default() -> Self {
        Self { pieces: Vec::new(), len: 0 }
    }
}

impl<T: Clone> Log<T> {
    /// An empty log.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds `item` at the end.
    pub fn push(&mut self, item: T) {
        match self.pieces.last_mut() {
            // A piece that a copy of the log also holds is copied here, once, and the
            // copy of the log keeps its own.
            Some(last) if last.len() < PIECE => Arc::make_mut(last).push(item),
            _ => {
                let mut piece = Vec::with_capacity(PIECE);
                piece.push(item);
                self.pieces.push(Arc::new(piece));
            }
        }
        self.len += 1;
    }

    /// How many items the log holds.
    #[must_use]
    pub fn len(&self) -> usize {
        self.len
    }

    /// Whether the log holds nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Item number `index`, counting from zero.
    #[must_use]
    pub fn get(&self, index: usize) -> Option<&T> {
        self.pieces.get(index / PIECE)?.get(index % PIECE)
    }

    /// The item added last.
    #[must_use]
    pub fn last(&self) -> Option<&T> {
        self.pieces.last()?.last()
    }

    /// The items, in the order they were added.
    pub fn iter(&self) -> impl Iterator<Item = &T> + '_ {
        self.pieces.iter().flat_map(|piece| piece.iter())
    }

    /// A plain list of all the items.
    #[must_use]
    pub fn to_vec(&self) -> Vec<T> {
        self.iter().cloned().collect()
    }
}

impl<T> Index<usize> for Log<T> {
    type Output = T;

    fn index(&self, index: usize) -> &T {
        &self.pieces[index / PIECE][index % PIECE]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filled(count: usize) -> Log<String> {
        let mut log = Log::new();
        for number in 0..count {
            log.push(format!("line {number}"));
        }
        log
    }

    #[test]
    fn a_log_holds_what_was_added_in_order() {
        let log = filled(200);
        assert_eq!(log.len(), 200);
        assert!(!log.is_empty() && Log::<u8>::new().is_empty());
        assert_eq!(
            log.to_vec(),
            (0..200).map(|number| format!("line {number}")).collect::<Vec<_>>()
        );
        assert_eq!(log.iter().count(), 200);
        assert_eq!(
            (&log[0], &log[63], &log[64], &log[199]),
            (
                &"line 0".to_owned(),
                &"line 63".to_owned(),
                &"line 64".to_owned(),
                &"line 199".to_owned()
            )
        );
        assert_eq!(log.get(199), log.last());
        assert_eq!(log.get(200), None);
        assert_eq!(Log::<u8>::new().last(), None);
    }

    #[test]
    fn a_copy_stays_as_it_was_and_shares_its_full_pieces() {
        for count in [0, 1, 63, 64, 65, 130] {
            let mut log = filled(count);
            let copy = log.clone();
            assert_eq!(copy, log);
            log.push("more".to_owned());
            log.push("and more".to_owned());
            assert_eq!(copy.len(), count);
            assert_eq!(copy, filled(count), "a copy of {count} lines");
            assert_eq!(log.len(), count + 2);
            assert_eq!(log.last().map(String::as_str), Some("and more"));
            assert_ne!(copy, log);
            // Every piece that was full when the copy was made is the same memory in both.
            for (index, piece) in copy.pieces.iter().enumerate() {
                let shared = Arc::ptr_eq(piece, &log.pieces[index]);
                assert_eq!(shared, piece.len() == PIECE, "{count} lines, piece {index}");
            }
        }
    }

    #[test]
    fn two_logs_with_the_same_items_are_equal_however_they_were_made() {
        let straight = filled(150);
        // The same lines, with copies taken and dropped on the way.
        let mut interrupted = Log::new();
        for number in 0..150 {
            let _copy = interrupted.clone();
            interrupted.push(format!("line {number}"));
        }
        assert_eq!(straight, interrupted);
    }
}
