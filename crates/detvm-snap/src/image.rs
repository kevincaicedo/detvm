//! The memory of a snapshot: copies of pages, shared between snapshots.
//!
//! A snapshot must hold all of a guest's memory, and may only cost what changed. So the
//! memory of a snapshot is not an array of bytes. It is a small tree: a few levels of
//! nodes with 64 entries each, and at the bottom one copy per page that is not zeroes.
//!
//! Two snapshots of one run share everything they have in common. The second is made from
//! the first by replacing the pages that changed in between, and only the nodes on the way
//! down to those pages are made anew. Every other node, and every other page, is the same
//! piece of memory in both.
//!
//! That gives the three operations their costs, none of which grows with the size of the
//! guest's memory:
//!
//! * **A copy** of an image is one pointer.
//! * **Replacing a page** makes at most one new node per level.
//! * **Comparing two images** walks only where they differ: two nodes that are the same
//!   piece of memory hold the same pages, and are skipped whole. A restore uses this to
//!   find the pages that differ between where a machine is and where it is to go, whatever
//!   path lies between the two snapshots.
//!
//! A page of zeroes is not stored. An image with no page at all is a memory of zeroes,
//! which is what a fresh VM has.

use std::sync::Arc;

use detvm_core::{PAGE, PageTerm};

/// How many entries a node has, as a power of two.
const BITS: u32 = 6;
/// How many entries a node has.
const FAN: usize = 1 << BITS;

/// One page as a snapshot keeps it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageCopy {
    /// The page's content.
    pub bytes: [u8; PAGE],
    /// What the page adds to the hash of memory, when that was known as the copy was made.
    /// With it the page can be put back without hashing it again.
    pub term: Option<PageTerm>,
}

#[derive(Clone, Debug)]
enum Node {
    /// Entries that lead to further nodes.
    Inner([Option<Arc<Node>>; FAN]),
    /// Entries that are pages.
    Leaf([Option<Arc<PageCopy>>; FAN]),
}

/// The whole content of a guest's memory at one moment: see the top of this module.
#[derive(Clone, Debug)]
pub struct MemoryImage {
    root: Option<Arc<Node>>,
    /// How many levels of nodes there are. With one, the root's entries are pages.
    levels: u32,
    /// How many pages the memory has.
    pages: usize,
    /// How many of them the image holds a copy of: the ones that are not zeroes.
    held: usize,
}

/// The entry of `page` in a node `level` levels above the pages.
fn slot(page: usize, level: u32) -> usize {
    (page >> (BITS * level)) & (FAN - 1)
}

impl MemoryImage {
    /// A memory of `pages` pages of zeroes.
    #[must_use]
    pub fn zeroes(pages: usize) -> Self {
        let mut levels = 1;
        while (1usize << (BITS * levels)) < pages {
            levels += 1;
        }
        Self { root: None, levels, pages, held: 0 }
    }

    /// How many pages the memory has.
    #[must_use]
    pub fn pages(&self) -> usize {
        self.pages
    }

    /// How many pages the image holds a copy of: those that are not zeroes.
    #[must_use]
    pub fn held(&self) -> usize {
        self.held
    }

    /// The copy of `page`. `None` for a page of zeroes, and for one beyond the memory.
    #[must_use]
    pub fn get(&self, page: usize) -> Option<&PageCopy> {
        if page >= self.pages {
            return None;
        }
        let mut node = self.root.as_deref()?;
        let mut level = self.levels - 1;
        loop {
            match node {
                Node::Inner(entries) => {
                    node = entries[slot(page, level)].as_deref()?;
                    level -= 1;
                }
                Node::Leaf(entries) => return entries[slot(page, level)].as_deref(),
            }
        }
    }

    /// Page `page` now holds `content`, which adds `term` to the hash of memory if that is
    /// known. Zeroes are stored as nothing. A page beyond the memory is ignored.
    pub fn set(&mut self, page: usize, content: &[u8; PAGE], term: Option<PageTerm>) {
        if page >= self.pages {
            return;
        }
        let copy = content
            .iter()
            .any(|byte| *byte != 0)
            .then(|| Arc::new(PageCopy { bytes: *content, term }));
        let (was, is) = Self::set_in(&mut self.root, self.levels - 1, page, copy);
        self.held = self.held + usize::from(is) - usize::from(was);
    }

