//! Hardware video decoding.

use crate::buffer::{BufferFlags, BufferGroup, BufferType};
use crate::config::{CfgKind, CfgObject, ConfigValue, DecKey, Settings};
use crate::context::{Context, Role};
use crate::error::{Error, Result, check};
use crate::frame::{DecodedFrame, FrameInfo};
use crate::keys::dec as keys;
use crate::packet::Packet;
use crate::types::{CodingType, PixelFormat, Timeout};
use rockchip_mpp_sys as sys;
use std::ptr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long [`Decoder::decode`] and [`Decoder::flush`] wait for the decoder
/// to make progress before giving up. Hardware decodes even an 8K frame in
/// tens of milliseconds, so this only expires if the decoder is stuck,
/// typically on corrupt input.
const STALL_TIMEOUT: Duration = Duration::from_secs(5);

fn stalled(op: &'static str) -> Error {
    Error::Mpp {
        code: crate::ErrorCode::TIMEOUT,
        op,
    }
}

/// What a [`Decoder`] produced.
#[derive(Debug)]
#[non_exhaustive]
pub enum DecoderEvent {
    /// A decoded picture.
    Frame(DecodedFrame),

    /// The stream's dimensions or format were established or changed.
    ///
    /// The decoder has already reconfigured its buffers and resumed; this
    /// event is informational. Frames that follow have the new layout.
    FormatChanged(FrameInfo),

    /// The decoder has output every frame from a packet marked with
    /// [`Packet::with_eos`]. Call [`Decoder::reset`] to decode another
    /// stream.
    Eos,
}

/// Settings for creating a [`Decoder`].
#[derive(Debug, Clone)]
pub struct DecoderBuilder {
    coding: CodingType,
    input_timeout: Timeout,
    output_timeout: Timeout,
    output_format: Option<PixelFormat>,
    frame_buffers: Option<u32>,
    buffer_type: BufferType,
    settings: Settings,
}

impl DecoderBuilder {
    /// Start building a decoder for `coding`.
    ///
    /// By default the decoder splits its input into frames itself, so you
    /// can feed it arbitrary chunks of an elementary stream, and its calls
    /// don't block.
    pub fn new(coding: CodingType) -> Self {
        let mut settings = Settings::default();
        settings.push(keys::BASE_SPLIT_PARSE.name_cstr(), 1u32.into_value());
        DecoderBuilder {
            coding,
            input_timeout: Timeout::NonBlocking,
            output_timeout: Timeout::NonBlocking,
            output_format: None,
            frame_buffers: None,
            buffer_type: BufferType::Auto,
            settings,
        }
    }

    /// Choose whether MPP splits the input into frames.
    ///
    /// Enabled by default. Disable it if every packet you send holds exactly
    /// one complete frame, as a demuxer produces; this saves a copy and some
    /// parsing.
    pub fn split_frames(mut self, split: bool) -> Self {
        self.settings.push(
            keys::BASE_SPLIT_PARSE.name_cstr(),
            (split as u32).into_value(),
        );
        self
    }

    /// Output frames as soon as they are decoded, in decode order, rather
    /// than waiting to reorder them for display. This lowers latency for
    /// streams without B-frames.
    pub fn fast_output(mut self, fast: bool) -> Self {
        self.settings
            .push(keys::BASE_FAST_OUT.name_cstr(), (fast as u32).into_value());
        self
    }

    /// Set how long [`Decoder::put_packet`] waits for room in the input
    /// queue. The default is not to wait.
    pub fn input_timeout(mut self, timeout: Timeout) -> Self {
        self.input_timeout = timeout;
        self
    }

    /// Set how long [`Decoder::next_event`] waits for output. The default is
    /// not to wait.
    pub fn output_timeout(mut self, timeout: Timeout) -> Self {
        self.output_timeout = timeout;
        self
    }

