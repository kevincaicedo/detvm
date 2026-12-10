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
//!
//! **The disk has a cache that loses its content with the power** (milestone M9), as a
//! real drive has. A write is in the cache first. It can be read back at once, and it is
//! *durable*, sure to be there after a power cut, only when the disk has been told to
//! make it so and has said it did: a flush, which a kernel sends for `fsync`. The disk
//! keeps a list of the writes that are not durable yet, oldest first, each with what its
//! blocks held before it.
//!
//! **A power cut** ([`Disk::power_cut`]) goes through that list and gives each write its
//! fate: kept whole, lost whole, or, for the one write the disk was in the middle of,
//! torn after some of its sectors. Then the content is what the durable writes left, with
//! the kept ones on top in their order. That is all a disk's contract allows. A drive may
//! have written any of what it was not asked to make durable, in any order, and a write
//! of several sectors is not one step. It may not lose what it said was durable, and it
//! may not come back with anything that nobody ever wrote: the model does neither.
//!
//! The cache holds [`CACHE_BYTES`] at most. A write that does not fit pushes the oldest
//! ones out, which makes them durable: a real drive writes its cache out when it fills,
//! asked or not.

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;

use detvm_core::StateBytes;
use detvm_core::twin::Hash;

/// The size of a sector: the unit a disk's size and a request's position are counted in.
pub const SECTOR: u64 = 512;
/// The size of one copied block.
const BLOCK: usize = 4096;
/// The most bytes of writes a disk holds that it has not made durable.
pub const CACHE_BYTES: u64 = 8 << 20;

/// One copied block.
type Block = Arc<[u8; BLOCK]>;

/// A write that is in the disk's cache: taken, and not durable yet.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Cached {
    /// Its number among the disk's writes, counted from 0.
    number: u64,
    /// Where it went.
    offset: u64,
    /// What it held.
    bytes: Arc<[u8]>,
    /// What each block it touched held before it, by block number. `None` is a block the
    /// run had not written: the image's.
    before: Arc<[(u64, Option<Block>)]>,
}

/// A write that a power cut finds in the cache: what [`Disk::power_cut`] asks the fate of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unflushed {
    /// Its number among the disk's writes, counted from 0.
    pub number: u64,
    /// How many sectors it is long.
    pub sectors: u64,
}

/// What a power cut does to a write that was not durable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fate {
    /// It is on the disk, whole.
    Kept,
    /// Nothing of it is on the disk.
    Lost,
    /// Its first so many sectors are on the disk, and the rest is what was there before.
    /// As many sectors as the write has, or more, is the whole write.
    Torn {
        /// How many sectors made it.
        sectors: u64,
    },
}

