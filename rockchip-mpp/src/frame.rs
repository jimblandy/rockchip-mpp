//! Decoded frames.

use crate::buffer::{SharedBuffer, raw_borrowed_fd, raw_bytes};
use crate::error::Result;
use crate::types::{
    ChromaLocation, ColorInfo, ColorPrimaries, ColorRange, ColorSpace, ColorTransfer, PixelFormat,
    PlaneGeometry, PlaneLayout, Rational,
};
use rockchip_mpp_sys as sys;
use std::fmt;
use std::os::fd::BorrowedFd;

/// A picture produced by a [`Decoder`](crate::Decoder).
///
/// The frame holds a reference to its DMA buffer, so the decoder won't reuse
/// the buffer until the frame is dropped. If you hold too many frames, a
/// decoder with a buffer limit stalls waiting for one to come back.
///
/// The pixel data is read-only. Read it with [`data`](DecodedFrame::data) or
/// [`plane`](DecodedFrame::plane); pass it to other hardware with
/// [`buffer_fd`](DecodedFrame::buffer_fd); or hand it straight to an
/// [`Encoder`](crate::Encoder) to transcode without copying.
pub struct DecodedFrame {
    raw: sys::MppFrame,
    /// Keeps the decoder's MPP context alive while this frame exists.
    /// Releasing a frame buffer can call back into the decoder that
    /// allocated it (`mpp_notify_by_buffer_group`), and MPP clears that
    /// callback without a lock when the context is destroyed, so a frame
    /// dropped on another thread during destruction could call into a freed
    /// context. Dropping the field after the frame avoids that.
    _owner: Option<std::sync::Arc<dyn Send + Sync>>,
}

// SAFETY: we own the `MppFrame`, and only read it through `&self`. The
// buffer's reference count is protected by MPP's buffer service lock.
unsafe impl Send for DecodedFrame {}
unsafe impl Sync for DecodedFrame {}

/// Picture dimensions and memory layout, as reported when a stream starts or
/// its format changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FrameInfo {
    /// Visible width in pixels.
    pub width: u32,
    /// Visible height in pixels.
    pub height: u32,
    /// Bytes from one row of the first plane to the next.
    pub hor_stride: u32,
    /// Rows in the first plane, including padding.
    pub ver_stride: u32,
    /// Pixel format.
    pub format: PixelFormat,
    /// Bytes needed for one frame buffer.
    pub buf_size: usize,
}

impl FrameInfo {
    /// # Safety
    ///
    /// `raw` must be a valid `MppFrame`.
    pub(crate) unsafe fn from_raw(raw: sys::MppFrame) -> Self {
        unsafe {
            FrameInfo {
                width: sys::mpp_frame_get_width(raw),
                height: sys::mpp_frame_get_height(raw),
                hor_stride: sys::mpp_frame_get_hor_stride(raw),
                ver_stride: sys::mpp_frame_get_ver_stride(raw),
                format: PixelFormat(sys::mpp_frame_get_fmt(raw)),
                buf_size: sys::mpp_frame_get_buf_size(raw),
            }
        }
    }
}

/// One plane of a [`DecodedFrame`].
#[derive(Clone, Copy)]
pub struct Plane<'a> {
    /// The plane's bytes, `stride * rows` long, including padding.
    pub data: &'a [u8],
    /// Bytes from the start of one row to the start of the next.
    pub stride: usize,
    /// Number of rows, including padding rows.
    pub rows: usize,
}

impl<'a> Plane<'a> {
    /// Return row `y`, `stride` bytes long including padding.
    pub fn row(&self, y: usize) -> &'a [u8] {
        &self.data[y * self.stride..(y + 1) * self.stride]
    }
}

impl fmt::Debug for Plane<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Plane")
            .field("len", &self.data.len())
            .field("stride", &self.stride)
            .field("rows", &self.rows)
            .finish()
    }
}

impl DecodedFrame {
    /// Take ownership of a raw `MppFrame` that has a buffer.
    ///
    /// # Safety
    ///
    /// `raw` must be a valid frame the caller owns, with a non-null buffer
    /// that nothing writes while the frame exists.
    pub(crate) unsafe fn from_raw(
        raw: sys::MppFrame,
        owner: Option<std::sync::Arc<dyn Send + Sync>>,
    ) -> Self {
        DecodedFrame { raw, _owner: owner }
    }

    /// Return the raw `MppFrame`. It remains owned by `self`.
    pub fn as_raw(&self) -> sys::MppFrame {
        self.raw
    }