    /// Ask for frames in `format` instead of the stream's native format.
    ///
    /// Useful values are [`PixelFormat::NV12`] | [`PixelFormat::FBC_AFBC_V2`]
    /// (compressed frames that Rockchip's display controller and encoders
    /// read directly). Which conversions work depends on the codec and SoC.
    pub fn output_format(mut self, format: PixelFormat) -> Self {
        self.output_format = Some(format);
        self
    }

    /// Allocate at most `count` frame buffers.
    ///
    /// By default MPP allocates as many buffers as the stream needs. With a
    /// limit, the decoder waits when all buffers are in use, until you drop
    /// some [`DecodedFrame`]s; the limit must exceed the stream's reference
    /// frame count plus the frames you hold, or decoding deadlocks.
    pub fn frame_buffer_limit(mut self, count: u32) -> Self {
        self.frame_buffers = Some(count);
        self
    }

    /// Choose the allocator for frame buffers when a
    /// [`frame_buffer_limit`](DecoderBuilder::frame_buffer_limit) is set.
    pub fn buffer_type(mut self, ty: BufferType) -> Self {
        self.buffer_type = ty;
        self
    }

    /// Set any decoder configuration field.
    ///
    /// See the [`keys::dec`](crate::keys::dec) module for the full list.
    pub fn set<T: ConfigValue>(mut self, key: DecKey<T>, value: T) -> Self {
        self.settings.push(key.name_cstr(), value.into_value());
        self
    }

    /// Create the decoder.
    ///
    /// Fails for [`CodingType::Mjpeg`]: use [`JpegDecoder`](crate::JpegDecoder).
    pub fn build(self) -> Result<Decoder> {
        if self.coding == CodingType::Mjpeg {
            return Err(Error::InvalidArgument(
                "MPP decodes JPEG only through JpegDecoder",
            ));
        }
        let ctx = Context::new(
            Role::Decoder,
            self.coding,
            Some(self.input_timeout),
            Some(self.output_timeout),
            |_| Ok(()),
        )?;

        // Apply configuration the way MPP's own test does: read the
        // decoder's defaults, override, and write them back.
        let mut cfg = CfgObject::new(CfgKind::Dec)?;
        ctx.control(sys::MPP_DEC_GET_CFG, cfg.raw())?;
        cfg.apply(&self.settings)?;
        ctx.control(sys::MPP_DEC_SET_CFG, cfg.raw())?;

        if let Some(fmt) = self.output_format {
            let mut raw: sys::MppFrameFormat = fmt.0;
            ctx.control(sys::MPP_DEC_SET_OUTPUT_FORMAT, (&raw mut raw).cast())?;
        }

        let shared = Arc::new(Shared {
            ctx,
            group: Mutex::new(None),
        });
        Ok(Decoder {
            input: DecoderInput {
                shared: shared.clone(),
            },
            output: DecoderOutput {
                shared,
                output_format: self.output_format,
                frame_buffers: self.frame_buffers,
                buffer_type: self.buffer_type,
                output_timeout: self.output_timeout,
                eos_pending: false,
                info: None,
            },
        })
    }
}

/// State shared between a decoder's input and output halves.
///
/// Field order matters: the context must be destroyed before the buffer
/// group it may be allocating from.
struct Shared {
    ctx: Context,
    group: Mutex<Option<BufferGroup>>,
}

