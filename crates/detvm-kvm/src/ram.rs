//! Guest memory, the notes of which pages of it changed, and memory sealed in a file.
//!
//! Three things here serve snapshots (milestone M7).
//!
//! [`GuestRam`] is the memory itself: a piece of our own address space that KVM shows to
//! the guest. It is either fresh, all zeroes, or a private copy of a [`SealedMemory`].
//!
//! [`MemoryTracker`] knows which pages changed. Two parties write to a guest's memory, and
//! each is noted in its own way. What the guest writes, KVM notes: the memory is registered
//! for dirty logging. What the monitor writes, a device putting a disk's answer or a
//! network frame where the guest asked for it, KVM cannot see, so the memory notes it
//! itself. The tracker reads both lists and hands the pages on to everyone who needs them:
//! the hash of memory that is part of every state hash, the snapshot that copies what
//! changed, and experiment E5's count.
//!
//! [`SealedMemory`] is the memory of a snapshot written to a file that lives in memory and
//! that nobody can change any more. Every branch of the snapshot maps that one file
//! privately. The kernel then shares each page between all of them until one writes to it.

use std::cell::RefCell;
use std::fs::File;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::FileExt;
use std::ptr::{self, NonNull};
use std::rc::Rc;

use detvm_boot::{GuestMemory, OutOfRange};
use detvm_core::twin::Hash;
use detvm_core::{Memory, MemoryHash, PAGE, PageSet, PageTerm};

use crate::linux::{Error, ioctl_with, os_error};
use crate::sys;

/// Guest physical memory: a piece of our own address space that KVM shows to the guest.
///
/// The guest can change these bytes at any moment while it runs, so this type never hands out
/// a reference to them. Reads and writes copy.
#[derive(Debug)]
pub struct GuestRam {
    start: NonNull<u8>,
    len: usize,
    /// The pages the monitor itself has written to since the tracker last looked. KVM notes
    /// the pages the guest writes. It cannot see a write made from here, through our own
    /// mapping.
    written: RefCell<PageSet>,
}

/// How many pages of guest memory were written to between two looks: see
/// [`MemoryTracker::count`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DirtyPages {
    /// Pages the guest's own instructions wrote to.
    pub by_guest: u64,
    /// Pages the monitor wrote to: a device handing the guest data or an answer.
    pub by_monitor: u64,
    /// Pages written to by either. A snapshot has to copy this many.
    pub either: u64,
}

impl GuestRam {
    /// `len` bytes of zeroes.
    pub(crate) fn new(len: usize) -> Result<Self, Error> {
        if len == 0 || !len.is_multiple_of(PAGE) {
            return Err(Error::RamLen(len));
        }
        // SAFETY: an anonymous private mapping at an address the kernel chooses touches no
        // memory that exists already. The kernel hands the pages out zeroed, which is what
        // "fresh memory on every boot" needs.
        let start = unsafe {
            libc::mmap(
                ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE,
                -1,
                0,
            )
        };
        Self::mapped(start, len)
    }

    /// A private copy of `memory`: it reads as the sealed file, and a write to a page gives
    /// this mapping a page of its own. The file is never changed.
    pub(crate) fn copy_of(memory: &SealedMemory) -> Result<Self, Error> {
        // SAFETY: a private mapping of a file at an address the kernel chooses touches no
        // memory that exists already. The file is `memory.len` bytes long and sealed, so
        // it can neither shrink under the mapping nor change behind it. The mapping keeps
        // the file alive on its own.
        let start = unsafe {
            libc::mmap(
                ptr::null_mut(),
                memory.len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_NORESERVE,
                memory.file.as_raw_fd(),
                0,
            )
        };
        Self::mapped(start, memory.len)
    }

    fn mapped(start: *mut libc::c_void, len: usize) -> Result<Self, Error> {
        if start == libc::MAP_FAILED {
            return Err(os_error("mmap guest memory"));
        }
        let start = NonNull::new(start.cast::<u8>())
            .ok_or(Error::BadRunPage("mmap returned a null address for guest memory"))?;
        Ok(Self { start, len, written: RefCell::new(PageSet::new(len / PAGE)) })
    }

    /// Where the memory is in our own address space: what KVM is told.
    pub(crate) fn addr(&self) -> u64 {
        self.start.as_ptr() as u64
    }

    /// The size of guest memory in bytes.
    #[must_use]
    pub fn len(&self) -> usize {
        self.len
    }

