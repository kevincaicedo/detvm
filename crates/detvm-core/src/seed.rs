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

/// The seeds of a run that is to go its own way from some point on: one for each thing a
/// run draws from. Two runs from the same point with the same four are the same run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Seeds {
    /// For what the guest takes for random: the entropy device's bytes, and the numbers
    /// its programs ask the monitor for.
    pub seed: Seed,
    /// For how long disk requests and frames take.
    pub timing: Seed,
    /// For the preemption points, in a run that has them.
    pub preempt: Seed,
    /// For the faults the monitor plants, in a run whose faults are drawn from a menu:
    /// see [`crate::faults::Menu`]. It does nothing in any other run.
    pub faults: Seed,
}

/// An endless row of numbers that a seed and a purpose decide: the same two always give the
/// same row.
///
/// The generator is xoshiro256**, started from [`Seed::bytes_for`]. It is small, fast, and
/// written out here, so that no update of a library can ever change a row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stream {
    state: [u64; 4],
}

impl Stream {
    /// The row for `seed` and `purpose`.
    #[must_use]
    pub fn new(seed: Seed, purpose: &str) -> Self {
        let bytes = seed.bytes_for(purpose);
        let mut state = [0u64; 4];
        for (word, chunk) in state.iter_mut().zip(bytes.chunks_exact(8)) {
            *word = u64::from_le_bytes(chunk.try_into().unwrap_or([0; 8]));
        }
        // The generator stays at zero for ever when it starts there. No hash gives that by
        // accident, and this line makes "never" hold without the "by accident".
        if state == [0; 4] {
            state[0] = 1;
        }
        Self { state }
    }

    /// The next number.
    pub fn next_u64(&mut self) -> u64 {
        let [s0, s1, s2, s3] = &mut self.state;
        let result = s1.wrapping_mul(5).rotate_left(7).wrapping_mul(9);
        let shifted = *s1 << 17;
        *s2 ^= *s0;
        *s3 ^= *s1;
        *s1 ^= *s2;
        *s0 ^= *s3;
        *s2 ^= shifted;
        *s3 = s3.rotate_left(45);
        result
    }

    /// The next number below `bound`, every one of them equally likely. Zero when `bound`
    /// is zero.
    pub fn below(&mut self, bound: u64) -> u64 {
        if bound == 0 {
            return 0;
        }
        // Numbers at the top of the range that would make the low remainders more likely
        // than the rest are thrown away.
        let limit = u64::MAX - u64::MAX % bound;
        loop {
            let number = self.next_u64();
            if number < limit {
                return number % bound;
            }
        }
    }

    /// Where the generator stands: what decides every number still to come.
    #[must_use]
    pub fn state(&self) -> [u64; 4] {
        self.state
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stream_is_decided_by_its_seed_and_purpose() {
        let mut one = Stream::new(Seed(7), "a test");
        let mut same = Stream::new(Seed(7), "a test");
        let mut other_seed = Stream::new(Seed(8), "a test");
        let mut other_purpose = Stream::new(Seed(7), "another test");
        let row: Vec<u64> = (0..8).map(|_| one.next_u64()).collect();
        assert_eq!(row, (0..8).map(|_| same.next_u64()).collect::<Vec<_>>());
        assert_ne!(row, (0..8).map(|_| other_seed.next_u64()).collect::<Vec<_>>());
        assert_ne!(row, (0..8).map(|_| other_purpose.next_u64()).collect::<Vec<_>>());
        assert_eq!(one.state(), same.state());
    }

    /// Like the derivation, the row must never change.
    #[test]
    fn the_stream_is_pinned() {
        let mut stream = Stream::new(Seed(0), "detvm test vector");
        let row: Vec<String> = (0..3).map(|_| format!("{:016x}", stream.next_u64())).collect();
        assert_eq!(row, PINNED_ROW);
    }

    const PINNED_ROW: [&str; 3] = ["b07b6fad5577c78b", "d8801c079aa0e774", "0af86781b31183d6"];

    /// The generator is the published one: from the state 1, 2, 3, 4 it gives the numbers
    /// its authors' own code gives.
    #[test]
    fn the_generator_is_xoshiro256_star_star() {
        let mut stream = Stream { state: [1, 2, 3, 4] };
        let row: Vec<u64> = (0..4).map(|_| stream.next_u64()).collect();
        assert_eq!(row, [11_520, 0, 1_509_978_240, 1_215_971_899_390_074_240]);
    }

    #[test]
    fn numbers_below_a_bound_stay_below_it_and_reach_all_of_it() {
        let mut stream = Stream::new(Seed(1), "a test");
        let mut seen = [0u32; 5];
        for _ in 0..5_000 {
            seen[stream.below(5) as usize] += 1;
        }
        // Each of the five about a thousand times.
        assert!(seen.iter().all(|count| (800..1_200).contains(count)), "{seen:?}");
        assert_eq!(stream.below(1), 0);
        assert_eq!(stream.below(0), 0);
    }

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