/// A hardware video decoder.
///
/// Feed it compressed data with [`put_packet`](Decoder::put_packet) and
/// collect output with [`next_event`](Decoder::next_event), or use
/// [`decode`](Decoder::decode) and [`flush`](Decoder::flush), which do both.
///
/// Packets and frames don't correspond one to one. With frame splitting
/// (the default; see [`DecoderBuilder::split_frames`]), a packet may hold
/// part of a frame or several frames. For streams with B-frames, the
/// decoder holds frames back until it's their turn to be displayed (unless
/// you set [`DecoderBuilder::fast_output`]). And MPP decodes on its own
/// threads, so a frame may not be ready until after you've passed in later
/// packets. So a packet may produce no frames, or several; `flush` collects
/// whatever remains at the end of the stream.
///
/// To feed and drain the decoder from different threads, use
/// [`split`](Decoder::split).
///
/// ```no_run
/// use rockchip_mpp::{CodingType, Decoder, DecoderEvent, Packet};
///
/// let stream = std::fs::read("video.h264")?;
/// let mut decoder = Decoder::new(CodingType::H264)?;
/// let mut on_event = |event| {
///     if let DecoderEvent::Frame(frame) = event {
///         println!("{}x{} frame, pts {}", frame.width(), frame.height(), frame.pts());
///     }
///     Ok(())
/// };
/// for chunk in stream.chunks(64 * 1024) {
///     decoder.decode(&Packet::new(chunk), &mut on_event)?;
/// }
/// decoder.flush(&mut on_event)?;
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub struct Decoder {
    input: DecoderInput,
    output: DecoderOutput,
}

impl Decoder {
    /// Create a decoder for `coding` with default settings.
    ///
    /// Use [`DecoderBuilder`] for more control.
    pub fn new(coding: CodingType) -> Result<Self> {
        DecoderBuilder::new(coding).build()
    }

    /// Start building a decoder for `coding`.
    pub fn builder(coding: CodingType) -> DecoderBuilder {
        DecoderBuilder::new(coding)
    }

    /// Offer a packet to the decoder.
    ///
    /// Returns `Ok(true)` if the decoder accepted the packet, and `Ok(false)`
    /// if its input queue is full: collect some output, then offer the
    /// packet again.
    #[must_use = "the packet was not consumed if this returns Ok(false)"]
    pub fn put_packet(&mut self, packet: &Packet<'_>) -> Result<bool> {
        self.input.put_packet(packet)
    }

    /// Return the decoder's next output, or `None` if nothing is ready
    /// within the output timeout.
    pub fn next_event(&mut self) -> Result<Option<DecoderEvent>> {
        self.output.next_event()
    }