/// What a power cut did to a disk.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Cut {
    /// How many writes were not durable.
    pub unflushed: u64,
    /// How many of them are on the disk whole.
    pub kept: u64,
    /// How many are not on the disk at all.
    pub lost: u64,
    /// The write that is on the disk in part, when there is one: its number, how many of
    /// its sectors made it, and how many it has.
    pub torn: Option<(u64, u64, u64)>,
}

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
    changed: BTreeMap<u64, Block>,
    /// How many writes the run has made.
    writes: u64,
    /// A hash over everything that decided the content so far, in order: every write,
    /// with where it went and what it held, every time writes were made durable, and
    /// every power cut with the fate of each write it found.
    history: Hash,
    /// The writes that are not durable yet, oldest first.
    cache: VecDeque<Cached>,
    /// How many bytes they are.
    cached_bytes: u64,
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
        Ok(Self {
            base,
            len,
            changed: BTreeMap::new(),
            writes: 0,
            history: [0; 32],
            cache: VecDeque::new(),
            cached_bytes: 0,
        })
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

    /// Puts `bytes` into the content at `offset`, which lies on the disk. Returns what
    /// each block it touched held before.
    fn put(&mut self, offset: u64, bytes: &[u8]) -> Vec<(u64, Option<Block>)> {
        let mut before = Vec::new();
        let mut done = 0;
        while done < bytes.len() {
            let at = offset + done as u64;
            let (number, inside) = (at / BLOCK as u64, (at % BLOCK as u64) as usize);
            let take = (BLOCK - inside).min(bytes.len() - done);
            before.push((number, self.changed.get(&number).cloned()));
            if !self.changed.contains_key(&number) {
                let mut block = [0; BLOCK];
                self.base_block(number, &mut block);
                self.changed.insert(number, Arc::new(block));
            }
            if let Some(block) = self.changed.get_mut(&number) {
                // A block that a copy of the disk still holds, or the cache's list of
                // what was there before, is copied here, once.
                Arc::make_mut(block)[inside..inside + take]
                    .copy_from_slice(&bytes[done..done + take]);
            }
            done += take;
        }
        before
    }

    /// Adds to the hash over the disk's history: a word for what happened, and numbers.
    fn note(&mut self, what: &str, numbers: &[u64], bytes: &[u8]) {
        let mut hasher = blake3::Hasher::new();
        hasher.update(&self.history);
        hasher.update(what.as_bytes());
        for number in numbers {
            hasher.update(&number.to_le_bytes());
        }
        hasher.update(bytes);
        self.history = *hasher.finalize().as_bytes();
    }

    /// Writes `bytes` to the disk at `offset`. Returns `false`, and writes nothing, when
    /// they do not fit on the disk.
    ///
    /// The write can be read back at once. It is in the disk's cache until it is made
    /// durable: see [`Disk::made_durable`] and the top of this module.
    #[must_use]
    pub fn write(&mut self, offset: u64, bytes: &[u8]) -> bool {
        if !self.holds(offset, bytes.len()) {
            return false;
        }
        let before = self.put(offset, bytes);
        self.cache.push_back(Cached {
            number: self.writes,
            offset,
            bytes: bytes.into(),
            before: before.into(),
        });
        self.cached_bytes += bytes.len() as u64;
        self.writes += 1;
        // The history is the same hash it was before the disk had a cache: a write, where
        // it went, how long it was, what it held.
        self.note("", &[offset, bytes.len() as u64], bytes);
        // A cache that is full writes its oldest content out, asked or not. The write
        // that was just taken stays in it, however large.
        while self.cached_bytes > CACHE_BYTES && self.cache.len() > 1 {
            if let Some(oldest) = self.cache.pop_front() {
                self.cached_bytes -= oldest.bytes.len() as u64;
            }
        }
        true
    }

    /// Where the disk's row of writes stands: the number the next write gets. A flush
    /// that is taken now is about the writes below this number.
    #[must_use]
    pub fn mark(&self) -> u64 {
        self.writes
    }

    /// Every write with a number below `mark` is durable from here on: a flush that was
    /// taken at that mark is done. See [`Disk::mark`].
    pub fn made_durable(&mut self, mark: u64) {
        while self.cache.front().is_some_and(|oldest| oldest.number < mark) {
            if let Some(oldest) = self.cache.pop_front() {
                self.cached_bytes -= oldest.bytes.len() as u64;
            }
        }
        self.note("durable", &[mark], &[]);
    }

    /// How many writes are not durable yet.
    #[must_use]
    pub fn unflushed(&self) -> usize {
        self.cache.len()
    }

    /// The power is gone: the cache with it. `fate` is asked once for every write that
    /// was not durable, oldest first, and the disk's content becomes what the durable
    /// writes left with the kept ones on top, in their order. See the top of this module.
    ///
    /// The disk's count of writes goes on from where it was.
    pub fn power_cut(&mut self, mut fate: impl FnMut(Unflushed) -> Fate) -> Cut {
        let cache = std::mem::take(&mut self.cache);
        self.cached_bytes = 0;
        let mut cut = Cut { unflushed: cache.len() as u64, ..Cut::default() };

        // The fates first, oldest write first, so that whoever decides them by a row of
        // numbers draws from it in a fixed order.
        let fates: Vec<Fate> = cache
            .iter()
            .map(|write| {
                let sectors = write.bytes.len() as u64 / SECTOR;
                match fate(Unflushed { number: write.number, sectors }) {
                    Fate::Torn { sectors: made } if made >= sectors => Fate::Kept,
                    Fate::Torn { sectors: 0 } => Fate::Lost,
                    other => other,
                }
            })
            .collect();

        // Back to what the durable writes left: every write in the cache undone, newest
        // first, each block to what it held before.
        for write in cache.iter().rev() {
            for (number, before) in write.before.iter().rev() {
                match before {
                    Some(block) => self.changed.insert(*number, Arc::clone(block)),
                    None => self.changed.remove(number),
                };
            }
        }
        // And what survived on top of that, oldest first.
        let mut noted = Vec::with_capacity(fates.len() * 3);
        for (write, fate) in cache.iter().zip(&fates) {
            let sectors = write.bytes.len() as u64 / SECTOR;
            let made = match *fate {
                Fate::Kept => sectors,
                Fate::Lost => 0,
                Fate::Torn { sectors: made } => made,
            };
            noted.extend([write.number, made, sectors]);
            match *fate {
                Fate::Kept => cut.kept += 1,
                Fate::Lost => cut.lost += 1,
                Fate::Torn { .. } => cut.torn = Some((write.number, made, sectors)),
            }
            if made > 0 {
                self.put(write.offset, &write.bytes[..(made * SECTOR) as usize]);
            }
        }
        self.note("power cut", &noted, &[]);
        cut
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

    /// The disk's state for the state hash: its size, how many writes it has taken, how
    /// many of them are not durable, and the hash over its history. The content follows
    /// from the image and that history: every write is in it, every flush, and every
    /// power cut with the fate of each write. The content itself is hashed once, at the
    /// end of a run.
    pub fn state(&self, bytes: StateBytes) -> StateBytes {
        bytes
            .name("disk size")
            .u64(self.len)
            .name("writes to the disk")
            .u64(self.writes)
            .name("hash over every write")
            .raw(&self.history)
            .name("writes not durable")
            .u64(self.cache.len() as u64)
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

    /// A disk of eight blocks whose every sector holds its own number, as a durable start.
    fn sectors() -> Disk {
        let image: Vec<u8> = (0..8 * BLOCK).map(|at| (at / SECTOR as usize) as u8).collect();
        Disk::from_image(image).expect("sound")
    }

    /// What sector `number` holds, when all of it is one byte.
    fn sector(disk: &Disk, number: u64) -> u8 {
        let mut buf = [0; SECTOR as usize];
        assert!(disk.read(number * SECTOR, &mut buf));
        assert!(buf.iter().all(|byte| *byte == buf[0]), "sector {number} is two things at once");
        buf[0]
    }

    #[test]
    fn what_was_made_durable_survives_a_power_cut_and_the_rest_meets_its_fate() {
        let mut disk = sectors();
        assert!(disk.write(0, &[0xa1; 512]));
        assert!(disk.write(512, &[0xa2; 512]));
        let mark = disk.mark();
        assert!(disk.write(1024, &[0xb1; 512]));
        assert!(disk.write(1536, &[0xb2; 512]));
        assert_eq!(disk.unflushed(), 4);
        // The flush was taken after two writes, and is done now.
        disk.made_durable(mark);
        assert_eq!(disk.unflushed(), 2);

        // Until the power goes, every write reads back.
        assert_eq!([0, 1, 2, 3].map(|number| sector(&disk, number)), [0xa1, 0xa2, 0xb1, 0xb2]);

        let mut asked = Vec::new();
        let cut = disk.power_cut(|write| {
            asked.push(write);
            if write.number == 2 { Fate::Lost } else { Fate::Kept }
        });
        // Only the two writes after the flush were anybody's to decide, oldest first.
        assert_eq!(
            asked,
            [Unflushed { number: 2, sectors: 1 }, Unflushed { number: 3, sectors: 1 }]
        );
        assert_eq!(cut, Cut { unflushed: 2, kept: 1, lost: 1, torn: None });
        // The lost write's sector holds what it held before, from the image.
        assert_eq!([0, 1, 2, 3].map(|number| sector(&disk, number)), [0xa1, 0xa2, 2, 0xb2]);
        assert_eq!((disk.unflushed(), disk.writes()), (0, 4));

        // A second cut finds nothing to decide.
        let cut = disk.power_cut(|_| panic!("nothing is in the cache"));
        assert_eq!(cut, Cut::default());
    }

    #[test]
    fn a_power_cut_that_loses_everything_gives_the_disk_as_the_last_flush_left_it() {
        let mut disk = sectors();
        assert!(disk.write(4096, &[0xc1; 4096]));
        disk.made_durable(disk.mark());
        let durable = disk.image();
        // Over what is durable, over the image, across blocks, and twice over one block.
        assert!(disk.write(4096, &[0xd1; 1024]));
        assert!(disk.write(0, &[0xd2; 512]));
        assert!(disk.write(3 * 4096 - 512, &[0xd3; 1024]));
        assert!(disk.write(4096, &[0xd4; 512]));
        assert_ne!(disk.image(), durable);
        let cut = disk.power_cut(|_| Fate::Lost);
        assert_eq!((cut.unflushed, cut.lost), (4, 4));
        assert_eq!(disk.image(), durable);
        // Blocks that only lost writes touched are the image's again, and not copies.
        assert_eq!(disk.changed_bytes(), BLOCK as u64);
    }

    #[test]
    fn kept_writes_lie_on_top_of_each_other_in_the_order_they_were_made() {
        // Two writes to one sector. Whichever survive, the later one wins.
        let outcome = |first: Fate, second: Fate| {
            let mut disk = sectors();
            assert!(disk.write(0, &[0xe1; 512]) && disk.write(0, &[0xe2; 512]));
            disk.power_cut(|write| if write.number == 0 { first } else { second });
            sector(&disk, 0)
        };
        assert_eq!(outcome(Fate::Kept, Fate::Kept), 0xe2);
        assert_eq!(outcome(Fate::Kept, Fate::Lost), 0xe1);
        assert_eq!(outcome(Fate::Lost, Fate::Kept), 0xe2);
        assert_eq!(outcome(Fate::Lost, Fate::Lost), 0);
    }

    /// Done-when 5 of milestone M9, at the disk: a torn write leaves a block partly
    /// written. Its first sectors are the new ones and the rest are what was there.
    #[test]
    fn a_torn_write_leaves_a_block_partly_written() {
        let mut disk = sectors();
        // One block of eight sectors, and a write that crosses into the next.
        assert!(disk.write(4096, &[0xf1; 4096 + 1024]));
        let cut = disk.power_cut(|_| Fate::Torn { sectors: 3 });
        assert_eq!(cut, Cut { unflushed: 1, kept: 0, lost: 0, torn: Some((0, 3, 10)) });
        let block: Vec<u8> = (8..18).map(|number| sector(&disk, number)).collect();
        assert_eq!(block, [0xf1, 0xf1, 0xf1, 11, 12, 13, 14, 15, 16, 17]);

        // Torn after all of it is the whole write, and torn after none of it is no write.
        for (made, fate) in [(10, Fate::Kept), (99, Fate::Kept), (0, Fate::Lost)] {
            let mut disk = sectors();
            assert!(disk.write(4096, &[0xf1; 4096 + 1024]));
            let cut = disk.power_cut(|_| Fate::Torn { sectors: made });
            assert_eq!(cut.torn, None, "torn after {made} sectors");
            assert_eq!(
                (cut.kept, cut.lost),
                (u64::from(fate == Fate::Kept), u64::from(fate == Fate::Lost))
            );
        }
    }

    /// What the model may never do: come back with something nobody wrote, or without
    /// something that was durable. Many disks, each with writes all over it, some made
    /// durable, and fates from a row of numbers.
    #[test]
    fn a_power_cut_invents_nothing_and_loses_nothing_that_was_durable() {
        use detvm_core::{Seed, Stream};
        for seed in 0..200 {
            let mut dice = Stream::new(Seed(seed), "a test of the disk's power cut");
            let mut disk = sectors();
            // For each sector: what it may hold after the cut. It starts as the image's.
            let mut may: Vec<Vec<u8>> = (0..64u8).map(|number| vec![number]).collect();
            let mut durable: Vec<u8> = (0..64).collect();
            let mut pending: Vec<(u64, u64, u8)> = Vec::new();
            for write in 0..40u8 {
                let first = dice.below(60);
                let sectors = 1 + dice.below(4);
                let byte = 0x80 | write;
                assert!(disk.write(first * SECTOR, &vec![byte; (sectors * SECTOR) as usize]));
                pending.push((first, sectors, byte));
                if dice.below(8) == 0 {
                    // A flush: everything so far is durable, and is all a sector may hold.
                    disk.made_durable(disk.mark());
                    for (first, sectors, byte) in pending.drain(..) {
                        for number in first..first + sectors {
                            durable[number as usize] = byte;
                        }
                    }
                    for (number, byte) in durable.iter().enumerate() {
                        may[number] = vec![*byte];
                    }
                }
            }
            for &(first, sectors, byte) in &pending {
                for number in first..first + sectors {
                    may[number as usize].push(byte);
                }
            }
            let unflushed = pending.len() as u64;
            let cut = disk.power_cut(|write| match dice.below(3) {
                0 => Fate::Lost,
                1 => Fate::Kept,
                _ => Fate::Torn { sectors: dice.below(write.sectors + 1) },
            });
            assert_eq!(cut.unflushed, unflushed, "seed {seed}");
            for number in 0..64u64 {
                let holds = sector(&disk, number);
                assert!(
                    may[number as usize].contains(&holds),
                    "seed {seed}: sector {number} holds {holds:#x}, which no write that could \
                     be there put there"
                );
            }
        }
    }

    #[test]
    fn a_full_cache_makes_its_oldest_writes_durable() {
        let mut disk = Disk::blank(64 << 20).expect("sound");
        let piece = vec![0x11; 1 << 20];
        for megabyte in 0..12u64 {
            assert!(disk.write(megabyte << 20, &piece));
        }
        // Eight of the twelve fit. The four oldest were pushed out, and are durable.
        assert_eq!(disk.unflushed(), (CACHE_BYTES >> 20) as usize);
        let cut = disk.power_cut(|_| Fate::Lost);
        assert_eq!(cut.lost, CACHE_BYTES >> 20);
        let mut byte = [0];
        for megabyte in 0..12u64 {
            assert!(disk.read(megabyte << 20, &mut byte));
            assert_eq!(byte[0], if megabyte < 4 { 0x11 } else { 0 }, "megabyte {megabyte}");
        }
        // One write larger than the cache is in it all the same, until the next one.
        let mut disk = Disk::blank(64 << 20).expect("sound");
        assert!(disk.write(0, &vec![0x22; (CACHE_BYTES + 4096) as usize]));
        assert_eq!(disk.unflushed(), 1);
        assert!(disk.write(32 << 20, &[0x33; 512]));
        assert_eq!(disk.unflushed(), 1);
    }

    #[test]
    fn a_copy_of_a_disk_has_a_cache_of_its_own() {
        let mut disk = sectors();
        assert!(disk.write(0, &[0x44; 512]));
        let mut copy = disk.clone();
        assert_eq!(copy.power_cut(|_| Fate::Lost).lost, 1);
        // The copy lost the write. The disk it was copied from still has it, cached.
        assert_eq!((sector(&copy, 0), sector(&disk, 0)), (0, 0x44));
        assert_eq!(disk.unflushed(), 1);
        assert_eq!(disk.power_cut(|_| Fate::Kept).kept, 1);
        assert_eq!(sector(&disk, 0), 0x44);
    }

    #[test]
    fn the_state_tells_a_flush_and_the_fates_of_a_power_cut() {
        let state = |disk: &Disk| disk.state(StateBytes::new()).finish();
        let written = || {
            let mut disk = sectors();
            assert!(disk.write(0, &[0x55; 512]) && disk.write(512, &[0x66; 1024]));
            disk
        };
        // A flush shows, though it changes no byte.
        let mut flushed = written();
        flushed.made_durable(flushed.mark());
        assert_eq!(flushed.hash(), written().hash());
        assert_ne!(state(&flushed), state(&written()));

        // So does each fate: two disks that kept other things are in other states, and
        // two that kept the same are in the same.
        let after = |first: Fate, second: Fate| {
            let mut disk = written();
            disk.power_cut(|write| if write.number == 0 { first } else { second });
            state(&disk)
        };
        let kept = after(Fate::Kept, Fate::Kept);
        assert_eq!(after(Fate::Kept, Fate::Kept), kept);
        assert_ne!(after(Fate::Kept, Fate::Lost), kept);
        assert_ne!(after(Fate::Kept, Fate::Torn { sectors: 1 }), kept);
        assert_ne!(after(Fate::Kept, Fate::Torn { sectors: 1 }), after(Fate::Kept, Fate::Lost));
        // A cut that kept everything is still not the disk that was never cut.
        assert_ne!(kept, state(&written()));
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
