//! Writing a device's state out as bytes, for the state hash.
//!
//! The bytes only have to be the same whenever the state is the same, and different whenever
//! it is not. So every value is written in a fixed width, and everything of variable length
//! is written after its length.
//!
//! The values can carry names. The names take no part in the hash. They are there for the
//! moment two machines differ: the comparison can then say "`cr3`", not only "the control
//! registers".

use crate::exit::StatePart;

/// Collects the fields of one piece of state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StateBytes {
    bytes: Vec<u8>,
    /// Where each named field starts in `bytes`, in order.
    fields: Vec<(usize, String)>,
}

impl StateBytes {
    /// Nothing yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Names the values that follow, up to the next name.
    #[must_use]
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.fields.push((self.bytes.len(), name.into()));
        self
    }

    /// One byte.
    #[must_use]
    pub fn u8(mut self, value: u8) -> Self {
        self.bytes.push(value);
        self
    }

    /// A flag.
    #[must_use]
    pub fn bool(self, value: bool) -> Self {
        self.u8(u8::from(value))
    }

    /// A 64-bit number.
    #[must_use]
    pub fn u64(mut self, value: u64) -> Self {
        self.bytes.extend_from_slice(&value.to_le_bytes());
        self
    }

    /// A number that may be absent. "Absent" and "zero" give different bytes.
    #[must_use]
    pub fn option(self, value: Option<u64>) -> Self {
        self.bool(value.is_some()).u64(value.unwrap_or(0))
    }

    /// A run of bytes of any length, written after its length.
    #[must_use]
    pub fn bytes(self, value: &[u8]) -> Self {
        self.u64(value.len() as u64).raw(value)
    }

    /// A run of bytes, as it is. Only for a run whose length is fixed, or was written before
    /// it: otherwise two different states could give the same bytes.
    #[must_use]
    pub fn raw(mut self, value: &[u8]) -> Self {
        self.bytes.extend_from_slice(value);
        self
    }

    /// The collected bytes, without the names.
    #[must_use]
    pub fn finish(self) -> Vec<u8> {
        self.bytes
    }

    /// The collected bytes as a piece of state called `name`.
    #[must_use]
    pub fn part(self, name: &'static str) -> StatePart {
        StatePart { name, bytes: self.bytes, fields: self.fields }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absent_and_zero_differ() {
        assert_ne!(
            StateBytes::new().option(None).finish(),
            StateBytes::new().option(Some(0)).finish()
        );
    }

    #[test]
    fn two_runs_of_bytes_do_not_blur_into_one() {
        let split_early = StateBytes::new().bytes(b"a").bytes(b"bc").finish();
        let split_late = StateBytes::new().bytes(b"ab").bytes(b"c").finish();
        assert_ne!(split_early, split_late);
    }

    #[test]
    fn names_change_no_byte() {
        let plain = StateBytes::new().u64(7).u8(1).bytes(b"xy");
        let named = StateBytes::new().name("a").u64(7).name("b").u8(1).name("c").bytes(b"xy");
        assert_eq!(plain.finish(), named.clone().finish());
        assert_eq!(named.part("piece").bytes, StateBytes::new().u64(7).u8(1).bytes(b"xy").finish());
    }

    #[test]
    fn a_piece_names_the_fields_that_differ() {
        let piece = |a: u64, b: u8, c: &[u8]| {
            StateBytes::new().name("a").u64(a).name("b").u8(b).name("c").bytes(c).part("piece")
        };
        let first = piece(1, 2, b"text");
        assert_eq!(first.differing_fields(&first), Vec::<String>::new());
        assert_eq!(first.differing_fields(&piece(1, 3, b"text")), ["b"]);
        assert_eq!(first.differing_fields(&piece(9, 2, b"tent")), ["a", "c"]);
        // A longer run of bytes: the field it is in differs, and nothing before it.
        assert_eq!(first.differing_fields(&piece(1, 2, b"text and more")), ["c"]);
    }

    #[test]
    fn bytes_before_the_first_name_have_no_field() {
        let piece = |a: u8, b: u8| StateBytes::new().u8(a).name("named").u8(b).part("piece");
        assert_eq!(piece(1, 2).differing_fields(&piece(9, 2)), ["the part with no name"]);
        // A piece with no names at all says nothing about where.
        let bare = |a: u8| StatePart::new("piece", vec![a]);
        assert_eq!(bare(1).differing_fields(&bare(2)), Vec::<String>::new());
    }
}