    /// Whether guest memory is empty. It never is: creation refuses a size of zero.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The offset of `addr` in the mapping, when `len` bytes from there fit.
    fn offset(&self, addr: u64, len: usize) -> Result<usize, Error> {
        usize::try_from(addr)
            .ok()
            .filter(|start| start.checked_add(len).is_some_and(|end| end <= self.len))
            .ok_or(Error::OutOfRam { addr, len })
    }

    /// Copies `bytes` into the mapping at `offset`, which was checked.
    fn put(&self, offset: usize, bytes: &[u8]) {
        // SAFETY: `offset + bytes.len()` lies inside the mapping (checked by `offset`, by
        // every caller), and `bytes` cannot overlap it because no reference into the
        // mapping ever exists.
        unsafe {
            ptr::copy_nonoverlapping(bytes.as_ptr(), self.start.as_ptr().add(offset), bytes.len());
        }
    }

    /// Copies `bytes` into guest memory at guest physical address `addr`, and notes the
    /// pages as written.
    ///
    /// # Errors
    ///
    /// Fails when the bytes do not fit inside guest memory.
    pub fn write(&self, addr: u64, bytes: &[u8]) -> Result<(), Error> {
        let offset = self.offset(addr, bytes.len())?;
        self.put(offset, bytes);
        self.written.borrow_mut().insert_bytes(addr, bytes.len());
        Ok(())
    }

    /// Copies guest memory at guest physical address `addr` into `buf`.
    ///
    /// # Errors
    ///
    /// Fails when the range does not lie inside guest memory.
    pub fn read(&self, addr: u64, buf: &mut [u8]) -> Result<(), Error> {
        let offset = self.offset(addr, buf.len())?;
        // SAFETY: as in `put`, with the copy going the other way.
        unsafe {
            ptr::copy_nonoverlapping(self.start.as_ptr().add(offset), buf.as_mut_ptr(), buf.len());
        }
        Ok(())
    }

    /// Hands the pages of a range of guest memory back to the host. The guest's next access
    /// to one of them leaves the guest, the host finds a fresh page of zeroes for it, and
    /// the guest carries on. To the guest the range now reads as zeroes.
    ///
    /// Experiment E1 uses this to make the host take page faults for a guest on purpose.
    /// It is for fresh memory only. In a private copy of a sealed file a page handed back
    /// reads as the file again, not as zeroes.
    ///
    /// # Errors
    ///
    /// Fails when the range does not lie inside guest memory or does not start and end on a
    /// page, or when the kernel refuses.
    pub fn forget(&self, addr: u64, len: usize) -> Result<(), Error> {
        let offset = self.offset(addr, len)?;
        if !offset.is_multiple_of(PAGE) || !len.is_multiple_of(PAGE) {
            return Err(Error::OutOfRam { addr, len });
        }
        // SAFETY: the range lies inside our own mapping (checked by `offset`), and no
        // reference into the mapping ever exists, so no Rust value is changed behind its
        // owner's back. The guest sees its memory change, which is the point.
        let ret = unsafe {
            libc::madvise(self.start.as_ptr().add(offset).cast(), len, libc::MADV_DONTNEED)
        };
        if ret != 0 {
            return Err(os_error("madvise guest memory"));
        }
        // Their content changed, and it was the monitor that changed it.
        self.written.borrow_mut().insert_bytes(addr, len);
        Ok(())
    }

    /// The hash of all of guest memory, worked out from nothing: every page is read where
    /// it lies, and none is copied. See [`MemoryHash::of`].
    #[must_use]
    pub fn hash_from_nothing(&self) -> Hash {
        // SAFETY: the mapping is `len` bytes long and stays mapped for as long as `self`
        // lives. Nothing writes to it during this call: the guest's CPU and the devices
        // run on this thread, which is here, and this type cannot go to another.
        let memory = unsafe { std::slice::from_raw_parts(self.start.as_ptr(), self.len) };
        MemoryHash::of(memory)
    }

    /// A copy of all of guest memory.
    #[must_use]
    pub fn to_vec(&self) -> Vec<u8> {
        let mut copy = vec![0; self.len];
        // SAFETY: the mapping is `len` bytes long and `copy` is a separate allocation of the
        // same length.
        unsafe { ptr::copy_nonoverlapping(self.start.as_ptr(), copy.as_mut_ptr(), self.len) };
        copy
    }
}

