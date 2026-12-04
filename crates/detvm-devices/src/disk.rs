//! A disk's content: an image that is never changed, and what a run wrote on top of it.
//!
//! A run must not change the file it started from, or the next run would start from another
//! disk. So writes go to blocks kept in memory, copied from the image the first time a
//! block is written ("copy on write"), and a read looks there first. At the end of a run
//! the whole content can be written out as a new image, or hashed.
//!
//! **A copy of a disk is cheap**, and that is what a snapshot of one is. The image is shared
//! by every copy, since nobody writes to it. A written block is shared too, until one of
//! the copies writes to it again: that copy then gets its own. So a copy costs one pass
//! over the list of written blocks, and no block's bytes.

use std::collections::BTreeMap;
use std::sync::Arc;

use detvm_core::StateBytes;
use detvm_core::twin::Hash;

/// The size of a sector: the unit a disk's size and a request's position are counted in.
pub const SECTOR: u64 = 512;
/// The size of one copied block.
const BLOCK: usize = 4096;

/// What a disk held before the run.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Base {
    /// Zeroes: a disk fresh from the factory.
    Blank,
    /// The bytes of an image file, shared by every copy of the disk.
    Image(Arc<[u8]>),
}

/// A disk: `len` bytes, of which a run changes some.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Disk {
    base: Base,
    len: u64,
    /// The blocks the run has written, by block number. A block is whole even when the
    /// disk ends inside it: the bytes past the end are never read.
    ///
    /// A block is shared with the copies of the disk made since it was last written.
    changed: BTreeMap<u64, Arc<[u8; BLOCK]>>,
    /// How many writes the run has made.
    writes: u64,
    /// A hash over every write so far: where it went and what it held, in order.
    history: Hash,
}

/// Why a disk could not be made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BadDisk {
    /// A disk of no size.
    Empty,
    /// The size is not a whole number of sectors.
    NotSectors(u64),
}

impl std::fmt::Display for BadDisk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => f.write_str("a disk needs a size"),
            Self::NotSectors(len) => {
                write!(f, "{len} bytes is not a whole number of sectors of {SECTOR} bytes")
            }
        }
    }
}

impl Disk {
    /// A disk of `len` bytes of zeroes.
    ///
    /// # Errors
    ///
    /// Fails when `len` is zero or not a whole number of sectors.
    pub fn blank(len: u64) -> Result<Self, BadDisk> {
        Self::new(Base::Blank, len)
    }

    /// A disk that starts as a copy of `image`.
    ///
    /// # Errors
    ///
    /// Fails when the image is empty or not a whole number of sectors long.
    pub fn from_image(image: Vec<u8>) -> Result<Self, BadDisk> {
        let len = image.len() as u64;
        Self::new(Base::Image(image.into()), len)
    }

    fn new(base: Base, len: u64) -> Result<Self, BadDisk> {
        if len == 0 {
            return Err(BadDisk::Empty);
        }
        if !len.is_multiple_of(SECTOR) {
            return Err(BadDisk::NotSectors(len));
        }
        Ok(Self { base, len, changed: BTreeMap::new(), writes: 0, history: [0; 32] })
    }

    /// The disk's size in bytes.
    #[must_use]
    pub fn len(&self) -> u64 {
        self.len
    }

    /// Whether the disk has no size. It never has: creation refuses that.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// How many writes the run has made.
    #[must_use]
    pub fn writes(&self) -> u64 {
        self.writes
    }

    /// How many bytes of the disk differ from where they were copied from, counted in
    /// whole blocks.
    #[must_use]
    pub fn changed_bytes(&self) -> u64 {
        (self.changed.len() * BLOCK) as u64
    }

    /// Whether `len` bytes at `offset` lie on the disk.
    fn holds(&self, offset: u64, len: usize) -> bool {
        offset.checked_add(len as u64).is_some_and(|end| end <= self.len)
    }

    /// Fills `block` with what the image holds at block `number`: its bytes, and zeroes
    /// past its end.
    fn base_block(&self, number: u64, block: &mut [u8; BLOCK]) {
        block.fill(0);
        if let Base::Image(image) = &self.base {
            let start = usize::try_from(number).ok().and_then(|n| n.checked_mul(BLOCK));
            if let Some(start) = start.filter(|start| *start < image.len()) {
                let end = (start + BLOCK).min(image.len());
                block[..end - start].copy_from_slice(&image[start..end]);
            }
        }
    }