    fn raw_buffer(&self) -> sys::MppBuffer {
        // SAFETY: we own the frame.
        unsafe { sys::mpp_frame_get_buffer(self.raw) }
    }

    /// Return the frame's dimensions and layout.
    pub fn info(&self) -> FrameInfo {
        // SAFETY: we own the frame.
        unsafe { FrameInfo::from_raw(self.raw) }
    }

    /// Visible width in pixels.
    pub fn width(&self) -> u32 {
        unsafe { sys::mpp_frame_get_width(self.raw) }
    }

    /// Visible height in pixels.
    pub fn height(&self) -> u32 {
        unsafe { sys::mpp_frame_get_height(self.raw) }
    }

    /// Bytes from one row of the first plane to the next.
    ///
    /// For the 10-bit formats this counts bytes, not samples.
    pub fn hor_stride(&self) -> u32 {
        unsafe { sys::mpp_frame_get_hor_stride(self.raw) }
    }

    /// Rows in the first plane, including padding rows.
    pub fn ver_stride(&self) -> u32 {
        unsafe { sys::mpp_frame_get_ver_stride(self.raw) }
    }

    /// Horizontal offset of the visible area, in pixels.
    pub fn offset_x(&self) -> u32 {
        unsafe { sys::mpp_frame_get_offset_x(self.raw) }
    }

    /// Vertical offset of the visible area, in pixels.
    pub fn offset_y(&self) -> u32 {
        unsafe { sys::mpp_frame_get_offset_y(self.raw) }
    }

    /// The pixel format, including any compression flags.
    pub fn format(&self) -> PixelFormat {
        PixelFormat(unsafe { sys::mpp_frame_get_fmt(self.raw) })
    }

    /// Presentation timestamp, as passed in with the packet.
    pub fn pts(&self) -> i64 {
        unsafe { sys::mpp_frame_get_pts(self.raw) }
    }

    /// Decode timestamp, as passed in with the packet.
    pub fn dts(&self) -> i64 {
        unsafe { sys::mpp_frame_get_dts(self.raw) }
    }

    /// Picture order count.
    pub fn poc(&self) -> u32 {
        unsafe { sys::mpp_frame_get_poc(self.raw) }
    }

    /// MPP's field/interlacing flags (`MPP_FRAME_FLAG_*`).
    pub fn mode(&self) -> u32 {
        unsafe { sys::mpp_frame_get_mode(self.raw) }
    }

    /// MPP's error flags for this frame (`MppFrameError`); zero if the frame
    /// decoded cleanly.
    pub fn errinfo(&self) -> u32 {
        unsafe { sys::mpp_frame_get_errinfo(self.raw) }
    }

    /// Return true if MPP suggests discarding this frame, for example
    /// because its references were missing.
    pub fn discard(&self) -> bool {
        unsafe { sys::mpp_frame_get_discard(self.raw) != 0 }
    }

    /// Return true if the frame has errors or MPP suggests discarding it.
    /// Its contents may be partly garbage.
    pub fn is_corrupt(&self) -> bool {
        self.errinfo() != 0 || self.discard()
    }

    /// Sample aspect ratio.
    pub fn sample_aspect_ratio(&self) -> Rational {
        let r = unsafe { sys::mpp_frame_get_sar(self.raw) };
        Rational {
            num: r.num,
            den: r.den,
        }
    }

    /// Color metadata from the bitstream.
    pub fn color_info(&self) -> ColorInfo {
        unsafe {
            ColorInfo {
                range: ColorRange(sys::mpp_frame_get_color_range(self.raw)),
                primaries: ColorPrimaries(sys::mpp_frame_get_color_primaries(self.raw)),
                transfer: ColorTransfer(sys::mpp_frame_get_color_trc(self.raw)),
                space: ColorSpace(sys::mpp_frame_get_colorspace(self.raw)),
                chroma_location: ChromaLocation(sys::mpp_frame_get_chroma_location(self.raw)),
            }
        }
    }

    /// HDR mastering display metadata (SMPTE ST 2086), as MPP reports it.
    pub fn mastering_display(&self) -> sys::MppFrameMasteringDisplayMetadata {
        unsafe { sys::mpp_frame_get_mastering_display(self.raw) }
    }

    /// HDR content light level metadata, as MPP reports it.
    pub fn content_light(&self) -> sys::MppFrameContentLightMetadata {
        unsafe { sys::mpp_frame_get_content_light(self.raw) }
    }