/// What a device sees of guest memory: reads and writes that copy, and are refused whole
/// when they leave it.
impl Memory for GuestRam {
    fn read(&self, addr: u64, buf: &mut [u8]) -> bool {
        GuestRam::read(self, addr, buf).is_ok()
    }

    fn write(&self, addr: u64, bytes: &[u8]) -> bool {
        GuestRam::write(self, addr, bytes).is_ok()
    }
}

/// Loading writes through a shared reference, like every other write to guest memory.
impl GuestMemory for &GuestRam {
    fn size(&self) -> u64 {
        self.len as u64
    }

    fn write(&mut self, addr: u64, bytes: &[u8]) -> Result<(), OutOfRange> {
        GuestRam::write(self, addr, bytes).map_err(|_| OutOfRange { addr, len: bytes.len() as u64 })
    }
}

impl Drop for GuestRam {
    fn drop(&mut self) {
        // SAFETY: this is the mapping `new` or `copy_of` created, and nothing else refers
        // to it. The VM that used it is gone by now: see the field order of `Vm`,
        // `KvmVcpu` and `Tracked`.
        unsafe { libc::munmap(self.start.as_ptr().cast(), self.len) };
    }
}

/// The memory of a snapshot, in a file that lives in memory and can no longer be changed.
///
/// A branch of the snapshot is a VM whose memory is a private mapping of this file: see
/// [`crate::Vm::branch`]. Any number of branches map the same file, each on its own thread,
/// and the kernel gives a branch a page of its own only when it writes to that page. So a
/// branch costs the memory it changes, and starting one costs no copy at all.
///
/// The file is **sealed**: the kernel refuses every later attempt to write to it, to make
/// it longer or shorter, or to take the seal off. No branch can change what another reads,
/// by mistake or otherwise.
#[derive(Debug)]
pub struct SealedMemory {
    file: File,
    len: usize,
    /// The hash of the content, page by page: where a branch's own hash starts from.
    hash: MemoryHash,
    /// How many pages hold something other than zeroes.
    held: usize,
}

impl SealedMemory {
    /// Seals a memory of `len` bytes that holds `pages` and zeroes everywhere else.
    ///
    /// Each page comes with its number, its content, and what it adds to the hash of
    /// memory when that is known. A page whose part is not known is hashed here.
    ///
    /// # Errors
    ///
    /// Fails when `len` is not a whole number of pages, when a page lies outside it, or
    /// when the kernel refuses to make, fill or seal the file.
    pub fn new<'a>(
        len: usize,
        pages: impl IntoIterator<Item = (usize, &'a [u8; PAGE], Option<PageTerm>)>,
    ) -> Result<Self, Error> {
        if len == 0 || !len.is_multiple_of(PAGE) {
            return Err(Error::RamLen(len));
        }
        // SAFETY: the name is a string constant that ends in a zero byte, and the call
        // touches nothing else of ours.
        let raw = unsafe {
            libc::memfd_create(
                c"detvm snapshot memory".as_ptr(),
                libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING,
            )
        };
        if raw < 0 {
            return Err(os_error("memfd_create"));
        }
        // SAFETY: the kernel just returned this descriptor to us, and nothing else owns it.
        let file = File::from(unsafe { OwnedFd::from_raw_fd(raw) });
        file.set_len(len as u64).map_err(|source| Error::Os { call: "ftruncate", source })?;

        let mut hash = MemoryHash::new(len / PAGE);
        let mut held = 0;
        for (page, content, term) in pages {
            if page >= len / PAGE {
                return Err(Error::OutOfRam { addr: (page * PAGE) as u64, len: PAGE });
            }
            file.write_all_at(content, (page * PAGE) as u64)
                .map_err(|source| Error::Os { call: "pwrite to the sealed memory", source })?;
            hash.set(page, term.unwrap_or_else(|| PageTerm::of(page, content)));
            held += 1;
        }

        let seals =
            libc::F_SEAL_SEAL | libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_WRITE;
        // SAFETY: the call takes a number and changes only the file behind our descriptor.
        if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_ADD_SEALS, seals) } < 0 {
            return Err(os_error("fcntl(F_ADD_SEALS)"));
        }
        Ok(Self { file, len, hash, held })
    }

    /// The size of the memory in bytes.
    #[must_use]
    pub fn len(&self) -> usize {
        self.len
    }

    /// Whether the memory is empty. It never is: creation refuses a size of zero.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// How many pages were written into the file. The rest are holes: zeroes that take no
    /// memory.
    #[must_use]
    pub fn held_pages(&self) -> usize {
        self.held
    }

    /// The hash of the content, page by page: what [`MemoryTracker::hash`] gives for a
    /// memory that holds exactly this.
    #[must_use]
    pub fn hash(&self) -> Hash {
        self.hash.value()
    }

    /// Tries to write to the sealed file, and returns whether the kernel let it happen. For
    /// a test of the seal.
    #[must_use]
    pub fn accepts_a_write(&self) -> bool {
        self.file.write_all_at(&[0xff], 0).is_ok()
    }
}