    /// Copies the disk's content at `offset` into `buf`. Returns `false`, and copies
    /// nothing, when the range does not lie on the disk.
    #[must_use]
    pub fn read(&self, offset: u64, buf: &mut [u8]) -> bool {
        if !self.holds(offset, buf.len()) {
            return false;
        }
        let mut scratch = [0; BLOCK];
        let mut done = 0;
        while done < buf.len() {
            let at = offset + done as u64;
            let (number, inside) = (at / BLOCK as u64, (at % BLOCK as u64) as usize);
            let take = (BLOCK - inside).min(buf.len() - done);
            let block = match self.changed.get(&number) {
                Some(block) => block.as_ref(),
                None => {
                    self.base_block(number, &mut scratch);
                    &scratch
                }
            };
            buf[done..done + take].copy_from_slice(&block[inside..inside + take]);
            done += take;
        }
        true
    }

    /// Writes `bytes` to the disk at `offset`. Returns `false`, and writes nothing, when
    /// they do not fit on the disk.
    #[must_use]
    pub fn write(&mut self, offset: u64, bytes: &[u8]) -> bool {
        if !self.holds(offset, bytes.len()) {
            return false;
        }
        let mut done = 0;
        while done < bytes.len() {
            let at = offset + done as u64;
            let (number, inside) = (at / BLOCK as u64, (at % BLOCK as u64) as usize);
            let take = (BLOCK - inside).min(bytes.len() - done);
            if !self.changed.contains_key(&number) {
                let mut block = [0; BLOCK];
                self.base_block(number, &mut block);
                self.changed.insert(number, Arc::new(block));
            }
            if let Some(block) = self.changed.get_mut(&number) {
                // A block that a copy of the disk still holds is copied here, once.
                Arc::make_mut(block)[inside..inside + take]
                    .copy_from_slice(&bytes[done..done + take]);
            }
            done += take;
        }
        self.writes += 1;
        let mut hasher = blake3::Hasher::new();
        hasher.update(&self.history);
        hasher.update(&offset.to_le_bytes());
        hasher.update(&(bytes.len() as u64).to_le_bytes());
        hasher.update(bytes);
        self.history = *hasher.finalize().as_bytes();
        true
    }

    /// Calls `each` with the disk's whole content, piece by piece, in order.
    fn pieces(&self, mut each: impl FnMut(&[u8])) {
        let mut scratch = [0; BLOCK];
        let mut at = 0u64;
        while at < self.len {
            let take = (self.len - at).min(BLOCK as u64) as usize;
            let number = at / BLOCK as u64;
            match self.changed.get(&number) {
                Some(block) => each(&block[..take]),
                None => {
                    self.base_block(number, &mut scratch);
                    each(&scratch[..take]);
                }
            }
            at += take as u64;
        }
    }

    /// The disk's whole content: what an image file of it holds.
    #[must_use]
    pub fn image(&self) -> Vec<u8> {
        let mut image = Vec::with_capacity(usize::try_from(self.len).unwrap_or(0));
        self.pieces(|piece| image.extend_from_slice(piece));
        image
    }

    /// The BLAKE3 hash of the disk's whole content: the hash of its image file.
    #[must_use]
    pub fn hash(&self) -> Hash {
        let mut hasher = blake3::Hasher::new();
        self.pieces(|piece| {
            hasher.update(piece);
        });
        *hasher.finalize().as_bytes()
    }

    /// The disk's state for the state hash: its size, how many writes it has taken, and
    /// the hash over all of them. The content itself is hashed once, at the end of a run.
    pub fn state(&self, bytes: StateBytes) -> StateBytes {
        bytes
            .name("disk size")
            .u64(self.len)
            .name("writes to the disk")
            .u64(self.writes)
            .name("hash over every write")
            .raw(&self.history)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_copy_of_a_disk_is_its_own_disk_and_shares_what_neither_wrote() {
        let mut disk = Disk::from_image(vec![7; 3 * BLOCK]).expect("a whole number of sectors");
        assert!(disk.write(0, b"first"));
        assert!(disk.write(BLOCK as u64, b"second"));
        let copy = disk.clone();
        let shared = |a: &Disk, b: &Disk, number: u64| match (
            a.changed.get(&number),
            b.changed.get(&number),
        ) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            _ => false,
        };
        // No bytes were copied: the image and both blocks are the same memory.
        assert!(
            matches!((&disk.base, &copy.base), (Base::Image(a), Base::Image(b)) if Arc::ptr_eq(a, b))
        );
        assert!(shared(&disk, &copy, 0) && shared(&disk, &copy, 1));

        // The disk goes on. The copy does not notice.
        assert!(disk.write(2, b"XY"));
        assert!(disk.write(2 * BLOCK as u64, b"third"));
        assert!(!shared(&disk, &copy, 0) && shared(&disk, &copy, 1));
        let mut buf = [0; 5];
        assert!(copy.read(0, &mut buf));
        assert_eq!(&buf, b"first");
        assert!(disk.read(0, &mut buf));
        assert_eq!(&buf, b"fiXYt");
        assert!(copy.read(2 * BLOCK as u64, &mut buf));
        assert_eq!(buf, [7; 5]);
        assert_eq!((copy.writes(), disk.writes()), (2, 4));
        assert_ne!(copy.hash(), disk.hash());

        // Put back, the disk is the copy again, in content and in state.
        disk = copy.clone();
        assert_eq!(disk, copy);
        assert_eq!(disk.hash(), copy.hash());
    }

