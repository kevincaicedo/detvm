//! The seed: the one number all of a run's randomness comes from.
//!
//! A deterministic machine has no source of randomness of its own. Whatever looks random to
//! the guest is computed from a seed the user chose, so the same seed gives the same run and
//! another seed gives another run.
//!
//! Different consumers must not share bytes, or one would be able to predict another. Each
//! consumer names its purpose, and gets bytes that depend on both the seed and that name.

/// A run's seed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Seed(pub u64);

impl Seed {
    /// 32 bytes for one named purpose.
    ///
    /// The same seed and purpose always give the same bytes. The purpose should be a fixed
    /// sentence that no other consumer uses.
    ///
    /// The bytes come from BLAKE3's key-derivation mode: a hash of the seed, with the purpose
    /// mixed in such a way that two purposes can never give the same stream.
    #[must_use]
    pub fn bytes_for(self, purpose: &str) -> [u8; 32] {
        blake3::derive_key(purpose, &self.0.to_le_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_same_seed_and_purpose_give_the_same_bytes() {
        assert_eq!(Seed(7).bytes_for("a test"), Seed(7).bytes_for("a test"));
    }

    #[test]
    fn another_seed_or_another_purpose_gives_other_bytes() {
        let bytes = Seed(7).bytes_for("a test");
        assert_ne!(bytes, Seed(8).bytes_for("a test"));
        assert_ne!(bytes, Seed(7).bytes_for("another test"));
    }

    /// The derivation must never change: a seed written in a bug report has to give the same
    /// run next year. This pins it to a value computed once.
    #[test]
    fn the_derivation_is_pinned() {
        let bytes = Seed(0).bytes_for("detvm test vector");
        assert_eq!(hex(&bytes[..8]), PINNED);
    }

    const PINNED: &str = "183cf5a429f5f818";

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }
}