/// What a [`MemoryTracker`] has in its notes.
#[derive(Debug)]
struct Notes {
    /// The hash of memory, as of the last time it was brought up to date.
    hash: MemoryHash,
    /// The pages that changed since then.
    to_hash: PageSet,
    /// The pages that changed since [`MemoryTracker::changed_pages`] last handed them out:
    /// those the guest wrote, and those the monitor wrote.
    changed: (PageSet, PageSet),
    /// The pages the guest and the monitor wrote since [`MemoryTracker::count`] last
    /// counted them.
    counted: (PageSet, PageSet),
    /// Room for KVM's list.
    from_kvm: Vec<u64>,
    /// How many pages have been hashed so far.
    hashed: u64,
}

#[derive(Debug)]
struct Tracked {
    // Field order is drop order: the VM's descriptor closes before the memory is unmapped.
    /// The VM's descriptor, a second time.
    vm: OwnedFd,
    ram: Rc<GuestRam>,
    notes: RefCell<Notes>,
}

/// The notes of which pages of a VM's memory changed, and the hash of memory kept up to
/// date with them. See the top of this module.
///
/// It is a handle: copies of it are the same notes. It can be asked while the CPU is lent
/// out to a run loop, as long as the guest is not running at that moment.
#[derive(Clone, Debug)]
pub struct MemoryTracker {
    inner: Rc<Tracked>,
}

impl MemoryTracker {
    /// Notes for the memory `ram` of the VM behind `vm`, which holds what `from` holds, or
    /// zeroes.
    pub(crate) fn new(vm: OwnedFd, ram: Rc<GuestRam>, from: Option<&SealedMemory>) -> Self {
        let pages = ram.len() / PAGE;
        let notes = Notes {
            hash: from.map_or_else(|| MemoryHash::new(pages), |memory| memory.hash.clone()),
            to_hash: PageSet::new(pages),
            changed: (PageSet::new(pages), PageSet::new(pages)),
            counted: (PageSet::new(pages), PageSet::new(pages)),
            // One bit per page of the slot, in whole 64-bit words: the size KVM writes.
            from_kvm: vec![0; pages.div_ceil(64)],
            hashed: 0,
        };
        Self { inner: Rc::new(Tracked { vm, ram, notes: RefCell::new(notes) }) }
    }

    /// How many pages the memory has.
    #[must_use]
    pub fn pages(&self) -> usize {
        self.inner.ram.len() / PAGE
    }

    /// Reads both lists, KVM's and the memory's own, starts both over, and adds what they
    /// held to every set in the notes.
    fn collect(&self, notes: &mut Notes) -> Result<(), Error> {
        let mut log = sys::kvm_dirty_log {
            slot: 0,
            padding: 0,
            dirty_bitmap: notes.from_kvm.as_mut_ptr() as u64,
        };
        ioctl_with(&self.inner.vm, "KVM_GET_DIRTY_LOG", sys::KVM_GET_DIRTY_LOG, &mut log)?;
        let by_monitor = self.inner.ram.written.borrow_mut().take();
        for by_guest in [&mut notes.counted.0, &mut notes.changed.0, &mut notes.to_hash] {
            by_guest.add_words(&notes.from_kvm);
        }
        for set in [&mut notes.counted.1, &mut notes.changed.1, &mut notes.to_hash] {
            set.add(&by_monitor);
        }
        Ok(())
    }

    /// How many pages were written to since the last call, or since the VM was made, and
    /// by whom. Experiment E5.
    ///
    /// # Errors
    ///
    /// Fails when KVM refuses to hand its list over.
    pub fn count(&self) -> Result<DirtyPages, Error> {
        let mut notes = self.inner.notes.borrow_mut();
        self.collect(&mut notes)?;
        let (by_guest, by_monitor) = (notes.counted.0.take(), notes.counted.1.take());
        let mut either = by_guest.clone();
        either.add(&by_monitor);
        Ok(DirtyPages {
            by_guest: by_guest.len() as u64,
            by_monitor: by_monitor.len() as u64,
            either: either.len() as u64,
        })
    }

