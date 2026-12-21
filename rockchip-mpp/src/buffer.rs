//! DMA buffers and buffer groups.
//!
//! The hardware reads and writes image data in DMA buffers. MPP allocates
//! them from *buffer groups*, which cache freed buffers for reuse and can cap
//! the memory in use. Each buffer is a dmabuf, so you can pass its file
//! descriptor to DRM, V4L2, RGA, or a GPU API without copying.
//!
//! This module provides:
//!
//! - [`BufferGroup`]: a group to allocate from.
//!
//! - [`Buffer`]: a buffer you own exclusively and may write, such as an
//!   encoder input frame.
//!
//! - [`SharedBuffer`]: a reference-counted, read-only handle, such as the
//!   buffer behind a decoded frame.
//!
//! MPP reference-counts buffers internally. Dropping a group while buffers
//! from it are still alive is fine: MPP frees the group when the last buffer
//! is released.

use crate::error::{Error, Result, check};
use rockchip_mpp_sys as sys;
use std::os::fd::{AsFd, BorrowedFd, RawFd};
use std::ptr::{self, NonNull};
use std::sync::Mutex;

/// The caller name MPP records in its debug logs.
const CALLER: *const core::ffi::c_char = c"rockchip-mpp".as_ptr();

/// MPP maps buffers into memory lazily, without synchronization, so calls
/// that might map a buffer from more than one thread must hold this lock.
static MAP_LOCK: Mutex<()> = Mutex::new(());

/// The kernel allocator a [`BufferGroup`] prefers.
///
/// Every buffer is a [dma-buf], whichever allocator provides it. Each
/// variant sets the order in which MPP tries the allocators, but MPP puts
/// [DMA-BUF heaps] first for all of them. So whenever the kernel provides
/// DMA-BUF heaps (`/dev/dma_heap`), all three variants allocate from them,
/// choosing a heap according to the group's [`BufferFlags`]. The variants
/// differ only on kernels without DMA-BUF heaps.
///
/// [dma-buf]: https://docs.kernel.org/driver-api/dma-buf.html
/// [DMA-BUF heaps]: https://docs.kernel.org/userspace-api/dma-buf-heaps.html
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum BufferType {
    /// Try DMA-BUF heaps, then ION, then DRM.
    ///
    /// This is MPP's `MPP_BUFFER_TYPE_ION`. [ION] was Android's buffer
    /// allocator before DMA-BUF heaps replaced it; mainline Linux removed it
    /// in version 5.11, but some older vendor kernels still provide it.
    ///
    /// [ION]: https://lwn.net/Articles/480055/
    #[default]
    Auto,
    /// Try DMA-BUF heaps, then DRM, then ION.
    ///
    /// The DRM allocator creates [dumb buffers] on `/dev/dri/renderD128` or
    /// `/dev/dri/card0`, and exports them as dma-bufs with [PRIME].
    ///
    /// [dumb buffers]: https://docs.kernel.org/gpu/drm-kms.html#dumb-buffer-objects
    /// [PRIME]: https://docs.kernel.org/gpu/drm-mm.html#prime-buffer-sharing
    Drm,
    /// Try [DMA-BUF heaps], then DRM, then ION.
    ///
    /// [DMA-BUF heaps]: https://docs.kernel.org/userspace-api/dma-buf-heaps.html
    DmaHeap,
}

impl BufferType {
    fn to_raw(self) -> sys::MppBufferType {
        match self {
            BufferType::Auto => sys::MPP_BUFFER_TYPE_ION,
            BufferType::Drm => sys::MPP_BUFFER_TYPE_DRM,
            BufferType::DmaHeap => sys::MPP_BUFFER_TYPE_DMA_HEAP,
        }
    }
}

/// Allocation flags for a [`BufferGroup`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub struct BufferFlags(u32);

impl BufferFlags {
    /// No flags: uncached, possibly scattered memory behind the IOMMU.
    pub const NONE: BufferFlags = BufferFlags(0);
    /// Physically contiguous memory.
    pub const CONTIGUOUS: BufferFlags = BufferFlags(sys::MPP_BUFFER_FLAGS_CONTIG);
    /// CPU-cached memory. CPU access is much faster, and this crate's
    /// mapping guards perform the cache maintenance the hardware needs.
    pub const CACHABLE: BufferFlags = BufferFlags(sys::MPP_BUFFER_FLAGS_CACHABLE);
    /// Write-combined memory.
    pub const WRITE_COMBINE: BufferFlags = BufferFlags(sys::MPP_BUFFER_FLAGS_WC);
    /// Memory addressable with 32 bits, for older hardware blocks.
    pub const DMA32: BufferFlags = BufferFlags(sys::MPP_BUFFER_FLAGS_DMA32);

