//! Sets of memory pages, and a hash of memory that is kept up to date page by page.
//!
//! A guest's memory is large and a run changes little of it at a time: under a database's
//! workload about 650 pages of 32,768 in a tenth of a second. Everything a snapshot does
//! with memory is therefore done by page, and only to the pages that changed: copying them,
//! writing them back, and hashing them. This module holds the two plain pieces that needs.
//!
//! [`PageSet`] says which pages. The host's list of the pages a guest wrote to is one, and
//! so is the monitor's own list of what its devices wrote.
//!
//! [`MemoryHash`] is one hash for the whole of memory that can be corrected for one changed
//! page without reading the others. A hash over all the bytes in order cannot: change one
//! byte, and everything after it has to be hashed again. So this one is a **sum**. Every
//! page gives one number of 256 bits, the BLAKE3 hash of its content keyed with its
//! position, and the hash of memory is the sum of them all. When a page changes, its old
//! number is taken out of the sum and its new one is added.
//!
//! A page of zeroes gives the number zero. Memory that was never touched and memory that
//! was written and then cleared are the same memory, and with this they have the same
//! hash: the value follows the content alone, never the order or the number of writes.
//!
//! A sum of hashes is weaker than a hash against somebody who chooses pages to make two
//! memories collide. Nobody does that here. The hash is compared between runs of the same
//! guest, to notice that they went apart, and there a chance of 2^-256 per differing page
//! is the same as none.

use std::sync::Arc;

use crate::twin::Hash;

/// The size of a page of guest memory, in bytes.
pub const PAGE: usize = 4096;

/// A set of pages, by number: one bit for each.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PageSet {
    words: Vec<u64>,
}

impl PageSet {
    /// An empty set with room for `pages` pages.
    #[must_use]
    pub fn new(pages: usize) -> Self {
        Self { words: vec![0; pages.div_ceil(64)] }
    }

    /// The set whose bits are `words`: bit `n % 64` of word `n / 64` is page `n`. This is
    /// the form the host hands its list over in.
    #[must_use]
    pub fn from_words(words: Vec<u64>) -> Self {
        Self { words }
    }

    /// The set's bits, as [`PageSet::from_words`] takes them.
    #[must_use]
    pub fn words(&self) -> &[u64] {
        &self.words
    }

    /// Adds one page. The set grows when the page is beyond its room.
    pub fn insert(&mut self, page: usize) {
        if page / 64 >= self.words.len() {
            self.words.resize(page / 64 + 1, 0);
        }
        self.words[page / 64] |= 1 << (page % 64);
    }

    /// Adds every page that holds a byte of `len` bytes starting at byte `addr`.
    pub fn insert_bytes(&mut self, addr: u64, len: usize) {
        if len == 0 {
            return;
        }
        let first = (addr / PAGE as u64) as usize;
        let last = ((addr + len as u64 - 1) / PAGE as u64) as usize;
        for page in first..=last {
            self.insert(page);
        }
    }

    /// Takes one page out.
    pub fn remove(&mut self, page: usize) {
        if let Some(word) = self.words.get_mut(page / 64) {
            *word &= !(1 << (page % 64));
        }
    }

    /// Whether `page` is in the set.
    #[must_use]
    pub fn contains(&self, page: usize) -> bool {
        self.words.get(page / 64).is_some_and(|word| word & (1 << (page % 64)) != 0)
    }

    /// Adds every page of `other`.
    pub fn add(&mut self, other: &Self) {
        self.add_words(&other.words);
    }

    /// Adds every page of a set given as its bits.
    pub fn add_words(&mut self, words: &[u64]) {
        if words.len() > self.words.len() {
            self.words.resize(words.len(), 0);
        }
        for (mine, theirs) in self.words.iter_mut().zip(words) {
            *mine |= theirs;
        }
    }

    /// How many pages the set holds.
    #[must_use]
    pub fn len(&self) -> usize {
        self.words.iter().map(|word| word.count_ones() as usize).sum()
    }

    /// Whether the set holds no page.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.words.iter().all(|word| *word == 0)
    }

    /// Empties the set and returns what it held.
    pub fn take(&mut self) -> Self {
        let room = self.words.len();
        Self { words: std::mem::replace(&mut self.words, vec![0; room]) }
    }

    /// The pages, lowest number first.
    pub fn iter(&self) -> impl Iterator<Item = usize> + '_ {
        self.words.iter().enumerate().flat_map(|(index, &word)| {
            let mut left = word;
            std::iter::from_fn(move || {
                if left == 0 {
                    return None;
                }
                let bit = left.trailing_zeros() as usize;
                left &= left - 1;
                Some(index * 64 + bit)
            })
        })
    }
}

