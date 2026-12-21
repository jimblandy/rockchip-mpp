//! Compressed data: decoder input and encoder output.

use crate::error::{Error, Result, check};
use rockchip_mpp_sys as sys;
use std::fmt;
use std::ptr;

/// Compressed input for a [`Decoder`](crate::Decoder).
///
/// MPP copies the data when the decoder accepts the packet, so the slice
/// only needs to live for the duration of the call.
#[derive(Debug, Clone, Copy)]
pub struct Packet<'a> {
    pub(crate) data: &'a [u8],
    pub(crate) pts: i64,
    pub(crate) dts: i64,
    pub(crate) eos: bool,
    pub(crate) extra_data: bool,
}

impl<'a> Packet<'a> {
    /// Make a packet holding `data`.
    ///
    /// If the decoder was built with frame splitting enabled (the default),
    /// `data` can be any chunk of an elementary stream. Otherwise it must be
    /// exactly one frame.
    pub fn new(data: &'a [u8]) -> Self {
        Packet {
            data,
            pts: 0,
            dts: 0,
            eos: false,
            extra_data: false,
        }
    }

    /// Make an empty packet marking the end of the stream.
    pub fn eos() -> Packet<'static> {
        Packet::new(&[]).with_eos(true)
    }

    /// Set the presentation timestamp, which the decoder copies to the frame
    /// decoded from this packet.
    pub fn with_pts(mut self, pts: i64) -> Self {
        self.pts = pts;
        self
    }

    /// Set the decode timestamp.
    pub fn with_dts(mut self, dts: i64) -> Self {
        self.dts = dts;
        self
    }

    /// Mark this packet as the last in the stream. The decoder then flushes
    /// its remaining frames and reports [`DecoderEvent::Eos`](crate::DecoderEvent::Eos).
    pub fn with_eos(mut self, eos: bool) -> Self {
        self.eos = eos;
        self
    }

    /// Mark this packet as codec configuration ("extradata"), such as an
    /// `avcC` or `hvcC` record from an MP4 container, rather than picture
    /// data. MPP saves it and replays it after a reset.
    pub fn with_extra_data(mut self, extra: bool) -> Self {
        self.extra_data = extra;
        self
    }

    /// Build an `MppPacket` referring to `self.data`.
    ///
    /// The returned packet borrows `self.data` and must be deinitialized
    /// before it goes away.
    pub(crate) fn to_raw(self) -> Result<RawPacket> {
        let mut raw = ptr::null_mut();
        // SAFETY: `raw` is a valid out-pointer; MPP never writes through a
        // packet's data pointer on the decoder input path.
        let ret = unsafe {
            sys::mpp_packet_init(&mut raw, self.data.as_ptr() as *mut _, self.data.len())
        };
        check(ret, "mpp_packet_init")?;
        if raw.is_null() {
            return Err(Error::mpp(sys::MPP_ERR_NULL_PTR, "mpp_packet_init"));
        }
        let pkt = RawPacket(raw);
        // SAFETY: `raw` is a valid packet we own.
        unsafe {
            sys::mpp_packet_set_pts(raw, self.pts);
            sys::mpp_packet_set_dts(raw, self.dts);
            if self.eos {
                sys::mpp_packet_set_eos(raw);
            }
            if self.extra_data {
                sys::mpp_packet_set_extra_data(raw);
            }
        }
        Ok(pkt)
    }
}

/// An `MppPacket` deinitialized on drop.
pub(crate) struct RawPacket(pub(crate) sys::MppPacket);

impl Drop for RawPacket {
    fn drop(&mut self) {
        // SAFETY: we own the packet.
        unsafe {
            sys::mpp_packet_deinit(&mut self.0);
        }
    }
}

/// Compressed output from an [`Encoder`](crate::Encoder).
///
/// Dereferences to the encoded bytes. For H.264 and H.265 these are Annex B
/// NAL units with start codes.
pub struct EncodedPacket {
    raw: sys::MppPacket,
    /// Metadata, read once: MPP's metadata getters consume the value.
    intra: bool,
    average_qp: Option<i32>,
    temporal_id: Option<i32>,
    /// Bytes at the start of the packet's data to hide, such as container
    /// headers we strip.
    skip: usize,
}

// SAFETY: we own the packet and only read it through `&self`.
unsafe impl Send for EncodedPacket {}
unsafe impl Sync for EncodedPacket {}

impl EncodedPacket {
    /// # Safety
    ///
    /// `raw` must be a valid packet the caller owns, whose data nothing
    /// writes while the `EncodedPacket` exists.
    pub(crate) unsafe fn from_raw(raw: sys::MppPacket) -> Self {
        let get = |key| unsafe { meta_i32(raw, key) };
        EncodedPacket {
            raw,
            intra: get(sys::KEY_OUTPUT_INTRA).is_some_and(|v| v != 0),
            average_qp: get(sys::KEY_ENC_AVERAGE_QP),
            temporal_id: get(sys::KEY_TEMPORAL_ID),
            skip: 0,
        }
    }