    /// Return the raw flag bits.
    pub const fn bits(self) -> u32 {
        self.0
    }
}

impl std::ops::BitOr for BufferFlags {
    type Output = BufferFlags;
    fn bitor(self, rhs: BufferFlags) -> BufferFlags {
        BufferFlags(self.0 | rhs.0)
    }
}

/// A group of DMA buffers, allocated and recycled together.
///
/// Freed buffers go back to their group, and later allocations of a size
/// that fits reuse them. [`set_limit`](BufferGroup::set_limit) caps the
/// number of buffers a group holds. Dropping
/// the group frees its idle buffers; buffers still in use stay valid.
#[derive(Debug)]
pub struct BufferGroup {
    raw: sys::MppBufferGroup,
}

// SAFETY: MPP's buffer service serializes access to groups with a mutex.
unsafe impl Send for BufferGroup {}
unsafe impl Sync for BufferGroup {}

impl BufferGroup {
    /// Create a buffer group that allocates from `ty` with `flags`.
    pub fn new(ty: BufferType, flags: BufferFlags) -> Result<Self> {
        let mut raw = ptr::null_mut();
        // SAFETY: `raw` is a valid out-pointer, and the tag and caller are
        // NUL-terminated strings with static lifetime.
        let ret = unsafe {
            sys::mpp_buffer_group_get(
                &mut raw,
                ty.to_raw() | flags.0,
                sys::MPP_BUFFER_INTERNAL,
                CALLER,
                CALLER,
            )
        };
        check(ret, "mpp_buffer_group_get")?;
        if raw.is_null() {
            return Err(Error::mpp(sys::MPP_ERR_NULL_PTR, "mpp_buffer_group_get"));
        }
        Ok(BufferGroup { raw })
    }

    /// Create a group of cached buffers from the default allocator.
    ///
    /// This is usually the right choice for buffers the CPU fills, such as
    /// encoder input.
    pub fn new_cached() -> Result<Self> {
        Self::new(BufferType::Auto, BufferFlags::CACHABLE)
    }

    /// Allocate a buffer of at least `size` bytes.
    ///
    /// When a buffer's last reference is dropped, its group keeps it for
    /// reuse rather than freeing it. This method returns the first such
    /// buffer at least `size` bytes long, so the buffer may be larger than
    /// requested; check [`Buffer::size`]. A reused buffer keeps its previous
    /// contents: nothing clears it. While searching, the group frees any
    /// unused buffers too small for the request, so a group that alternates
    /// between sizes reuses little.
    ///
    /// If the group has a limit and is full, this fails.
    pub fn alloc(&self, size: usize) -> Result<Buffer> {
        if size == 0 {
            return Err(Error::InvalidArgument("zero-sized buffer"));
        }
        let mut raw = ptr::null_mut();
        // SAFETY: `self.raw` is a live group; `raw` is a valid out-pointer.
        let ret = unsafe { sys::mpp_buffer_get_with_tag(self.raw, &mut raw, size, CALLER, CALLER) };
        check(ret, "mpp_buffer_get")?;
        if raw.is_null() {
            return Err(Error::mpp(sys::MPP_ERR_MALLOC, "mpp_buffer_get"));
        }
        // SAFETY: `raw` is a new buffer, and we hold its only reference.
        Ok(unsafe { Buffer::from_raw(raw) })
    }

    /// Limit the group to `count` buffers of `size` bytes each.
    ///
    /// Once the group holds `count` buffers, [`alloc`](BufferGroup::alloc)
    /// fails until one is released. A `count` of zero removes the limit.
    ///
    /// This takes `&mut self` because MPP updates the limit without
    /// locking, so it must not race with allocation.
    pub fn set_limit(&mut self, size: usize, count: u32) -> Result<()> {
        let count = i32::try_from(count).map_err(|_| Error::InvalidArgument("buffer count"))?;
        // SAFETY: `self.raw` is a live group.
        let ret = unsafe { sys::mpp_buffer_group_limit_config(self.raw, size, count) };
        check(ret, "mpp_buffer_group_limit_config")
    }