/// What one page adds to the hash of memory: a number of 256 bits, as four words of 64,
/// lowest first.
///
/// It can be kept beside a copy of the page. Whoever later puts the copy back into memory
/// then hands this over with it, and the page does not have to be hashed again.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PageTerm([u64; 4]);

impl PageTerm {
    /// What a page of zeroes adds: nothing.
    pub const ZERO: Self = Self([0; 4]);

    /// What a page at position `page` with this content adds.
    ///
    /// The position goes in as the key of a keyed hash, and the content is the whole
    /// input. A page is then exactly four of BLAKE3's blocks of a kilobyte, which the hash
    /// works on side by side. With the position in front of the content the blocks no
    /// longer line up. Measured in milestone M7 on a recorded run under a database's
    /// workload: the hash of memory at every hundredth exit made the run 1.5 s longer
    /// that way, and makes it 0.9 s longer this way.
    #[must_use]
    pub fn of(page: usize, content: &[u8]) -> Self {
        let zeroes = match content.len() {
            // One comparison of the whole page, which the library does many bytes at a time.
            PAGE => *content == [0; PAGE],
            _ => content.iter().all(|byte| *byte == 0),
        };
        if zeroes {
            return Self::ZERO;
        }
        let mut key = *b"detvm: one page of guest memory.";
        key[24..].copy_from_slice(&(page as u64).to_le_bytes());
        let hash = blake3::keyed_hash(&key, content);
        let mut words = [0; 4];
        for (word, bytes) in words.iter_mut().zip(hash.as_bytes().chunks_exact(8)) {
            *word = u64::from_le_bytes(bytes.try_into().unwrap_or([0; 8]));
        }
        Self(words)
    }
}

/// `sum + add - take`, in arithmetic that wraps at 2^256.
fn moved(sum: PageTerm, take: PageTerm, add: PageTerm) -> PageTerm {
    let mut out = [0; 4];
    let (mut carry, mut borrow) = (false, false);
    for (index, word) in out.iter_mut().enumerate() {
        let (with, over_one) = sum.0[index].overflowing_add(add.0[index]);
        let (with, over_two) = with.overflowing_add(u64::from(carry));
        carry = over_one || over_two;
        *word = with;
    }
    for (index, word) in out.iter_mut().enumerate() {
        let (less, under_one) = word.overflowing_sub(take.0[index]);
        let (less, under_two) = less.overflowing_sub(u64::from(borrow));
        borrow = under_one || under_two;
        *word = less;
    }
    PageTerm(out)
}

/// How many pages' numbers are kept together in one piece: see [`MemoryHash`].
const PIECE: usize = 512;

/// A hash of a whole memory that is corrected page by page: see the top of this module.
///
/// To take a page's old number out of the sum, the hash keeps every page's number: 32
/// bytes for each page there is, 24 MiB for a memory of 3 GiB. A machine that starts from
/// a snapshot starts with a copy of the snapshot's hash, and a copy of all those numbers
/// would make every such start cost as much as memory is large: 10 ms for 3 GiB, measured
/// in milestone M7, where the rest of the start takes 2. So the numbers sit in pieces of
/// 512 pages, and a copy of the hash holds the same pieces. A piece is copied when one of
/// the two changes a page in it. A new memory of zeroes is one piece, held as often as it
/// takes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemoryHash {
    /// What each page adds, as of the last time it was looked at. Entries past the last
    /// page stay zero.
    terms: Vec<Arc<[PageTerm; PIECE]>>,
    pages: usize,
    sum: PageTerm,
}

impl MemoryHash {
    /// The hash of `pages` pages of zeroes.
    #[must_use]
    pub fn new(pages: usize) -> Self {
        let zeroes = Arc::new([PageTerm::ZERO; PIECE]);
        Self { terms: vec![zeroes; pages.div_ceil(PIECE)], pages, sum: PageTerm::ZERO }
    }

    /// How many pages the memory has.
    #[must_use]
    pub fn pages(&self) -> usize {
        self.pages
    }

    /// Page `page` now holds `content`: the hash is corrected for it. A page beyond the
    /// memory is ignored.
    pub fn update(&mut self, page: usize, content: &[u8]) {
        self.set(page, PageTerm::of(page, content));
    }

    /// Page `page` now holds the content that `term` was worked out from, at this same
    /// position. A page beyond the memory is ignored.
    pub fn set(&mut self, page: usize, term: PageTerm) {
        let old = self.term(page);
        // A page that adds what it added before changes nothing, and must not make this
        // hash take a piece of its own.
        if page >= self.pages || old == term {
            return;
        }
        self.sum = moved(self.sum, old, term);
        Arc::make_mut(&mut self.terms[page / PIECE])[page % PIECE] = term;
    }

