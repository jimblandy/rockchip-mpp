//! JPEG decoding.

use crate::buffer::{Buffer, BufferFlags, BufferGroup, BufferType};
use crate::context::{Context, Role};
use crate::error::{Error, ErrorCode, Result, check};
use crate::frame::DecodedFrame;
use crate::packet::RawPacket;
use crate::types::{CodingType, PixelFormat, Timeout};
use rockchip_mpp_sys as sys;
use std::ptr;

/// A hardware JPEG decoder.
///
/// MPP decodes JPEG differently from video: each image is decoded
/// synchronously into an output buffer allocated in advance. So JPEG has
/// its own type, which decodes one complete image (or one frame of a Motion
/// JPEG stream) per call.
///
/// To encode JPEG images, use an [`Encoder`](crate::Encoder); see
/// [Encoding a still JPEG](crate::Encoder#encoding-a-still-jpeg).
///
/// ```no_run
/// use rockchip_mpp::JpegDecoder;
///
/// let mut decoder = JpegDecoder::new()?;
/// let frame = decoder.decode(&std::fs::read("photo.jpg")?)?;
/// println!("{}x{} {:?}", frame.width(), frame.height(), frame.format());
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub struct JpegDecoder {
    // Field order matters: destroy the context before the buffer groups.
    ctx: Context,
    input: Option<Buffer>,
    input_group: BufferGroup,
    output_group: BufferGroup,
}

impl JpegDecoder {
    /// Create a JPEG decoder that produces frames in the image's native
    /// YUV layout (NV12 for 4:2:0 images, NV16 for 4:2:2, and so on).
    pub fn new() -> Result<Self> {
        Self::build(None)
    }

    /// Create a JPEG decoder that converts images to `format`.
    ///
    /// The RK3588's JPEG decoder can produce NV12 and some RGB formats,
    /// such as [`PixelFormat::RGB888`] and [`PixelFormat::RGB565`]. MPP
    /// rejects formats the hardware can't produce.
    pub fn with_output_format(format: PixelFormat) -> Result<Self> {
        Self::build(Some(format))
    }

    fn build(format: Option<PixelFormat>) -> Result<Self> {
        let ctx = Context::new(
            Role::Decoder,
            CodingType::Mjpeg,
            None,
            Some(Timeout::NonBlocking),
            |_| Ok(()),
        )?;
        if let Some(fmt) = format {
            let mut raw: sys::MppFrameFormat = fmt.0;
            ctx.control(sys::MPP_DEC_SET_OUTPUT_FORMAT, (&raw mut raw).cast())?;
        }
        Ok(JpegDecoder {
            ctx,
            input: None,
            input_group: BufferGroup::new(BufferType::Auto, BufferFlags::CACHABLE)?,
            output_group: BufferGroup::new(BufferType::Auto, BufferFlags::CACHABLE)?,
        })
    }