    /// Return the total size in bytes of all buffers the group has allocated.
    pub fn usage(&self) -> usize {
        // SAFETY: `self.raw` is a live group.
        unsafe { sys::mpp_buffer_group_usage(self.raw) }
    }

    /// Return the number of idle buffers the group holds for reuse.
    pub fn unused(&self) -> usize {
        // SAFETY: `self.raw` is a live group.
        let n = unsafe { sys::mpp_buffer_group_unused(self.raw) };
        n.max(0) as usize
    }

    /// Free the group's idle buffers, and mark buffers in use to be freed,
    /// rather than reused, when they are released.
    pub fn clear(&self) -> Result<()> {
        // SAFETY: `self.raw` is a live group.
        check(
            unsafe { sys::mpp_buffer_group_clear(self.raw) },
            "mpp_buffer_group_clear",
        )
    }

    /// Return the raw `MppBufferGroup`.
    ///
    /// The group remains owned by `self`.
    pub fn as_raw(&self) -> sys::MppBufferGroup {
        self.raw
    }
}

impl Drop for BufferGroup {
    fn drop(&mut self) {
        // SAFETY: we own the group. MPP keeps it alive internally while
        // buffers allocated from it are still referenced.
        unsafe {
            sys::mpp_buffer_group_put(self.raw);
        }
    }
}

/// Operations shared by [`Buffer`] and [`SharedBuffer`].
///
/// # Safety
///
/// Callers must own a reference to the buffer.
pub(crate) unsafe fn raw_size(raw: sys::MppBuffer) -> usize {
    unsafe { sys::mpp_buffer_get_size_with_caller(raw, CALLER) }
}

unsafe fn raw_fd(raw: sys::MppBuffer) -> RawFd {
    unsafe { sys::mpp_buffer_get_fd_with_caller(raw, CALLER) }
}

/// Return `raw`'s contents as mapped into CPU memory, mapping the buffer
/// if necessary.
///
/// MPP keeps the mapping until the buffer is freed.
///
/// # Safety
///
/// Callers must own a reference to the buffer.
pub(crate) unsafe fn raw_bytes(raw: sys::MppBuffer) -> Result<NonNull<[u8]>> {
    let ptr = {
        let _guard = MAP_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        unsafe { sys::mpp_buffer_get_ptr_with_caller(raw, CALLER) }
    };
    let ptr =
        NonNull::new(ptr.cast()).ok_or(Error::mpp(sys::MPP_ERR_NULL_PTR, "mpp_buffer_get_ptr"))?;
    Ok(NonNull::slice_from_raw_parts(ptr, unsafe { raw_size(raw) }))
}

/// Return a borrowed file descriptor for `raw`, valid for `'a`.
///
/// # Safety
///
/// Callers must own a reference to the buffer for `'a`.
pub(crate) unsafe fn raw_borrowed_fd<'a>(raw: sys::MppBuffer) -> BorrowedFd<'a> {
    let fd = unsafe { raw_fd(raw) };
    // Every buffer this crate can obtain comes from a dmabuf allocator, so
    // a negative descriptor would be a bug in MPP or in this crate. (MPP's
    // malloc-based allocator can't allocate, and this crate never imports.)
    assert!(fd >= 0, "MPP buffer has no file descriptor");
    // SAFETY: MPP keeps the descriptor open as long as the buffer exists, and
    // the caller promises a reference for `'a`.
    unsafe { BorrowedFd::borrow_raw(fd) }
}

/// A DMA buffer owned exclusively by this handle.
///
/// Because no one else holds a reference, you can write to it with
/// [`map_mut`](Buffer::map_mut). Pass it to
/// [`Encoder::encode`](crate::Encoder::encode) to encode its contents, or
/// convert it into a [`SharedBuffer`] to share it.
///
/// `Buffer` implements [`AsFd`], providing the buffer's dmabuf file
/// descriptor, so you can pass a `&Buffer` to APIs that import dmabufs. The
/// descriptor stays open as long as the buffer exists; use
/// [`BorrowedFd::try_clone_to_owned`] to keep it longer.
#[derive(Debug)]
pub struct Buffer {
    raw: sys::MppBuffer,
}