    /// Return a new reference to the frame's buffer.
    pub fn buffer(&self) -> SharedBuffer {
        // SAFETY: decoded frames always have a buffer (see `from_raw`), and
        // it's never written while referenced.
        unsafe { SharedBuffer::from_raw_borrowed(self.raw_buffer()) }
    }

    /// Return the dmabuf file descriptor for the frame's buffer.
    ///
    /// Use this to import the frame into DRM/KMS, EGL, Vulkan, V4L2 or RGA
    /// without copying. The descriptor alone doesn't describe the picture:
    /// importers also need its [`format`](Self::format), strides, and
    /// dimensions. The descriptor stays valid while `self` exists; for a
    /// handle that can outlive the frame, use [`buffer`](Self::buffer).
    pub fn buffer_fd(&self) -> BorrowedFd<'_> {
        // SAFETY: the frame owns a reference to the buffer for `'_`.
        unsafe { raw_borrowed_fd(self.raw_buffer()) }
    }

    /// Return the frame's pixel data: the whole buffer, including padding,
    /// in the layout [`format`](DecodedFrame::format) describes.
    ///
    /// This maps the buffer into memory the first time it is called for any
    /// frame using this buffer.
    pub fn data(&self) -> Result<&[u8]> {
        let buf = self.raw_buffer();
        // SAFETY: we own a reference to the buffer, so it stays mapped for
        // `'_`; MPP invalidated the CPU cache when it handed us the frame,
        // and nothing writes the buffer while we hold the frame.
        unsafe { Ok(raw_bytes(buf)?.as_ref()) }
    }

    /// Return the frame's plane layout, or `None` for compressed, tiled, or
    /// unrecognized formats.
    pub fn plane_layout(&self) -> Option<PlaneLayout> {
        self.format()
            .plane_layout(self.hor_stride() as usize, self.ver_stride() as usize)
    }

    /// Return plane `index` (0 for luma or packed pixels, then chroma).
    ///
    /// Returns `Ok(None)` if the format has no such plane, or no known
    /// linear layout.
    pub fn plane(&self, index: usize) -> Result<Option<Plane<'_>>> {
        let Some(layout) = self.plane_layout() else {
            return Ok(None);
        };
        let Some(&PlaneGeometry {
            offset,
            stride,
            rows,
        }) = layout.planes().get(index)
        else {
            return Ok(None);
        };
        let data = self.data()?;
        Ok(data
            .get(offset..offset + stride * rows)
            .map(|data| Plane { data, stride, rows }))
    }

    /// Copy the visible picture into `dst` with no row padding, plane after
    /// plane, and return the number of bytes written.
    ///
    /// For NV12 this produces `width * height * 3 / 2` bytes. Returns
    /// `Ok(None)` for formats without a known linear layout.
    pub fn copy_to_packed(&self, dst: &mut Vec<u8>) -> Result<Option<usize>> {
        let fmt = self.format();
        let Some(layout) = self.plane_layout() else {
            return Ok(None);
        };
        let data = self.data()?;
        let (w, h) = (self.width() as usize, self.height() as usize);
        let start = dst.len();
        let luma_row = match fmt.packed_bytes_per_pixel() {
            Some(bpp) => w * bpp,
            None if fmt.is_10bit() => (w * 10).div_ceil(8),
            None => w,
        };
        let first = layout.planes()[0];
        for p in layout.planes() {
            // Scale the visible region by this plane's size relative to the
            // first plane: chroma planes may be narrower or shorter.
            let row_bytes = (luma_row * p.stride).div_ceil(first.stride.max(1));
            let rows = (h * p.rows).div_ceil(first.rows.max(1));
            for y in 0..rows.min(p.rows) {
                let off = p.offset + y * p.stride;
                dst.extend_from_slice(&data[off..off + row_bytes.min(p.stride)]);
            }
        }
        Ok(Some(dst.len() - start))
    }
}

impl Drop for DecodedFrame {
    fn drop(&mut self) {
        // SAFETY: we own the frame; deinit releases its buffer reference.
        unsafe {
            sys::mpp_frame_deinit(&mut self.raw);
        }
    }
}

impl fmt::Debug for DecodedFrame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DecodedFrame")
            .field("width", &self.width())
            .field("height", &self.height())
            .field("hor_stride", &self.hor_stride())
            .field("ver_stride", &self.ver_stride())
            .field("format", &self.format())
            .field("pts", &self.pts())
            .field("errinfo", &self.errinfo())
            .finish()
    }
}
