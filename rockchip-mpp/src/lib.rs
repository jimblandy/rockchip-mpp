//! Safe Rust bindings to Rockchip's Media Process Platform (MPP), the
//! userspace library for the hardware video decoders and encoders in
//! Rockchip SoCs such as the RK3588.
//!
//! # Overview
//!
//! - [`Decoder`] turns compressed video (H.264, H.265, VP9, AV1, ...) into
//!   [`DecodedFrame`]s. [`JpegDecoder`] does the same for JPEG images and
//!   Motion JPEG.
//!
//! - [`Encoder`] turns raw frames into compressed [`EncodedPacket`]s (H.264,
//!   H.265, VP8, JPEG), configured with an [`EncoderConfig`].
//!
//! - [`BufferGroup`], [`Buffer`] and [`SharedBuffer`] manage the DMA buffers
//!   the hardware works on. Every buffer is a dmabuf, so frames can move
//!   between the decoder, the encoder, the display, the GPU, and the RGA 2D
//!   engine without being copied.
//!
//! ```no_run
//! use rockchip_mpp::{CodingType, Decoder, DecoderEvent, Encoder, EncoderConfig, Packet};
//!
//! // Transcode H.265 to H.264 without copying frames.
//! let input = std::fs::read("input.h265")?;
//! let mut output = Vec::new();
//! let mut decoder = Decoder::new(CodingType::H265)?;
//! let mut encoder: Option<Encoder> = None;
//!
//! let mut on_event = |event| -> rockchip_mpp::Result<()> {
//!     match event {
//!         DecoderEvent::FormatChanged(info) => {
//!             let config = EncoderConfig::from_frame_info(CodingType::H264, &info);
//!             let enc = Encoder::new(&config)?;
//!             encoder = Some(enc);
//!         }
//!         DecoderEvent::Frame(frame) => {
//!             let enc = encoder.as_mut().expect("format arrives first");
//!             for packet in enc.encode(&frame)? {
//!                 output.extend_from_slice(&packet);
//!             }
//!         }
//!         _ => {}
//!     }
//!     Ok(())
//! };
//! for chunk in input.chunks(1 << 16) {
//!     decoder.decode(&Packet::new(chunk), &mut on_event)?;
//! }
//! decoder.flush(&mut on_event)?;
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! # Requirements
//!
//! This crate links against `librockchip_mpp`, found with pkg-config or the
//! `ROCKCHIP_MPP_LIB_DIR` environment variable (see the `rockchip-mpp-sys`
//! crate). At run time, the process needs read/write access to
//! `/dev/mpp_service` (usually granted by membership in the `video` group)
//! and to a buffer allocator: `/dev/dma_heap/*` or `/dev/dri/card*`.
//!
//! MPP prints diagnostics to standard output and the system log. Set the
//! environment variable `mpp_debug` (and others, such as `mpp_buffer_debug`,
//! described in MPP's documentation) to make it more verbose.
//!
//! # Safety
//!
//! MPP's C API leaves several hazards to its callers, which this crate
//! handles as follows:
//!
//! - **Buffer lifetimes.** MPP reference-counts buffers, frames and packets
//!   hold references, and the hardware accesses buffers asynchronously.
//!   [`Buffer`] owns a buffer exclusively and can be written;
//!   [`SharedBuffer`] and [`DecodedFrame`] can only be read. The encoder is
//!   run in MPP's synchronous mode, so it is finished with its input before
//!   [`Encoder::encode`] returns.
//!
//! - **Configuration keys.** MPP's configuration setters look fields up by
//!   name but don't check the value's type, so writing a 64-bit value to a
//!   32-bit field corrupts memory. This crate only accepts keys from the
//!   generated [`keys`] module, each typed with its field's real type.
//!
//! - **Buffer bounds.** [`Encoder::encode`] checks that the input buffer is
//!   large enough for the configured frame layout, read back from the
//!   encoder itself, before the hardware reads it.
//!
//! # What is not covered
//!
//! These parts of MPP are left out, either because they don't make sense in
//! a safe API or because they are rarely used:
//!
//! - **The task interface** (`poll`/`dequeue`/`enqueue`, `MppTask`). It
//!   gives callers control over which buffer each output lands in, but its
//!   ownership rules are implicit and vary by codec. [`Decoder`] and
//!   [`Encoder`] use the simpler put/get interface, which MPP implements on
//!   top of tasks.
//!
//! - **Asynchronous encoding.** In MPP's non-blocking encoder mode, the
//!   hardware reads input frames after `encode_put_frame` returns, with no
//!   notification of when it is done. Run one synchronous [`Encoder`] per
//!   thread to use several encoder cores.
//!
//! - **Importing external dmabufs** (`mpp_buffer_import`). Whether MPP
//!   duplicates, closes, or merely borrows an imported file descriptor
//!   depends on the allocator, and imported buffers stay cached in MPP's
//!   groups indefinitely. Instead, allocate buffers here and export their
//!   descriptors to other devices (`Buffer` implements
//!   [`AsFd`](std::os::fd::AsFd)): a V4L2 camera can capture into them with
//!   `V4L2_MEMORY_DMABUF`.
//!
//! - **Per-frame encoder metadata**: regions of interest, OSD overlays,
//!   user data SEI, and long-term reference control. These are passed as
//!   untyped pointers into MPP's metadata, with lifetimes MPP doesn't
//!   document.
//!
//! - **Array and structure configuration fields** (such as `hw:aq_thrd_i`),
//!   custom rate control plugins (`mpp_rc_api.h`), reference structure
//!   configuration (`MppEncRefCfg`), configuration files, and the kernel
//!   MPP (`kmpp`) and legacy `vpu_api` interfaces.
//!
//! The raw bindings in `rockchip-mpp-sys` cover all of these, and the
//! `as_raw` methods on this crate's types allow mixing the two.

#![warn(missing_docs)]

mod buffer;
mod config;
mod context;
mod decoder;
mod encoder;
mod error;
mod frame;
mod jpeg;
pub mod keys;
mod packet;
mod types;

pub use buffer::{
    Buffer, BufferFlags, BufferGroup, BufferMap, BufferMapMut, BufferType, SharedBuffer,
    total_allocated,
};
pub use config::{ConfigValue, DecKey, EncKey};
pub use context::is_supported;
pub use decoder::{Decoder, DecoderBuilder, DecoderEvent, DecoderInput, DecoderOutput};
pub use encoder::{
    Encoder, EncoderConfig, H264Profile, HeaderMode, InputFrame, InputLayout, RateControl, SeiMode,
};
pub use error::{Error, ErrorCode, Result};
pub use frame::{DecodedFrame, FrameInfo, Plane};
pub use jpeg::JpegDecoder;
pub use packet::{EncodedPacket, Packet};
pub use types::{
    ChromaLocation, CodingType, ColorInfo, ColorPrimaries, ColorRange, ColorSpace, ColorTransfer,
    PixelFormat, PlaneGeometry, PlaneLayout, Rational, Timeout,
};

/// The raw FFI bindings, re-exported from `rockchip-mpp-sys`.
pub use rockchip_mpp_sys as sys;