    /// Puts `copy` at `page` below `node`, which is `level` levels above the pages. Returns
    /// whether there was a copy before and whether there is one now.
    fn set_in(
        node: &mut Option<Arc<Node>>,
        level: u32,
        page: usize,
        copy: Option<Arc<PageCopy>>,
    ) -> (bool, bool) {
        if node.is_none() && copy.is_none() {
            return (false, false);
        }
        let node = node.get_or_insert_with(|| {
            Arc::new(if level == 0 {
                Node::Leaf([const { None }; FAN])
            } else {
                Node::Inner([const { None }; FAN])
            })
        });
        // A node that an older image also holds is copied here, and the older image keeps
        // its own. This is all that taking a snapshot costs beyond the pages themselves.
        match Arc::make_mut(node) {
            Node::Leaf(entries) => {
                let entry = &mut entries[slot(page, level)];
                let changed = (entry.is_some(), copy.is_some());
                *entry = copy;
                changed
            }
            Node::Inner(entries) => {
                Self::set_in(&mut entries[slot(page, level)], level - 1, page, copy)
            }
        }
    }

    /// Calls `each` with every page the image holds a copy of, lowest number first.
    pub fn for_each<'a>(&'a self, mut each: impl FnMut(usize, &'a PageCopy)) {
        Self::walk(self.root.as_deref(), self.levels - 1, 0, &mut each);
    }

    fn walk<'a>(
        node: Option<&'a Node>,
        level: u32,
        first: usize,
        each: &mut impl FnMut(usize, &'a PageCopy),
    ) {
        match node {
            None => {}
            Some(Node::Leaf(entries)) => {
                for (index, entry) in entries.iter().enumerate() {
                    if let Some(copy) = entry {
                        each(first + index, copy);
                    }
                }
            }
            Some(Node::Inner(entries)) => {
                for (index, entry) in entries.iter().enumerate() {
                    let below = first + (index << (BITS * level));
                    Self::walk(entry.as_deref(), level - 1, below, each);
                }
            }
        }
    }

    /// Every page the image holds a copy of, lowest number first.
    #[must_use]
    pub fn held_pages(&self) -> Vec<(usize, &PageCopy)> {
        let mut pages = Vec::with_capacity(self.held);
        self.for_each(|page, copy| pages.push((page, copy)));
        pages
    }

    /// Calls `each` with every page that may differ between this image and `other`, lowest
    /// number first. A page is left out only when both images hold the very same copy of
    /// it, or both hold none. So every page whose content differs is named, and a page may
    /// be named whose content is equal after all, when the two copies were made apart.
    ///
    /// The cost follows the differences: a node that both images share is not entered.
    pub fn differences(&self, other: &Self, mut each: impl FnMut(usize)) {
        debug_assert_eq!(self.levels, other.levels, "two images of memories of different sizes");
        Self::compare(self.root.as_ref(), other.root.as_ref(), self.levels - 1, 0, &mut each);
    }