    /// Decode one JPEG image.
    ///
    /// The returned frame's buffer comes from a group owned by the decoder,
    /// which recycles it once the frame is dropped.
    pub fn decode(&mut self, jpeg: &[u8]) -> Result<DecodedFrame> {
        if jpeg_dimensions(jpeg).is_none() {
            return Err(Error::InvalidArgument("not a JPEG image"));
        }
        // MPP's parser takes the dimensions from the last start-of-frame
        // marker it sees, restarts on a repeated start-of-image, and only
        // logs a warning if the output buffer is too small before letting
        // the hardware write past its end. So size the buffer for the
        // largest dimensions any SOF-like marker anywhere in the data could
        // supply, not just the first.
        let (width, height) = jpeg_max_dimensions(jpeg);
        if width > MAX_JPEG_DIMENSION || height > MAX_JPEG_DIMENSION {
            return Err(Error::InvalidArgument("JPEG dimensions too large"));
        }

        // The hardware reads the input from a DMA buffer. MPP's parser may
        // read a little past the end, so leave some slack.
        let needed = jpeg.len() + 256;
        if self.input.as_ref().is_none_or(|b| b.size() < needed) {
            self.input = None;
            self.input = Some(self.input_group.alloc(needed.next_multiple_of(64 * 1024))?);
        }
        let input = self.input.as_mut().unwrap();
        {
            let mut map = input.map_mut()?;
            map[..jpeg.len()].copy_from_slice(jpeg);
            map[jpeg.len()..needed].fill(0);
        }

        // The output buffer must hold the decoded image in any output
        // format; MPP's `mpi_dec_test` allows four bytes per pixel, with
        // dimensions rounded up to whole macroblocks.
        let out_size =
            width.next_multiple_of(16) as usize * height.next_multiple_of(16) as usize * 4;
        let output = self.output_group.alloc(out_size)?;

        let mut raw_pkt = ptr::null_mut();
        // SAFETY: `raw_pkt` is a valid out-pointer; the packet takes a
        // reference to the input buffer.
        check(
            unsafe { sys::mpp_packet_init_with_buffer(&mut raw_pkt, input.as_raw()) },
            "mpp_packet_init_with_buffer",
        )?;
        let packet = RawPacket(raw_pkt);

        let mut raw_frame = ptr::null_mut();
        // SAFETY: `raw_frame` is a valid out-pointer.
        check(
            unsafe { sys::mpp_frame_init(&mut raw_frame) },
            "mpp_frame_init",
        )?;
        // From here on, `frame` owns the `MppFrame` and its buffer reference.
        // SAFETY: the frame is new, with no buffer yet. Its buffer is written
        // only by the hardware, before `decode_put_packet` returns.
        let frame = unsafe {
            sys::mpp_frame_set_buffer(raw_frame, output.as_raw());
            // The output group belongs to us and has no decoder callback,
            // so the frame needn't keep the context alive.
            DecodedFrame::from_raw(raw_frame, None)
        };
        drop(output);

        // SAFETY: both objects are valid and owned by us. The packet's
        // metadata records the frame to decode into; the decoder reads it
        // only during `decode_put_packet`.
        unsafe {
            sys::mpp_packet_set_length(packet.0, jpeg.len());
            let meta = sys::mpp_packet_get_meta(packet.0);
            if meta.is_null() {
                return Err(Error::mpp(sys::MPP_ERR_NULL_PTR, "mpp_packet_get_meta"));
            }
            check(
                sys::mpp_meta_set_frame(meta, sys::KEY_OUTPUT_FRAME, raw_frame),
                "mpp_meta_set_frame",
            )?;
        }

        let api = self.ctx.api();
        let put = api
            .decode_put_packet
            .ok_or(Error::mpp(sys::MPP_NOK, "decode_put_packet"))?;
        let get = api
            .decode_get_frame
            .ok_or(Error::mpp(sys::MPP_NOK, "decode_get_frame"))?;

        // SAFETY: the context is live and the packet valid. For packets with
        // buffers, MPP blocks until the decoder has returned the input task,
        // which it does after the hardware has finished writing the frame.
        check(
            unsafe { put(self.ctx.raw(), packet.0) },
            "decode_put_packet",
        )?;

        // The frame should be waiting in the output list already; allow a
        // little time in case it isn't.
        let mut out = ptr::null_mut();
        for _ in 0..1000 {
            // SAFETY: the context is live; `out` is a valid out-pointer.
            check(unsafe { get(self.ctx.raw(), &mut out) }, "decode_get_frame")?;
            if !out.is_null() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        if out != raw_frame {
            // MPP always returns the frame we supplied. If it hasn't, it
            // may still hold a pointer to ours, so leak it rather than risk
            // a use-after-free.
            std::mem::forget(frame);
            std::mem::forget(packet);
            return Err(Error::mpp(sys::MPP_NOK, "decode_get_frame"));
        }

        // SAFETY: the frame is ours. Clear the decoder's back-pointer to the
        // packet we're about to free.
        unsafe {
            if sys::mpp_frame_has_meta(raw_frame) != 0 {
                let meta = sys::mpp_frame_get_meta(raw_frame);
                sys::mpp_meta_set_packet(meta, sys::KEY_INPUT_PACKET, ptr::null_mut());
            }
        }
        drop(packet);

        if frame.errinfo() != 0 || frame.width() == 0 {
            return Err(Error::Mpp {
                code: ErrorCode::STREAM,
                op: "JPEG decode",
            });
        }
        Ok(frame)
    }
}

/// The largest width or height `JpegDecoder` accepts. The RK3588's JPEG
/// decoder handles up to 65535, but a buffer for that would be 16 GiB.
const MAX_JPEG_DIMENSION: u32 = 16384;

/// Return the largest width and height in any byte sequence in `data` that
/// looks like a start-of-frame marker segment, wherever it appears.
///
/// This over-approximates what MPP's parser could act on, which is the
/// point: the result bounds the output buffer size.
fn jpeg_max_dimensions(data: &[u8]) -> (u32, u32) {
    let (mut w, mut h) = (0, 0);
    for i in 0..data.len().saturating_sub(8) {
        let marker = data[i + 1];
        if data[i] == 0xff && is_sof(marker) {
            h = h.max(u16::from_be_bytes([data[i + 5], data[i + 6]]) as u32);
            w = w.max(u16::from_be_bytes([data[i + 7], data[i + 8]]) as u32);
        }
    }
    (w, h)
}

fn is_sof(marker: u8) -> bool {
    matches!(marker, 0xc0..=0xcf) && !matches!(marker, 0xc4 | 0xc8 | 0xcc)
}

/// Return the width and height from a JPEG's first start-of-frame marker.
fn jpeg_dimensions(data: &[u8]) -> Option<(u32, u32)> {
    if data.get(..2)? != [0xff, 0xd8] {
        return None;
    }
    let mut pos = 2;
    loop {
        // Skip fill bytes before the marker.
        while *data.get(pos)? == 0xff && *data.get(pos + 1)? == 0xff {
            pos += 1;
        }
        if *data.get(pos)? != 0xff {
            return None;
        }
        let marker = *data.get(pos + 1)?;
        pos += 2;
        match marker {
            // Markers without a length.
            0x01 | 0xd0..=0xd7 => continue,
            0xd9 | 0xda => return None, // end of image, start of scan
            _ => {}
        }
        let len = u16::from_be_bytes([*data.get(pos)?, *data.get(pos + 1)?]) as usize;
        if is_sof(marker) {
            let seg = data.get(pos..pos + len)?;
            let height = u16::from_be_bytes([*seg.get(3)?, *seg.get(4)?]) as u32;
            let width = u16::from_be_bytes([*seg.get(5)?, *seg.get(6)?]) as u32;
            return (width > 0 && height > 0).then_some((width, height));
        }
        pos += len;
    }
}

#[cfg(test)]
mod tests {
    use super::{jpeg_dimensions, jpeg_max_dimensions};