    /// Feed `packet` to the decoder, passing every event produced meanwhile
    /// to `on_event`.
    ///
    /// `decode` calls `on_event` itself, on the calling thread, before it
    /// returns; MPP's threads never call it.
    ///
    /// This waits for room in the input queue if necessary, and returns once
    /// the packet is accepted and no more output is ready. If `on_event`
    /// returns an error, `decode` stops and returns it. If the decoder makes
    /// no progress for five seconds, this returns an error with code
    /// [`ErrorCode::TIMEOUT`](crate::ErrorCode::TIMEOUT).
    pub fn decode<F>(&mut self, packet: &Packet<'_>, mut on_event: F) -> Result<()>
    where
        F: FnMut(DecoderEvent) -> Result<()>,
    {
        let mut last_progress = Instant::now();
        loop {
            let accepted = self.input.put_packet(packet)?;
            let mut progressed = accepted;
            while let Some(event) = self.output.next_event()? {
                progressed = true;
                on_event(event)?;
            }
            if accepted {
                return Ok(());
            }
            if progressed {
                last_progress = Instant::now();
            } else if last_progress.elapsed() > STALL_TIMEOUT {
                return Err(stalled("decode"));
            } else {
                // The hardware takes a couple of milliseconds per 1080p
                // frame; MPP's own tools poll at this rate.
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }

    /// Signal the end of the stream, and pass every remaining event to
    /// `on_event`, ending with [`DecoderEvent::Eos`].
    ///
    /// Like [`decode`](Decoder::decode), this calls `on_event` only on the
    /// calling thread, before it returns, and gives up if the decoder makes
    /// no progress for five seconds.
    pub fn flush<F>(&mut self, mut on_event: F) -> Result<()>
    where
        F: FnMut(DecoderEvent) -> Result<()>,
    {
        let done = std::cell::Cell::new(false);
        let mut forward = |event: DecoderEvent| {
            done.set(done.get() || matches!(event, DecoderEvent::Eos));
            on_event(event)
        };
        self.decode(&Packet::eos(), &mut forward)?;
        let mut last_progress = Instant::now();
        while !done.get() {
            match self.output.next_event()? {
                Some(event) => {
                    last_progress = Instant::now();
                    forward(event)?;
                }
                None if last_progress.elapsed() > STALL_TIMEOUT => {
                    return Err(stalled("flush"));
                }
                None => std::thread::sleep(Duration::from_millis(1)),
            }
        }
        Ok(())
    }

    /// Discard all pending input and output and return to the state after
    /// creation, ready for a new stream. Frames you hold stay valid.
    pub fn reset(&mut self) -> Result<()> {
        self.output.eos_pending = false;
        self.input.shared.ctx.reset()
    }

    /// The format most recently reported by a
    /// [`DecoderEvent::FormatChanged`] event.
    pub fn frame_info(&self) -> Option<FrameInfo> {
        self.output.info
    }

    /// Split the decoder into halves that can be used on different threads.
    ///
    /// Typically one thread reads and sends packets, while another collects
    /// frames, with a blocking [`output_timeout`](DecoderBuilder::output_timeout).
    /// The decoder is destroyed when both halves are dropped.
    pub fn split(self) -> (DecoderInput, DecoderOutput) {
        (self.input, self.output)
    }
}

/// The input half of a [`Decoder`], from [`Decoder::split`].
pub struct DecoderInput {
    shared: Arc<Shared>,
}

impl DecoderInput {
    /// Offer a packet to the decoder. See [`Decoder::put_packet`].
    #[must_use = "the packet was not consumed if this returns Ok(false)"]
    pub fn put_packet(&mut self, packet: &Packet<'_>) -> Result<bool> {
        let ctx = &self.shared.ctx;
        let raw = packet.to_raw()?;
        let put = ctx
            .api()
            .decode_put_packet
            .ok_or(Error::mpp(sys::MPP_NOK, "decode_put_packet"))?;
        // SAFETY: the context is live, and `raw` is a valid packet. MPP
        // copies the packet's data before returning.
        let ret = unsafe { put(ctx.raw(), raw.0) };
        if ret == sys::MPP_ERR_BUFFER_FULL {
            return Ok(false);
        }
        check(ret, "decode_put_packet")?;
        Ok(true)
    }

    /// Like [`put_packet`](DecoderInput::put_packet), but retry until the
    /// packet is accepted, sleeping briefly between attempts.
    ///
    /// Only use this if another thread is draining the output half;
    /// otherwise it may wait forever.
    pub fn send_packet(&mut self, packet: &Packet<'_>) -> Result<()> {
        while !self.put_packet(packet)? {
            std::thread::sleep(Duration::from_millis(1));
        }
        Ok(())
    }
}

/// The output half of a [`Decoder`], from [`Decoder::split`].
pub struct DecoderOutput {
    shared: Arc<Shared>,
    output_format: Option<PixelFormat>,
    frame_buffers: Option<u32>,
    buffer_type: BufferType,
    output_timeout: Timeout,
    eos_pending: bool,
    info: Option<FrameInfo>,
}

/// An `MppFrame` deinitialized on drop, unless released.
struct RawFrame(sys::MppFrame);

impl Drop for RawFrame {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: we own the frame.
            unsafe {
                sys::mpp_frame_deinit(&mut self.0);
            }
        }
    }
}

impl DecoderOutput {
    /// Return the decoder's next output. See [`Decoder::next_event`].
    pub fn next_event(&mut self) -> Result<Option<DecoderEvent>> {
        if self.eos_pending {
            self.eos_pending = false;
            return Ok(Some(DecoderEvent::Eos));
        }
        let ctx = &self.shared.ctx;
        let get = ctx
            .api()
            .decode_get_frame
            .ok_or(Error::mpp(sys::MPP_NOK, "decode_get_frame"))?;
        loop {
            let mut raw = ptr::null_mut();
            // SAFETY: the context is live; `raw` is a valid out-pointer.
            let ret = unsafe { get(ctx.raw(), &mut raw) };
            if ret == sys::MPP_ERR_TIMEOUT {
                return Ok(None);
            }
            check(ret, "decode_get_frame")?;
            if raw.is_null() {
                return Ok(None);
            }
            // MPP gives us ownership of the frame.
            let mut frame = RawFrame(raw);

            // SAFETY: `raw` is a valid frame.
            let (info_change, eos, buffer) = unsafe {
                (
                    sys::mpp_frame_get_info_change(raw) != 0,
                    sys::mpp_frame_get_eos(raw) != 0,
                    sys::mpp_frame_get_buffer(raw),
                )
            };

            if info_change {
                // SAFETY: `raw` is a valid frame.
                let info = unsafe { FrameInfo::from_raw(raw) };
                self.handle_info_change(&info)?;
                self.info = Some(info);
                return Ok(Some(DecoderEvent::FormatChanged(info)));
            }

            if !buffer.is_null() {
                frame.0 = ptr::null_mut();
                // SAFETY: we own the frame; it has a buffer, which the
                // decoder won't write again until we release it.
                let owner: Arc<dyn Send + Sync> = self.shared.clone();
                let frame = unsafe { DecodedFrame::from_raw(raw, Some(owner)) };
                self.eos_pending = eos;
                return Ok(Some(DecoderEvent::Frame(frame)));
            }

            if eos {
                return Ok(Some(DecoderEvent::Eos));
            }
            // A frame with no picture and no flags carries nothing for us;
            // drop it and look for another.
        }
    }