    /// Remove IVF container framing from a VP8 packet, if present.
    ///
    /// MPP's VP8 encoder always writes IVF: a 32-byte file header (`DKIF`)
    /// before the first frame, and a 12-byte header before every frame
    /// holding the frame's size and timestamp. Its `vp8:disable_ivf` setting
    /// is meant to turn this off, but `proc_vp8_cfg` in `mpp_enc_impl.c`
    /// copies the H.265 settings instead of the VP8 ones, so it has no
    /// effect.
    pub(crate) fn strip_ivf(&mut self) {
        let data = self.data();
        let mut skip = 0;
        if data.len() >= 32 && &data[..4] == b"DKIF" {
            let hdr_len = u16::from_le_bytes([data[6], data[7]]) as usize;
            skip = hdr_len.max(32);
        }
        // Only strip a frame header whose size field matches the rest of
        // the packet, so we leave raw frames alone if MPP is fixed.
        if let Some(frame_hdr) = data.get(skip..skip + 12) {
            let size = u32::from_le_bytes(frame_hdr[..4].try_into().unwrap()) as usize;
            if size == data.len() - skip - 12 {
                self.skip += skip + 12;
            }
        }
    }

    /// Return the raw `MppPacket`. It remains owned by `self`.
    pub fn as_raw(&self) -> sys::MppPacket {
        self.raw
    }

    /// Return the encoded bytes.
    pub fn data(&self) -> &[u8] {
        // SAFETY: we own the packet; `pos` and `length` describe the encoded
        // data inside its buffer, which MPP synchronized for CPU reads.
        unsafe {
            let pos = sys::mpp_packet_get_pos(self.raw);
            let len = sys::mpp_packet_get_length(self.raw);
            if pos.is_null() || len <= self.skip {
                &[]
            } else {
                std::slice::from_raw_parts(pos.cast::<u8>().add(self.skip), len - self.skip)
            }
        }
    }

    /// Presentation timestamp, copied from the input frame.
    pub fn pts(&self) -> i64 {
        unsafe { sys::mpp_packet_get_pts(self.raw) }
    }

    /// Decode timestamp, copied from the input frame.
    pub fn dts(&self) -> i64 {
        unsafe { sys::mpp_packet_get_dts(self.raw) }
    }

    /// Return true if this packet ends the stream.
    pub fn is_eos(&self) -> bool {
        unsafe { sys::mpp_packet_get_eos(self.raw) != 0 }
    }

    /// Return true if this packet is one part of a frame, from an encoder
    /// configured to split frames into slices for low latency.
    pub fn is_partition(&self) -> bool {
        unsafe { sys::mpp_packet_is_partition(self.raw) != 0 }
    }

    /// Return true if this packet ends a frame. Always true unless
    /// [`is_partition`](EncodedPacket::is_partition) is.
    pub fn is_end_of_frame(&self) -> bool {
        !self.is_partition() || unsafe { sys::mpp_packet_is_eoi(self.raw) != 0 }
    }

    /// Return true if this packet holds an intra (key) frame.
    pub fn is_intra(&self) -> bool {
        self.intra
    }

    /// The frame's average quantizer, if the encoder reported one.
    pub fn average_qp(&self) -> Option<i32> {
        self.average_qp
    }

    /// The frame's temporal layer, if the encoder reported one.
    pub fn temporal_id(&self) -> Option<i32> {
        self.temporal_id
    }
}

/// Read (and consume: MPP's getters clear the value) an `i32` from a
/// packet's metadata.
///
/// # Safety
///
/// `raw` must be a valid packet the caller owns.
unsafe fn meta_i32(raw: sys::MppPacket, key: sys::MppMetaKey) -> Option<i32> {
    unsafe {
        // `has_meta` avoids creating metadata that isn't there.
        if sys::mpp_packet_has_meta(raw) == 0 {
            return None;
        }
        let meta = sys::mpp_packet_get_meta(raw);
        let mut v = 0;
        (sys::mpp_meta_get_s32(meta, key, &mut v) == sys::MPP_OK).then_some(v)
    }
}

impl std::ops::Deref for EncodedPacket {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        self.data()
    }
}

impl AsRef<[u8]> for EncodedPacket {
    fn as_ref(&self) -> &[u8] {
        self.data()
    }
}

impl Drop for EncodedPacket {
    fn drop(&mut self) {
        // SAFETY: we own the packet; deinit releases its buffer reference.
        unsafe {
            sys::mpp_packet_deinit(&mut self.raw);
        }
    }
}

impl fmt::Debug for EncodedPacket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EncodedPacket")
            .field("len", &self.data().len())
            .field("pts", &self.pts())
            .field("intra", &self.is_intra())
            .field("eos", &self.is_eos())
            .finish()
    }
}