// SAFETY: MPP's buffer reference counts are protected by a mutex, and access
// to the contents follows Rust's borrowing rules through `&`/`&mut self`.
unsafe impl Send for Buffer {}
unsafe impl Sync for Buffer {}

impl Buffer {
    /// Take ownership of a raw `MppBuffer` reference.
    ///
    /// # Safety
    ///
    /// `raw` must be a valid buffer, and the caller must transfer one
    /// reference to it. Nothing else, in Rust or in MPP, may access the
    /// buffer's contents while the returned `Buffer` exists, except through
    /// the `Buffer`.
    pub unsafe fn from_raw(raw: sys::MppBuffer) -> Self {
        Buffer { raw }
    }

    /// Return the raw `MppBuffer`. The reference remains owned by `self`.
    pub fn as_raw(&self) -> sys::MppBuffer {
        self.raw
    }

    /// Return the buffer's capacity in bytes.
    ///
    /// To access the buffer's contents, use [`map`](Self::map).
    pub fn size(&self) -> usize {
        // SAFETY: we own a reference.
        unsafe { raw_size(self.raw) }
    }

    /// Map the buffer for reading.
    ///
    /// Fails if MPP can't map the buffer, or the kernel can't prepare the
    /// CPU cache for reading it.
    pub fn map(&self) -> Result<BufferMap<'_>> {
        // SAFETY: we own a reference, and `&self` excludes writers.
        unsafe { BufferMap::new(self.raw) }
    }

    /// Map the buffer for reading and writing.
    ///
    /// For cached buffers, the returned guard writes the CPU cache back to
    /// memory when dropped, so the hardware sees what you wrote.
    ///
    /// Fails if MPP can't map the buffer, or the kernel can't prepare the
    /// CPU cache for access.
    pub fn map_mut(&mut self) -> Result<BufferMapMut<'_>> {
        // SAFETY: we own a reference, so the mapping lasts as long as `self`,
        // and `&mut self` gives us exclusive access to the bytes for the
        // lifetime of the returned guard.
        unsafe {
            let mut bytes = raw_bytes(self.raw)?;
            check(
                sys::mpp_buffer_sync_begin_f(self.raw, 0, CALLER),
                "mpp_buffer_sync_begin",
            )?;
            Ok(BufferMapMut {
                raw: self.raw,
                data: bytes.as_mut(),
            })
        }
    }

    /// Copy `data` into the buffer at `offset`.
    pub fn write(&mut self, offset: usize, data: &[u8]) -> Result<()> {
        let mut map = self.map_mut()?;
        let end = offset
            .checked_add(data.len())
            .filter(|&end| end <= map.len())
            .ok_or(Error::BufferTooSmall {
                required: offset.saturating_add(data.len()),
                actual: map.len(),
            })?;
        map[offset..end].copy_from_slice(data);
        Ok(())
    }

    /// Give up exclusive access, returning a shareable read-only handle.
    pub fn into_shared(self) -> SharedBuffer {
        let raw = self.raw;
        std::mem::forget(self);
        SharedBuffer { raw }
    }
}

impl AsFd for Buffer {
    fn as_fd(&self) -> BorrowedFd<'_> {
        // SAFETY: we own a reference for the lifetime of `&self`.
        unsafe { raw_borrowed_fd(self.raw) }
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        // SAFETY: we own one reference.
        unsafe {
            sys::mpp_buffer_put_with_caller(self.raw, CALLER);
        }
    }
}

/// A shared, read-only, reference-counted handle to a DMA buffer.
///
/// Cloning a `SharedBuffer` adds a reference to the same buffer. The buffer
/// returns to its group when the last reference, held by Rust or by MPP, is
/// released.
///
/// Like [`Buffer`], `SharedBuffer` implements [`AsFd`].
#[derive(Debug)]
pub struct SharedBuffer {
    raw: sys::MppBuffer,
}

// SAFETY: as for `Buffer`; `SharedBuffer` only permits reading.
unsafe impl Send for SharedBuffer {}
unsafe impl Sync for SharedBuffer {}