    fn compare(
        one: Option<&Arc<Node>>,
        two: Option<&Arc<Node>>,
        level: u32,
        first: usize,
        each: &mut impl FnMut(usize),
    ) {
        match (one, two) {
            (None, None) => {}
            (Some(one), Some(two)) if Arc::ptr_eq(one, two) => {}
            (Some(one), Some(two)) => match (&**one, &**two) {
                (Node::Leaf(ones), Node::Leaf(twos)) => {
                    for (index, pair) in ones.iter().zip(twos).enumerate() {
                        let same = match pair {
                            (None, None) => true,
                            (Some(one), Some(two)) => Arc::ptr_eq(one, two),
                            _ => false,
                        };
                        if !same {
                            each(first + index);
                        }
                    }
                }
                (Node::Inner(ones), Node::Inner(twos)) => {
                    for (index, (one, two)) in ones.iter().zip(twos).enumerate() {
                        let below = first + (index << (BITS * level));
                        Self::compare(one.as_ref(), two.as_ref(), level - 1, below, each);
                    }
                }
                // Two images of one size have their pages at the same depth.
                _ => {}
            },
            (Some(only), None) | (None, Some(only)) => {
                Self::walk(Some(only), level, first, &mut |page, _| each(page));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A page that says which page it is and which version of it.
    fn page(number: usize, version: u8) -> [u8; PAGE] {
        let mut bytes = [version; PAGE];
        bytes[..8].copy_from_slice(&(number as u64).to_le_bytes());
        bytes[8] = 1;
        bytes
    }

    fn differences(one: &MemoryImage, two: &MemoryImage) -> Vec<usize> {
        let mut pages = Vec::new();
        one.differences(two, |page| pages.push(page));
        pages
    }

    #[test]
    fn an_image_holds_what_was_put_in_and_zeroes_everywhere_else() {
        // 128 MiB of guest memory, and pages in every corner of it.
        let pages = 32_768;
        let mut image = MemoryImage::zeroes(pages);
        assert_eq!((image.pages(), image.held()), (pages, 0));
        let numbers = [0, 1, 63, 64, 4095, 4096, 20_000, pages - 1];
        for number in numbers {
            assert!(image.get(number).is_none());
            image.set(number, &page(number, 1), Some(PageTerm::of(number, &page(number, 1))));
        }
        assert_eq!(image.held(), numbers.len());
        for number in numbers {
            let copy = image.get(number).expect("the page that was put in");
            assert_eq!(copy.bytes, page(number, 1));
            assert_eq!(copy.term, Some(PageTerm::of(number, &page(number, 1))));
        }
        assert!(image.get(2).is_none() && image.get(pages).is_none());
        assert_eq!(
            image.held_pages().iter().map(|(number, _)| *number).collect::<Vec<_>>(),
            numbers
        );

        // A page beyond the memory is not stored.
        image.set(pages, &page(pages, 1), None);
        assert_eq!(image.held(), numbers.len());
    }

    #[test]
    fn a_page_of_zeroes_is_stored_as_nothing() {
        let mut image = MemoryImage::zeroes(1000);
        image.set(7, &page(7, 1), None);
        image.set(8, &[0; PAGE], None);
        assert_eq!(image.held(), 1);
        // Cleared again, the page is gone, and clearing twice changes nothing.
        image.set(7, &[0; PAGE], None);
        image.set(7, &[0; PAGE], None);
        assert_eq!(image.held(), 0);
        assert!(image.get(7).is_none());
        assert!(image.held_pages().is_empty());
    }

    #[test]
    fn a_later_image_leaves_the_earlier_one_as_it_was_and_shares_the_rest() {
        let mut image = MemoryImage::zeroes(32_768);
        for number in [5, 6, 9000] {
            image.set(number, &page(number, 1), None);
        }
        let first = image.clone();

        image.set(6, &page(6, 2), None);
        image.set(30_000, &page(30_000, 2), None);
        let second = image.clone();

        assert_eq!(first.get(6).map(|copy| copy.bytes), Some(page(6, 1)));
        assert!(first.get(30_000).is_none());
        assert_eq!(second.get(6).map(|copy| copy.bytes), Some(page(6, 2)));
        assert_eq!((first.held(), second.held()), (3, 4));
        // The pages nobody changed are the same piece of memory in both.
        let same = |number: usize| match (first.get(number), second.get(number)) {
            (Some(one), Some(two)) => std::ptr::eq(one, two),
            _ => false,
        };
        assert!(same(5) && same(9000) && !same(6));
    }

    #[test]
    fn two_images_differ_where_one_was_changed_and_nowhere_else() {
        let mut image = MemoryImage::zeroes(32_768);
        for number in 0..3000 {
            image.set(number * 10, &page(number * 10, 1), None);
        }
        let base = image.clone();
        assert!(differences(&base, &image).is_empty());

        // One page changed, one cleared, one new: on both branches of a snapshot.
        let mut left = base.clone();
        left.set(50, &page(50, 2), None);
        left.set(60, &[0; PAGE], None);
        left.set(31_001, &page(31_001, 2), None);
        assert_eq!(differences(&base, &left), [50, 60, 31_001]);
        assert_eq!(differences(&left, &base), [50, 60, 31_001]);

        let mut right = base.clone();
        right.set(70, &page(70, 3), None);
        right.set(31_001, &page(31_001, 3), None);
        // From one branch to the other: everything either of them changed.
        assert_eq!(differences(&left, &right), [50, 60, 70, 31_001]);

        // Against a memory of zeroes, every page that is held.
        let zeroes = MemoryImage::zeroes(32_768);
        assert_eq!(differences(&zeroes, &left).len(), left.held());
        assert_eq!(differences(&left, &zeroes).len(), left.held());
    }

    #[test]
    fn a_page_set_again_to_what_it_held_may_be_named_and_nothing_is_missed() {
        let mut image = MemoryImage::zeroes(4096);
        image.set(9, &page(9, 1), None);
        let before = image.clone();
        image.set(9, &page(9, 1), None);
        // The content is equal. The copies are two, so the page is named: a restore then
        // writes it once more than it had to, and is still right.
        assert_eq!(differences(&before, &image), [9]);
    }

    #[test]
    fn a_small_memory_and_a_large_one_both_fit() {
        for pages in [1, 64, 65, 4096, 4097, 262_144, 262_145, 2_000_000] {
            let mut image = MemoryImage::zeroes(pages);
            image.set(pages - 1, &page(pages - 1, 1), None);
            image.set(0, &page(0, 1), None);
            assert_eq!(image.get(pages - 1).map(|copy| copy.bytes), Some(page(pages - 1, 1)));
            assert_eq!(image.held(), if pages == 1 { 1 } else { 2 }, "{pages} pages");
        }
    }

    #[test]
    fn an_image_can_go_to_another_thread() {
        fn plain<T: Send + Sync + 'static>() {}
        plain::<MemoryImage>();
    }
}