    /// An image whose every byte says where it is.
    fn numbered(len: usize) -> Vec<u8> {
        (0..len).map(|at| (at % 251) as u8).collect()
    }

    #[test]
    fn a_blank_disk_reads_zeroes_and_an_image_reads_itself() {
        let blank = Disk::blank(8192).expect("a whole number of sectors");
        let mut buf = [0xaa; 1024];
        assert!(blank.read(3000, &mut buf));
        assert_eq!(buf, [0; 1024]);

        let image = numbered(8192);
        let disk = Disk::from_image(image.clone()).expect("a whole number of sectors");
        assert_eq!(disk.len(), 8192);
        // A read that starts inside one block and ends inside the next.
        let mut buf = [0; 1000];
        assert!(disk.read(3700, &mut buf));
        assert_eq!(buf[..], image[3700..4700]);
        assert_eq!(disk.image(), image);
    }

    #[test]
    fn a_write_is_read_back_and_leaves_the_rest_of_its_block_alone() {
        let image = numbered(3 * 4096);
        let mut disk = Disk::from_image(image.clone()).expect("sound");
        assert!(disk.write(4000, &[0xee; 200]));

        let mut expected = image;
        expected[4000..4200].fill(0xee);
        assert_eq!(disk.image(), expected);
        // Two blocks were touched, so two are kept. The third is still the image's.
        assert_eq!(disk.changed_bytes(), 2 * 4096);
        assert_eq!(disk.writes(), 1);
    }

    #[test]
    fn a_disk_that_ends_inside_a_block_keeps_its_size() {
        // 4096 + 512 bytes: the second block is cut short.
        let mut disk = Disk::from_image(numbered(4608)).expect("nine sectors");
        assert!(disk.write(4096, &[7; 512]));
        assert_eq!(disk.image().len(), 4608);
        assert_eq!(disk.image()[4096..], [7; 512]);
        let mut last = [0; 512];
        assert!(disk.read(4096, &mut last));
        assert_eq!(last, [7; 512]);
    }

    #[test]
    fn nothing_is_read_or_written_past_the_end() {
        let mut disk = Disk::blank(1024).expect("two sectors");
        let mut buf = [0xaa; 16];
        assert!(!disk.read(1020, &mut buf));
        assert_eq!(buf, [0xaa; 16]);
        assert!(!disk.write(1020, &buf));
        assert!(!disk.write(u64::MAX, &buf));
        assert_eq!(disk.writes(), 0);
        assert!(disk.write(1008, &buf), "the last sixteen bytes are on the disk");
    }

    #[test]
    fn sizes_that_are_no_disk_are_refused() {
        assert_eq!(Disk::blank(0), Err(BadDisk::Empty));
        assert_eq!(Disk::blank(1000), Err(BadDisk::NotSectors(1000)));
        assert_eq!(Disk::from_image(Vec::new()), Err(BadDisk::Empty));
        assert_eq!(Disk::from_image(vec![0; 513]), Err(BadDisk::NotSectors(513)));
    }

    #[test]
    fn the_hash_is_the_hash_of_the_image_whatever_the_disk_started_as() {
        // The same content reached two ways: a blank disk written to, and an image.
        let mut written = Disk::blank(3 * 4096).expect("sound");
        assert!(written.write(5000, b"the same bytes"));
        let image = written.image();
        let loaded = Disk::from_image(image.clone()).expect("sound");
        assert_eq!(written.hash(), loaded.hash());
        assert_eq!(written.hash(), *blake3::hash(&image).as_bytes());
        assert_ne!(written.hash(), Disk::blank(3 * 4096).expect("sound").hash());
    }

    #[test]
    fn the_state_tells_two_orders_of_the_same_writes_apart() {
        let state = |disk: &Disk| disk.state(StateBytes::new()).finish();
        let mut one = Disk::blank(8192).expect("sound");
        let mut other = Disk::blank(8192).expect("sound");
        assert_eq!(state(&one), state(&other));

        assert!(one.write(0, b"a") && one.write(512, b"b"));
        assert!(other.write(512, b"b") && other.write(0, b"a"));
        // The disks hold the same bytes now, and got there another way.
        assert_eq!(one.hash(), other.hash());
        assert_ne!(state(&one), state(&other));
    }
}