impl SharedBuffer {
    /// Add a reference to a raw buffer and return a handle owning it.
    ///
    /// # Safety
    ///
    /// `raw` must be a valid buffer whose contents no one writes while any
    /// `SharedBuffer` for it exists.
    pub unsafe fn from_raw_borrowed(raw: sys::MppBuffer) -> Self {
        unsafe {
            sys::mpp_buffer_inc_ref_with_caller(raw, CALLER);
        }
        SharedBuffer { raw }
    }

    /// Return the raw `MppBuffer`. The reference remains owned by `self`.
    pub fn as_raw(&self) -> sys::MppBuffer {
        self.raw
    }

    /// Return the buffer's capacity in bytes.
    ///
    /// To access the buffer's contents, use [`map`](Self::map).
    pub fn size(&self) -> usize {
        // SAFETY: we own a reference.
        unsafe { raw_size(self.raw) }
    }

    /// Map the buffer for reading.
    ///
    /// Fails if MPP can't map the buffer, or the kernel can't prepare the
    /// CPU cache for reading it.
    pub fn map(&self) -> Result<BufferMap<'_>> {
        // SAFETY: we own a reference, and shared buffers are never written.
        unsafe { BufferMap::new(self.raw) }
    }
}

impl Clone for SharedBuffer {
    fn clone(&self) -> Self {
        // SAFETY: we own a reference, so the buffer is alive.
        unsafe { SharedBuffer::from_raw_borrowed(self.raw) }
    }
}

impl AsFd for SharedBuffer {
    fn as_fd(&self) -> BorrowedFd<'_> {
        // SAFETY: we own a reference for the lifetime of `&self`.
        unsafe { raw_borrowed_fd(self.raw) }
    }
}

impl Drop for SharedBuffer {
    fn drop(&mut self) {
        // SAFETY: we own one reference.
        unsafe {
            sys::mpp_buffer_put_with_caller(self.raw, CALLER);
        }
    }
}

/// A read-only CPU mapping of a buffer. Dereferences to `[u8]`.
pub struct BufferMap<'a> {
    raw: sys::MppBuffer,
    data: &'a [u8],
}

impl<'a> BufferMap<'a> {
    /// # Safety
    ///
    /// The caller must hold a reference to `raw` for `'a`, during which no
    /// one writes the buffer.
    unsafe fn new(raw: sys::MppBuffer) -> Result<Self> {
        unsafe {
            let bytes = raw_bytes(raw)?;
            check(
                sys::mpp_buffer_sync_begin_f(raw, 1, CALLER),
                "mpp_buffer_sync_begin",
            )?;
            Ok(BufferMap {
                raw,
                data: bytes.as_ref(),
            })
        }
    }
}

impl std::ops::Deref for BufferMap<'_> {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        self.data
    }
}

impl Drop for BufferMap<'_> {
    fn drop(&mut self) {
        // SAFETY: the buffer outlives the mapping.
        let ret = unsafe { sys::mpp_buffer_sync_end_f(self.raw, 1, CALLER) };
        // Ending CPU access doesn't wait for anything, so it fails only if
        // the buffer is invalid, which would be a bug. MPP logs the error.
        debug_assert!(ret >= 0, "mpp_buffer_sync_end failed: {ret}");
    }
}

/// A writable CPU mapping of a [`Buffer`]. Dereferences to `[u8]`.
///
/// For cached buffers, dropping the mapping writes the CPU cache back to
/// memory, so the hardware sees what you wrote.
pub struct BufferMapMut<'a> {
    raw: sys::MppBuffer,
    data: &'a mut [u8],
}

impl std::ops::Deref for BufferMapMut<'_> {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        self.data
    }
}

impl std::ops::DerefMut for BufferMapMut<'_> {
    fn deref_mut(&mut self) -> &mut [u8] {
        self.data
    }
}

impl Drop for BufferMapMut<'_> {
    fn drop(&mut self) {
        // SAFETY: the buffer outlives the mapping.
        let ret = unsafe { sys::mpp_buffer_sync_end_f(self.raw, 0, CALLER) };
        // As for `BufferMap`, failure here would be a bug.
        debug_assert!(ret >= 0, "mpp_buffer_sync_end failed: {ret}");
    }
}

/// Return the total bytes of buffer memory MPP has allocated in this process.
pub fn total_allocated() -> usize {
    // SAFETY: no preconditions.
    unsafe { sys::mpp_buffer_total_now() as usize }
}