    #[test]
    fn parses_sof() {
        // SOI, APP0 (len 4), SOF0 (len 11: precision, h=480, w=640, ...).
        let jpeg = [
            0xff, 0xd8, 0xff, 0xe0, 0x00, 0x04, 0x00, 0x00, 0xff, 0xc0, 0x00, 0x0b, 0x08, 0x01,
            0xe0, 0x02, 0x80, 0x01, 0x01, 0x11, 0x00,
        ];
        assert_eq!(jpeg_dimensions(&jpeg), Some((640, 480)));
        assert_eq!(jpeg_dimensions(&jpeg[..10]), None);
        assert_eq!(jpeg_dimensions(b"not a jpeg"), None);
    }

    #[test]
    fn max_dimensions_sees_every_sof() {
        // A small first SOF followed by a huge second one.
        let mut jpeg = vec![
            0xff, 0xd8, 0xff, 0xc0, 0x00, 0x0b, 0x08, 0x00, 0x10, 0x00, 0x10, 0x01, 0x01, 0x11,
            0x00,
        ];
        jpeg.extend_from_slice(&[
            0xff, 0xc0, 0x00, 0x0b, 0x08, 0x1f, 0x40, 0x0f, 0xa0, 0x01, 0x01, 0x11, 0x00,
        ]);
        assert_eq!(jpeg_dimensions(&jpeg), Some((16, 16)));
        assert_eq!(jpeg_max_dimensions(&jpeg), (4000, 8000));
    }
}