    /// Like [`next_event`](DecoderOutput::next_event), but wait until an
    /// event arrives, sleeping briefly between polls if the decoder's
    /// output timeout is non-blocking.
    pub fn wait_event(&mut self) -> Result<DecoderEvent> {
        loop {
            if let Some(event) = self.next_event()? {
                return Ok(event);
            }
            if self.output_timeout == Timeout::NonBlocking {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }

    /// The format most recently reported by a
    /// [`DecoderEvent::FormatChanged`] event.
    pub fn frame_info(&self) -> Option<FrameInfo> {
        self.info
    }

    /// Configure frame buffers for a new stream format, then tell the
    /// decoder to continue. This follows MPP's `mpi_dec_test`.
    fn handle_info_change(&mut self, info: &FrameInfo) -> Result<()> {
        let ctx = &self.shared.ctx;

        // Compressed and tiled output need the layout spelled out.
        if let Some(fmt) = self.output_format.filter(|f| f.is_fbc() || f.is_tiled()) {
            let frame = RawFrame({
                let mut raw = ptr::null_mut();
                // SAFETY: `raw` is a valid out-pointer.
                check(unsafe { sys::mpp_frame_init(&mut raw) }, "mpp_frame_init")?;
                raw
            });
            // SAFETY: `frame.0` is a valid frame we own.
            unsafe {
                sys::mpp_frame_set_width(frame.0, info.width);
                sys::mpp_frame_set_height(frame.0, info.height);
                sys::mpp_frame_set_hor_stride(frame.0, info.hor_stride);
                sys::mpp_frame_set_ver_stride(frame.0, info.ver_stride);
                sys::mpp_frame_set_fmt(frame.0, fmt.0);
            }
            ctx.control(sys::MPP_DEC_SET_FRAME_INFO, frame.0)?;
        }

        if let Some(count) = self.frame_buffers {
            let mut group = self.shared.group.lock().unwrap_or_else(|e| e.into_inner());
            let group = match &mut *group {
                Some(group) => {
                    // Free idle buffers of the old size; buffers still held
                    // by frames are freed when released.
                    group.clear()?;
                    group
                }
                none => none.insert(BufferGroup::new(self.buffer_type, BufferFlags::NONE)?),
            };
            group.set_limit(info.buf_size, count)?;
            ctx.control(sys::MPP_DEC_SET_EXT_BUF_GROUP, group.as_raw())?;
        }

        ctx.control(sys::MPP_DEC_SET_INFO_CHANGE_READY, ptr::null_mut())
    }
}