    /// The hash of the guest's memory as it is now: see [`MemoryHash`]. Only the pages that
    /// changed since the last call are read.
    ///
    /// # Errors
    ///
    /// Fails when KVM refuses to hand its list over.
    pub fn hash(&self) -> Result<Hash, Error> {
        let mut notes = self.inner.notes.borrow_mut();
        self.collect(&mut notes)?;
        let mut content = [0; PAGE];
        for page in notes.to_hash.take().iter() {
            self.inner.ram.read((page * PAGE) as u64, &mut content)?;
            notes.hash.update(page, &content);
            notes.hashed += 1;
        }
        Ok(notes.hash.value())
    }

    /// How many pages have been hashed since the VM was made. For reports.
    #[must_use]
    pub fn pages_hashed(&self) -> u64 {
        self.inner.notes.borrow().hashed
    }

    /// Calls `each` with every page that changed since the last call, or since the VM was
    /// made: its number, its content now, and what it adds to the hash of memory when the
    /// hash is up to date for that page. Returns how many pages that was.
    ///
    /// This is what a snapshot copies.
    ///
    /// # Errors
    ///
    /// Fails when KVM refuses to hand its list over.
    pub fn changed_pages(
        &self,
        mut each: impl FnMut(usize, &[u8; PAGE], Option<PageTerm>),
    ) -> Result<usize, Error> {
        let mut notes = self.inner.notes.borrow_mut();
        self.collect(&mut notes)?;
        let mut changed = notes.changed.0.take();
        changed.add(&notes.changed.1.take());
        let mut content = [0; PAGE];
        let mut count = 0;
        for page in changed.iter() {
            self.inner.ram.read((page * PAGE) as u64, &mut content)?;
            let term = (!notes.to_hash.contains(page)).then(|| notes.hash.term(page));
            each(page, &content, term);
            count += 1;
        }
        Ok(count)
    }

    /// The pages that changed since [`MemoryTracker::changed_pages`] was last called, and
    /// starts that list over. For a restore, which asks what it has to write back.
    ///
    /// # Errors
    ///
    /// Fails when KVM refuses to hand its list over.
    pub fn take_changed(&self) -> Result<PageSet, Error> {
        let (mut changed, by_monitor) = self.take_changed_apart()?;
        changed.add(&by_monitor);
        Ok(changed)
    }

    /// [`MemoryTracker::take_changed`] as two lists: the pages the guest wrote, which is
    /// what KVM notes, and the pages the monitor wrote. A page can be on both.
    ///
    /// The second list is why there are two. A restore that went by KVM's list alone would
    /// leave the pages only a device wrote as they are: a planted leak does exactly that,
    /// to show that the check of a restore sees it.
    ///
    /// # Errors
    ///
    /// Fails when KVM refuses to hand its list over.
    pub fn take_changed_apart(&self) -> Result<(PageSet, PageSet), Error> {
        let mut notes = self.inner.notes.borrow_mut();
        self.collect(&mut notes)?;
        Ok((notes.changed.0.take(), notes.changed.1.take()))
    }

    /// Puts a page back as a snapshot held it: `content`, or zeroes for `None`, with what
    /// the page then adds to the hash of memory, when that was kept with it.
    ///
    /// The page is **not** noted as changed. After a restore the memory is the snapshot's,
    /// and the list of what changed since starts empty.
    ///
    /// # Errors
    ///
    /// Fails when the page lies outside the memory.
    pub fn put_back(
        &self,
        page: usize,
        content: Option<&[u8; PAGE]>,
        term: Option<PageTerm>,
    ) -> Result<(), Error> {
        let ram = &self.inner.ram;
        let offset = ram.offset((page * PAGE) as u64, PAGE)?;
        ram.put(offset, content.unwrap_or(&[0; PAGE]));
        let mut notes = self.inner.notes.borrow_mut();
        match (content, term) {
            (None, _) => notes.hash.set(page, PageTerm::ZERO),
            (Some(_), Some(term)) => notes.hash.set(page, term),
            (Some(_), None) => {
                notes.to_hash.insert(page);
                return Ok(());
            }
        }
        notes.to_hash.remove(page);
        Ok(())
    }
}