    /// What page `page` adds, as of its last update. A page beyond the memory adds
    /// nothing.
    #[must_use]
    pub fn term(&self, page: usize) -> PageTerm {
        if page >= self.pages {
            return PageTerm::ZERO;
        }
        self.terms[page / PIECE][page % PIECE]
    }

    /// The hash of memory as of the last updates.
    #[must_use]
    pub fn value(&self) -> Hash {
        let mut hash = [0; 32];
        for (bytes, word) in hash.chunks_exact_mut(8).zip(self.sum.0) {
            bytes.copy_from_slice(&word.to_le_bytes());
        }
        hash
    }

    /// The hash of `memory`, worked out from nothing: every page is read. This is what the
    /// page-by-page hash must equal at any moment, and what a test compares it with.
    #[must_use]
    pub fn of(memory: &[u8]) -> Hash {
        let mut hash = Self::new(memory.len().div_ceil(PAGE));
        for (page, content) in memory.chunks(PAGE).enumerate() {
            hash.update(page, content);
        }
        hash.value()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_set_holds_what_was_put_in_and_gives_it_back_in_order() {
        let mut set = PageSet::new(200);
        assert!(set.is_empty());
        for page in [199, 0, 64, 63, 64] {
            set.insert(page);
        }
        assert_eq!(set.iter().collect::<Vec<_>>(), [0, 63, 64, 199]);
        assert_eq!(set.len(), 4);
        set.insert(5);
        set.remove(5);
        set.remove(70_000);
        assert_eq!(set.len(), 4);
        assert!(set.contains(63) && !set.contains(62) && !set.contains(100_000));

        // A page beyond the room it was made with.
        set.insert(1000);
        assert!(set.contains(1000));

        let taken = set.take();
        assert!(set.is_empty());
        assert_eq!(taken.len(), 5);
        assert_eq!(PageSet::from_words(taken.words().to_vec()), taken);
    }

    #[test]
    fn bytes_are_the_pages_they_touch() {
        let mut set = PageSet::new(16);
        set.insert_bytes(4095, 1);
        set.insert_bytes(3 * 4096, 4097);
        set.insert_bytes(9 * 4096 + 5, 0);
        assert_eq!(set.iter().collect::<Vec<_>>(), [0, 3, 4]);
    }

    #[test]
    fn sets_add_up() {
        let (mut one, mut two) = (PageSet::new(10), PageSet::new(300));
        one.insert(1);
        two.insert(1);
        two.insert(299);
        one.add(&two);
        assert_eq!(one.iter().collect::<Vec<_>>(), [1, 299]);
        one.add_words(&[0b100]);
        assert_eq!(one.iter().collect::<Vec<_>>(), [1, 2, 299]);
    }

    /// Memory whose pages differ from each other and from zero.
    fn memory(pages: usize) -> Vec<u8> {
        (0..pages * PAGE).map(|at| ((at / PAGE) as u8).wrapping_add((at % 251) as u8) | 1).collect()
    }

    #[test]
    fn the_hash_kept_page_by_page_is_the_hash_worked_out_from_nothing() {
        let mut bytes = vec![0; 8 * PAGE];
        let mut hash = MemoryHash::new(8);
        assert_eq!(hash.value(), [0; 32]);
        assert_eq!(MemoryHash::of(&bytes), [0; 32]);

        // Writes, some to the same page twice, one that clears a page again.
        let writes: [(usize, u8); 6] = [(3, 7), (0, 1), (3, 9), (7, 200), (0, 0), (5, 5)];
        for (page, value) in writes {
            bytes[page * PAGE + 17] = value;
            hash.update(page, &bytes[page * PAGE..(page + 1) * PAGE]);
            assert_eq!(hash.value(), MemoryHash::of(&bytes), "after writing page {page}");
        }
        assert_ne!(hash.value(), [0; 32]);
    }

    #[test]
    fn the_hash_follows_the_content_and_not_the_way_there() {
        let target = memory(6);
        // In order, in reverse, and with a detour through other content.
        let mut forwards = MemoryHash::new(6);
        let mut backwards = MemoryHash::new(6);
        let mut detour = MemoryHash::new(6);
        for page in 0..6 {
            forwards.update(page, &target[page * PAGE..(page + 1) * PAGE]);
            detour.update(page, &[0xee; PAGE]);
        }
        for page in (0..6).rev() {
            backwards.update(page, &target[page * PAGE..(page + 1) * PAGE]);
            detour.update(page, &target[page * PAGE..(page + 1) * PAGE]);
        }
        assert_eq!(forwards, backwards);
        assert_eq!(forwards, detour);
        assert_eq!(forwards.value(), MemoryHash::of(&target));
    }

    #[test]
    fn the_same_content_in_another_place_is_another_memory() {
        let page = [0x5a; PAGE];
        let (mut first, mut second) = (MemoryHash::new(4), MemoryHash::new(4));
        first.update(1, &page);
        second.update(2, &page);
        assert_ne!(first.value(), second.value());
        // And two pages that swap their content do not cancel out.
        let other = [0xa5; PAGE];
        let (mut one, mut two) = (MemoryHash::new(4), MemoryHash::new(4));
        one.update(0, &page);
        one.update(1, &other);
        two.update(0, &other);
        two.update(1, &page);
        assert_ne!(one.value(), two.value());
    }

    #[test]
    fn a_term_kept_beside_a_page_stands_for_hashing_it_again() {
        let target = memory(4);
        let (mut hashed, mut handed) = (MemoryHash::new(4), MemoryHash::new(4));
        for page in 0..4 {
            let content = &target[page * PAGE..(page + 1) * PAGE];
            hashed.update(page, content);
            handed.set(page, PageTerm::of(page, content));
            assert_eq!(hashed.term(page), PageTerm::of(page, content));
        }
        assert_eq!(hashed, handed);
        // Cleared again, a page adds nothing.
        handed.set(2, PageTerm::ZERO);
        hashed.update(2, &[0; PAGE]);
        assert_eq!(hashed, handed);
        assert_eq!(PageTerm::of(9, &[0; PAGE]), PageTerm::ZERO);
        assert_eq!(hashed.term(100), PageTerm::ZERO);
    }

    #[test]
    fn a_copy_of_the_hash_shares_its_numbers_until_one_of_the_two_changes_a_page() {
        // Three pieces and a bit: 1,600 pages.
        let pages = 3 * PIECE + 64;
        let mut first = MemoryHash::new(pages);
        assert_eq!(first.terms.len(), 4);
        // A memory of zeroes is one piece, held four times.
        assert!(first.terms.iter().all(|piece| Arc::ptr_eq(piece, &first.terms[0])));
        let content = [7; PAGE];
        for page in [3, PIECE + 1, pages - 1] {
            first.update(page, &content);
        }
        let mut copy = first.clone();
        assert_eq!(copy, first);
        assert!(copy.terms.iter().zip(&first.terms).all(|(one, two)| Arc::ptr_eq(one, two)));

        // A page that adds what it added before takes no piece.
        copy.update(3, &content);
        copy.set(2 * PIECE, PageTerm::ZERO);
        assert!(Arc::ptr_eq(&copy.terms[0], &first.terms[0]));
        assert!(Arc::ptr_eq(&copy.terms[2], &first.terms[2]));

        // A page that changes takes its piece and no other, and the first hash keeps its
        // own numbers.
        let before = first.value();
        copy.update(PIECE + 1, &[8; PAGE]);
        copy.update(pages - 1, &[0; PAGE]);
        let shared: Vec<bool> =
            copy.terms.iter().zip(&first.terms).map(|(one, two)| Arc::ptr_eq(one, two)).collect();
        assert_eq!(shared, [true, false, true, false]);
        assert_eq!(first.value(), before);
        assert_eq!(first.term(PIECE + 1), PageTerm::of(PIECE + 1, &content));
        assert_ne!(copy.value(), before);

        // And the copy is the hash of what its memory now holds.
        let mut memory = vec![0; pages * PAGE];
        memory[3 * PAGE..4 * PAGE].fill(7);
        memory[(PIECE + 1) * PAGE..(PIECE + 2) * PAGE].fill(8);
        assert_eq!(copy.value(), MemoryHash::of(&memory));
        // A page past the end is ignored, in the last piece too.
        copy.set(pages, PageTerm::of(pages, &content));
        assert_eq!(copy.value(), MemoryHash::of(&memory));
        assert_eq!(copy.term(pages), PageTerm::ZERO);
    }

    #[test]
    fn the_sum_wraps_and_comes_back() {
        let (top, zero) = (PageTerm([u64::MAX; 4]), PageTerm::ZERO);
        let one = PageTerm([1, 0, 0, 0]);
        assert_eq!(moved(top, zero, one), zero);
        assert_eq!(moved(zero, one, zero), top);
        let some = PageTerm([3, u64::MAX, 0, 9]);
        assert_eq!(moved(moved(some, zero, top), top, zero), some);
    }
}
