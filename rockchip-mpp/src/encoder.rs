//! Hardware video encoding.

use crate::buffer::{Buffer, BufferGroup, SharedBuffer, raw_size};
use crate::config::{CfgKind, CfgObject, ConfigValue, EncKey, Settings, Value};
use crate::context::{Context, Role};
use crate::error::{Error, Result, check};
use crate::frame::{DecodedFrame, FrameInfo};
use crate::keys::enc as keys;
use crate::packet::{EncodedPacket, RawPacket};
use crate::types::{CodingType, PixelFormat, Timeout};
use rockchip_mpp_sys as sys;
use std::ptr;

/// How the encoder allocates bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum RateControl {
    /// Constant bit rate: hold the bit rate within about ±6% of `bps`.
    Cbr {
        /// Target bits per second.
        bps: u32,
    },
    /// Variable bit rate: aim for `bps`, letting the rate vary between
    /// `min_bps` and `max_bps` with picture complexity. `None` bounds
    /// default to 1/16 and 17/16 of `bps`.
    Vbr {
        /// Target bits per second.
        bps: u32,
        /// Lowest allowed bits per second.
        min_bps: Option<u32>,
        /// Highest allowed bits per second.
        max_bps: Option<u32>,
    },
    /// Adaptive variable bit rate: like [`Vbr`](RateControl::Vbr), but
    /// spend fewer bits on static scenes, as for surveillance video.
    Avbr {
        /// Target bits per second.
        bps: u32,
        /// Lowest allowed bits per second.
        min_bps: Option<u32>,
        /// Highest allowed bits per second.
        max_bps: Option<u32>,
    },
    /// Encode every frame with the same quantizer, ignoring bit rate.
    /// H.264 and H.265 accept 0 (best) to 51; VP8 accepts 0 to 127.
    FixedQp {
        /// The quantization parameter.
        qp: i32,
    },
}

/// When the encoder emits stream headers (VPS/SPS/PPS).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HeaderMode {
    /// Only before the first frame. Use [`Encoder::headers`] to get them
    /// again, for example for a container's codec configuration.
    #[default]
    FirstFrame,
    /// Before every IDR frame, so decoders can join the stream at any
    /// keyframe. Use this for streaming.
    EachIdr,
}

/// Whether the encoder writes SEI user-data messages identifying MPP.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeiMode {
    /// No SEI messages.
    Disabled,
    /// One SEI message per sequence. This is MPP's default.
    OncePerSequence,
    /// An SEI message on each frame whose information changed.
    PerFrame,
}

/// H.264 profiles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum H264Profile {
    /// Baseline profile (66): no B-frames or CABAC.
    Baseline,
    /// Main profile (77).
    Main,
    /// High profile (100). This crate's default.
    High,
}

/// Settings for an [`Encoder`].
///
/// Build one with [`EncoderConfig::new`] and the builder methods, then pass
/// it to [`Encoder::new`]. The common settings have methods; everything else
/// MPP supports is available through [`set`](EncoderConfig::set) and the
/// [`keys::enc`](crate::keys::enc) module. Settings made with `set` are
/// applied last, overriding the others.
#[derive(Debug, Clone)]
pub struct EncoderConfig {
    coding: CodingType,
    width: u32,
    height: u32,
    hor_stride: Option<u32>,
    ver_stride: Option<u32>,
    format: PixelFormat,
    fps: (u32, u32),
    rate_control: Option<RateControl>,
    gop: Option<u32>,
    header_mode: HeaderMode,
    sei_mode: Option<SeiMode>,
    h264_profile: H264Profile,
    h264_level: u32,
    quality: Option<u32>,
    ivf: bool,
    settings: Settings,
}

impl EncoderConfig {
    /// Start a configuration for encoding `width`×`height` NV12 frames as
    /// `coding`, at 30 frames per second.
    ///
    /// The other defaults: input strides from
    /// [`default_strides`](EncoderConfig::default_strides); constant bit rate
    /// of about 0.1 bits per pixel per frame (6 Mb/s for 1080p30); a keyframe
    /// every two seconds; H.264 High profile, level 4.1; JPEG quality 80.
    pub fn new(coding: CodingType, width: u32, height: u32) -> Self {
        EncoderConfig {
            coding,
            width,
            height,
            hor_stride: None,
            ver_stride: None,
            format: PixelFormat::NV12,
            fps: (30, 1),
            rate_control: None,
            gop: None,
            header_mode: HeaderMode::default(),
            sei_mode: None,
            h264_profile: H264Profile::High,
            h264_level: 41,
            quality: None,
            ivf: false,
            settings: Settings::default(),
        }
    }

    /// Start a configuration whose input layout matches `info`, as reported
    /// by a decoder, for transcoding [`DecodedFrame`]s without copying.
    pub fn from_frame_info(coding: CodingType, info: &FrameInfo) -> Self {
        EncoderConfig::new(coding, info.width, info.height)
            .format(info.format)
            .strides(info.hor_stride, info.ver_stride)
    }

    /// Set the input pixel format. The default is [`PixelFormat::NV12`].
    ///
    /// RK3588 encoders accept NV12, NV21, I420, NV16, packed 4:2:2, and
    /// packed RGB formats, which they convert to YUV.
    pub fn format(mut self, format: PixelFormat) -> Self {
        self.format = format;
        self
    }

    /// Set the input strides: bytes from one row of the first plane to the
    /// next, and rows (including padding) in the first plane.
    pub fn strides(mut self, hor_stride: u32, ver_stride: u32) -> Self {
        self.hor_stride = Some(hor_stride);
        self.ver_stride = Some(ver_stride);
        self
    }

    /// Return the strides used if none are set: the width rounded up to a
    /// multiple of 16 (times the bytes per pixel for packed formats), and
    /// the height rounded up to a multiple of 16.
    pub fn default_strides(&self) -> (u32, u32) {
        let hor = match self.format.packed_bytes_per_pixel() {
            Some(bpp) => self.width.next_multiple_of(8) * bpp as u32,
            None => self.width.next_multiple_of(16),
        };
        (hor, self.height.next_multiple_of(16))
    }

    /// Set the frame rate, as a fraction: `fps(30000, 1001)` for 29.97.
    pub fn fps(mut self, num: u32, den: u32) -> Self {
        self.fps = (num, den.max(1));
        self
    }

    /// Set the rate control mode.
    pub fn rate_control(mut self, rc: RateControl) -> Self {
        self.rate_control = Some(rc);
        self
    }

    /// Set the distance between keyframes, in frames. Zero means only the
    /// first frame is a keyframe.
    pub fn gop(mut self, frames: u32) -> Self {
        self.gop = Some(frames);
        self
    }

    /// Choose when to emit stream headers.
    pub fn header_mode(mut self, mode: HeaderMode) -> Self {
        self.header_mode = mode;
        self
    }

    /// Choose whether to write SEI messages identifying MPP.
    pub fn sei_mode(mut self, mode: SeiMode) -> Self {
        self.sei_mode = Some(mode);
        self
    }

    /// Set the H.264 profile and level (`level_idc`: 41 for level 4.1).
    pub fn h264_profile(mut self, profile: H264Profile, level: u32) -> Self {
        self.h264_profile = profile;
        self.h264_level = level;
        self
    }

    /// Set the JPEG quality factor, from 1 (worst) to 99 (best). The
    /// default is 80.
    ///
    /// This takes effect only with fixed-QP rate control, which is the
    /// default for JPEG. If you choose a bit rate with
    /// [`rate_control`](Self::rate_control), MPP picks each frame's quality
    /// itself to meet it, and ignores this setting.
    pub fn quality(mut self, q: u32) -> Self {
        self.quality = Some(q.clamp(1, 99));
        self
    }

    /// For VP8, choose whether to wrap the output in an IVF container: a
    /// 32-byte file header before the first frame, and a 12-byte header
    /// before each frame. Off by default, so each packet is one raw VP8
    /// frame, as decoders and WebM muxers expect.
    pub fn ivf_framing(mut self, ivf: bool) -> Self {
        self.ivf = ivf;
        self
    }

    /// Set any encoder configuration field.
    ///
    /// See the [`keys::enc`](crate::keys::enc) module for the full list.
    pub fn set<T: ConfigValue>(mut self, key: EncKey<T>, value: T) -> Self {
        self.settings.push(key.name_cstr(), value.into_value());
        self
    }

    /// Translate this configuration into MPP settings, following MPP's
    /// `mpi_enc_test`.
    fn to_settings(&self) -> Result<Settings> {
        fn i(v: u32, what: &'static str) -> Result<Value> {
            i32::try_from(v)
                .map(Value::I32)
                .map_err(|_| Error::InvalidArgument(what))
        }
        if self.width == 0 || self.height == 0 {
            return Err(Error::InvalidArgument("zero width or height"));
        }
        let (def_hor, def_ver) = self.default_strides();
        let mut s = Settings::default();
        let mut set = |key: EncKey<i32>, v: Value| s.push(key.name_cstr(), v);

        set(keys::PREP_WIDTH, i(self.width, "width")?);
        set(keys::PREP_HEIGHT, i(self.height, "height")?);
        set(
            keys::PREP_HOR_STRIDE,
            i(self.hor_stride.unwrap_or(def_hor), "stride")?,
        );
        set(
            keys::PREP_VER_STRIDE,
            i(self.ver_stride.unwrap_or(def_ver), "stride")?,
        );
        set(keys::PREP_FORMAT, Value::I32(self.format.0 as i32));

        let (num, den) = (i(self.fps.0, "fps")?, i(self.fps.1, "fps")?);
        set(keys::RC_FPS_IN_FLEX, Value::I32(0));
        set(keys::RC_FPS_IN_NUM, num);
        set(keys::RC_FPS_IN_DENOM, den);
        set(keys::RC_FPS_OUT_FLEX, Value::I32(0));
        set(keys::RC_FPS_OUT_NUM, num);
        set(keys::RC_FPS_OUT_DENOM, den);
        let fps = (self.fps.0 / self.fps.1).max(1);
        set(keys::RC_GOP, i(self.gop.unwrap_or(fps * 2), "gop")?);

        let rc = self.rate_control.unwrap_or_else(|| {
            let pixels = self.width as u64 * self.height as u64;
            let bps = (pixels * fps as u64 / 10).clamp(64_000, i32::MAX as u64) as u32;
            if self.coding == CodingType::Mjpeg {
                RateControl::FixedQp { qp: 0 }
            } else {
                RateControl::Cbr { bps }
            }
        });
        let bounds = |bps: u32, min: Option<u32>, max: Option<u32>, lo: u64| {
            let max = max.unwrap_or((bps as u64 * 17 / 16).min(i32::MAX as u64) as u32);
            let min = min.unwrap_or((bps as u64 * lo / 16) as u32);
            (bps, min, max)
        };
        let (mode, bps) = match rc {
            RateControl::Cbr { bps } => {
                (sys::MPP_ENC_RC_MODE_CBR, Some(bounds(bps, None, None, 15)))
            }
            RateControl::Vbr {
                bps,
                min_bps,
                max_bps,
            } => (
                sys::MPP_ENC_RC_MODE_VBR,
                Some(bounds(bps, min_bps, max_bps, 1)),
            ),
            RateControl::Avbr {
                bps,
                min_bps,
                max_bps,
            } => (
                sys::MPP_ENC_RC_MODE_AVBR,
                Some(bounds(bps, min_bps, max_bps, 1)),
            ),
            RateControl::FixedQp { .. } => (sys::MPP_ENC_RC_MODE_FIXQP, None),
        };
        set(keys::RC_MODE, Value::I32(mode as i32));
        if let Some((target, min, max)) = bps {
            set(keys::RC_BPS_TARGET, i(target, "bit rate")?);
            set(keys::RC_BPS_MIN, i(min, "bit rate")?);
            set(keys::RC_BPS_MAX, i(max, "bit rate")?);
        }

        match self.coding {
            CodingType::H264 | CodingType::H265 => {
                let qp = |v: i32| Value::I32(v);
                let (init, min, max, min_i, max_i, ip, fmin, fmax) = match rc {
                    RateControl::FixedQp { qp } => (qp, qp, qp, qp, qp, 0, qp, qp),
                    _ => (-1, 10, 51, 10, 51, 2, 10, 45),
                };
                set(keys::RC_QP_INIT, qp(init));
                set(keys::RC_QP_MIN, qp(min));
                set(keys::RC_QP_MAX, qp(max));
                set(keys::RC_QP_MIN_I, qp(min_i));
                set(keys::RC_QP_MAX_I, qp(max_i));
                set(keys::RC_QP_IP, qp(ip));
                set(keys::RC_FQP_MIN_I, qp(fmin));
                set(keys::RC_FQP_MAX_I, qp(fmax));
                set(keys::RC_FQP_MIN_P, qp(fmin));
                set(keys::RC_FQP_MAX_P, qp(fmax));
            }
            CodingType::Vp8 => {
                let (init, min, max) = match rc {
                    RateControl::FixedQp { qp } => (qp, qp, qp),
                    _ => (40, 0, 127),
                };
                set(keys::RC_QP_INIT, Value::I32(init));
                set(keys::RC_QP_MIN, Value::I32(min));
                set(keys::RC_QP_MAX, Value::I32(max));
                set(keys::RC_QP_MIN_I, Value::I32(min));
                set(keys::RC_QP_MAX_I, Value::I32(max));
                set(keys::RC_QP_IP, Value::I32(6));
                set(keys::VP8_DISABLE_IVF, Value::I32(!self.ivf as i32));
            }
            CodingType::Mjpeg => {
                set(
                    keys::JPEG_Q_FACTOR,
                    i(self.quality.unwrap_or(80), "quality")?,
                );
                set(keys::JPEG_QF_MAX, Value::I32(99));
                set(keys::JPEG_QF_MIN, Value::I32(1));
            }
            _ => {}
        }

        if self.coding == CodingType::H264 {
            let profile = match self.h264_profile {
                H264Profile::Baseline => 66,
                H264Profile::Main => 77,
                H264Profile::High => 100,
            };
            let high = self.h264_profile == H264Profile::High;
            let cabac = self.h264_profile != H264Profile::Baseline;
            set(keys::H264_PROFILE, Value::I32(profile));
            set(keys::H264_LEVEL, i(self.h264_level, "level")?);
            set(keys::H264_CABAC_EN, Value::I32(cabac as i32));
            set(keys::H264_CABAC_IDC, Value::I32(0));
            set(keys::H264_TRANS8X8, Value::I32(high as i32));
        }

        for &(name, value) in self.settings.iter() {
            s.push(name, value);
        }
        Ok(s)
    }
}

/// The input frame layout an [`Encoder`] expects.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct InputLayout {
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
}

impl InputLayout {
    /// Return the number of bytes an input buffer needs, or `None` for
    /// formats without a known linear layout (such as compressed formats).
    pub fn frame_size(&self) -> Option<usize> {
        let stride = match self.format.packed_bytes_per_pixel() {
            // MPP's stride is in bytes for packed formats, but be generous
            // in case someone passed a stride in pixels.
            Some(bpp) => (self.hor_stride as usize).max(self.width as usize * bpp),
            None => self.hor_stride as usize,
        };
        self.format
            .plane_layout(stride, self.ver_stride as usize)
            .map(|l| l.size())
    }

    /// Copy a tightly packed image (rows `width` pixels long, planes
    /// back to back, as in a raw `.yuv` file) into `dst`, inserting the
    /// stride padding this layout requires.
    pub fn copy_from_packed(&self, src: &[u8], dst: &mut Buffer) -> Result<()> {
        let Some(layout) = self
            .format
            .plane_layout(self.hor_stride as usize, self.ver_stride as usize)
        else {
            return Err(Error::UnsupportedFormat(self.format));
        };
        let (w, h) = (self.width as usize, self.height as usize);
        let luma_row = self.format.packed_bytes_per_pixel().unwrap_or(1) * w;
        let first = layout.planes()[0];
        let mut map = dst.map_mut()?;
        if map.len() < layout.size() {
            return Err(Error::BufferTooSmall {
                required: layout.size(),
                actual: map.len(),
            });
        }
        let mut pos = 0;
        for p in layout.planes() {
            let row_bytes = (luma_row * p.stride).div_ceil(first.stride);
            let rows = (h * p.rows).div_ceil(first.rows);
            for y in 0..rows {
                let row = src
                    .get(pos..pos + row_bytes)
                    .ok_or(Error::InvalidArgument("source image too short"))?;
                let off = p.offset + y * p.stride;
                map[off..off + row_bytes].copy_from_slice(row);
                pos += row_bytes;
            }
        }
        Ok(())
    }
}

/// A frame to encode: a buffer holding the pixels, and per-frame settings.
#[derive(Debug, Clone, Copy)]
pub struct InputFrame<'a> {
    source: Source<'a>,
    pts: i64,
    dts: i64,
}

#[derive(Debug, Clone, Copy)]
enum Source<'a> {
    Buffer(&'a Buffer),
    Shared(&'a SharedBuffer),
    Decoded(&'a DecodedFrame),
}

impl<'a> InputFrame<'a> {
    /// Encode the contents of `buffer`, laid out as the encoder's
    /// [`input_layout`](Encoder::input_layout) describes.
    pub fn new(buffer: &'a Buffer) -> Self {
        Self::with_source(Source::Buffer(buffer))
    }

    /// Encode the contents of a shared buffer.
    pub fn from_shared(buffer: &'a SharedBuffer) -> Self {
        Self::with_source(Source::Shared(buffer))
    }

    /// Encode a decoded frame without copying it, keeping its timestamps.
    ///
    /// The encoder's input layout must match the frame's; build the
    /// encoder with [`EncoderConfig::from_frame_info`].
    pub fn from_decoded(frame: &'a DecodedFrame) -> Self {
        let mut f = Self::with_source(Source::Decoded(frame));
        f.pts = frame.pts();
        f.dts = frame.dts();
        f
    }

    fn with_source(source: Source<'a>) -> Self {
        InputFrame {
            source,
            pts: 0,
            dts: 0,
        }
    }

    /// Set the presentation timestamp, which the encoder copies to its
    /// output packets.
    pub fn with_pts(mut self, pts: i64) -> Self {
        self.pts = pts;
        self
    }

    /// Set the decode timestamp.
    pub fn with_dts(mut self, dts: i64) -> Self {
        self.dts = dts;
        self
    }

    fn raw_buffer(&self) -> sys::MppBuffer {
        match self.source {
            Source::Buffer(b) => b.as_raw(),
            Source::Shared(b) => b.as_raw(),
            Source::Decoded(f) => unsafe { sys::mpp_frame_get_buffer(f.as_raw()) },
        }
    }
}

impl<'a> From<&'a Buffer> for InputFrame<'a> {
    fn from(b: &'a Buffer) -> Self {
        InputFrame::new(b)
    }
}

impl<'a> From<&'a SharedBuffer> for InputFrame<'a> {
    fn from(b: &'a SharedBuffer) -> Self {
        InputFrame::from_shared(b)
    }
}

impl<'a> From<&'a DecodedFrame> for InputFrame<'a> {
    fn from(f: &'a DecodedFrame) -> Self {
        InputFrame::from_decoded(f)
    }
}

/// A hardware video encoder.
///
/// The encoder works synchronously: [`encode`](Encoder::encode) returns
/// once the hardware has finished the frame, with the resulting packets. So
/// the input buffer is only borrowed for the call, and you can refill it
/// immediately. To keep the hardware busy, run several encoders on separate
/// threads; the RK3588 has two encoder cores.
///
/// ```no_run
/// use rockchip_mpp::{BufferGroup, CodingType, Encoder, EncoderConfig, InputFrame};
///
/// let config = EncoderConfig::new(CodingType::H264, 1920, 1080).fps(30, 1);
/// let mut encoder = Encoder::new(&config)?;
/// let group = BufferGroup::new_cached()?;
/// let mut frame = encoder.alloc_input(&group)?;
/// let mut out = encoder.headers()?;
/// for n in 0..300 {
///     frame.map_mut()?.fill(n as u8); // fill in an image
///     for packet in encoder.encode(InputFrame::new(&frame).with_pts(n))? {
///         out.extend_from_slice(&packet);
///     }
/// }
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
///
/// # Encoding a still JPEG
///
/// Each frame of a Motion JPEG stream is a complete JPEG file, so to encode
/// a single image, encode one frame with [`CodingType::Mjpeg`]:
///
/// ```no_run
/// use rockchip_mpp::{BufferGroup, CodingType, Encoder, EncoderConfig};
///
/// # let (width, height, nv12) = (640, 480, vec![0u8; 640 * 480 * 3 / 2]);
/// let config = EncoderConfig::new(CodingType::Mjpeg, width, height).quality(90);
/// let mut encoder = Encoder::new(&config)?;
/// let group = BufferGroup::new_cached()?;
/// let mut input = encoder.alloc_input(&group)?;
/// // `nv12` holds a tightly packed NV12 image; this adds the stride padding.
/// encoder.input_layout().copy_from_packed(&nv12, &mut input)?;
/// let mut jpeg = Vec::new();
/// for packet in encoder.encode(&input)? {
///     jpeg.extend_from_slice(&packet);
/// }
/// std::fs::write("image.jpg", jpeg)?;
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
///
/// The output is a baseline JPEG, with no EXIF data or color profile. To
/// encode many images of the same size, reuse the encoder. Leave the rate
/// control at its default, or [`quality`](EncoderConfig::quality) has no
/// effect.
pub struct Encoder {
    ctx: Context,
    coding: CodingType,
    layout: InputLayout,
    strip_ivf: bool,
    poisoned: bool,
}

impl Encoder {
    /// Create an encoder.
    pub fn new(config: &EncoderConfig) -> Result<Self> {
        // A blocking input timeout makes MPP encode synchronously: each
        // `encode_put_frame` returns only after the hardware has finished
        // with the frame. `encode` relies on this to borrow its input.
        let ctx = Context::new(
            Role::Encoder,
            config.coding,
            Some(Timeout::Blocking),
            Some(Timeout::NonBlocking),
            |_| Ok(()),
        )?;
        let mut enc = Encoder {
            ctx,
            coding: config.coding,
            layout: InputLayout {
                width: 0,
                height: 0,
                hor_stride: 0,
                ver_stride: 0,
                format: PixelFormat::NV12,
            },
            strip_ivf: false,
            poisoned: false,
        };
        enc.reconfigure(config)?;
        Ok(enc)
    }

    /// Apply a new configuration, for example to change the bit rate.
    ///
    /// The codec can't change. Changing the input layout or rate control
    /// mode takes effect at the next frame, which may be encoded as a
    /// keyframe.
    pub fn reconfigure(&mut self, config: &EncoderConfig) -> Result<()> {
        if config.coding != self.coding {
            return Err(Error::InvalidArgument("cannot change an encoder's codec"));
        }
        self.apply(&config.to_settings()?)?;
        self.strip_ivf = self.coding == CodingType::Vp8 && !config.ivf;

        let mode = match config.header_mode {
            HeaderMode::FirstFrame => sys::MPP_ENC_HEADER_MODE_DEFAULT,
            HeaderMode::EachIdr => sys::MPP_ENC_HEADER_MODE_EACH_IDR,
        };
        let mut mode: sys::MppEncHeaderMode = mode;
        self.ctx
            .control(sys::MPP_ENC_SET_HEADER_MODE, (&raw mut mode).cast())?;

        if let Some(sei) = config.sei_mode {
            let mut sei: sys::MppEncSeiMode = match sei {
                SeiMode::Disabled => sys::MPP_ENC_SEI_MODE_DISABLE,
                SeiMode::OncePerSequence => sys::MPP_ENC_SEI_MODE_ONE_SEQ,
                SeiMode::PerFrame => sys::MPP_ENC_SEI_MODE_ONE_FRAME,
            };
            self.ctx
                .control(sys::MPP_ENC_SET_SEI_CFG, (&raw mut sei).cast())?;
        }
        Ok(())
    }

    /// Change one configuration field.
    pub fn set<T: ConfigValue>(&mut self, key: EncKey<T>, value: T) -> Result<()> {
        let mut s = Settings::default();
        s.push(key.name_cstr(), value.into_value());
        self.apply(&s)
    }

    /// Read the encoder's configuration, apply `settings`, write it back,
    /// and refresh the cached input layout.
    fn apply(&mut self, settings: &Settings) -> Result<()> {
        let mut cfg = CfgObject::new(CfgKind::Enc)?;
        self.ctx.control(sys::MPP_ENC_GET_CFG, cfg.raw())?;
        cfg.apply(settings)?;
        self.ctx.control(sys::MPP_ENC_SET_CFG, cfg.raw())?;

        // Read the layout back from the encoder rather than trusting our own
        // settings, so that `encode`'s bounds check reflects what the
        // hardware will actually read.
        let cfg = CfgObject::new(CfgKind::Enc)?;
        self.ctx.control(sys::MPP_ENC_GET_CFG, cfg.raw())?;
        let get = |key| cfg.get_i32(key).map(|v| v.max(0) as u32);
        self.layout = InputLayout {
            width: get(keys::PREP_WIDTH)?,
            height: get(keys::PREP_HEIGHT)?,
            hor_stride: get(keys::PREP_HOR_STRIDE)?,
            ver_stride: get(keys::PREP_VER_STRIDE)?,
            format: PixelFormat(get(keys::PREP_FORMAT)?),
        };
        Ok(())
    }

    /// The codec this encoder produces.
    pub fn coding(&self) -> CodingType {
        self.coding
    }

    /// The input frame layout the encoder expects.
    pub fn input_layout(&self) -> InputLayout {
        self.layout
    }

    /// Allocate a buffer from `group` big enough for one input frame.
    ///
    /// The buffer may be a reused one, holding an earlier frame; see
    /// [`BufferGroup::alloc`].
    pub fn alloc_input(&self, group: &BufferGroup) -> Result<Buffer> {
        let size = self
            .layout
            .frame_size()
            .ok_or(Error::UnsupportedFormat(self.layout.format))?;
        group.alloc(size)
    }

    /// Return the stream headers (H.264 SPS/PPS, H.265 VPS/SPS/PPS) as Annex
    /// B NAL units, for a container's codec configuration or to prefix a
    /// stream. Other codecs return an empty vector.
    pub fn headers(&mut self) -> Result<Vec<u8>> {
        if !matches!(self.coding, CodingType::H264 | CodingType::H265) {
            return Ok(Vec::new());
        }
        // MPP copies its header packet into ours without a bounds check. Its
        // header packet is a fixed 4 KiB (`mpp_enc_init_v2`), so give it that
        // much room.
        const MPP_HDR_BUF_SIZE: usize = 4096;
        let mut out = vec![0u8; MPP_HDR_BUF_SIZE];
        let mut raw = ptr::null_mut();
        // SAFETY: `raw` is a valid out-pointer; the packet refers to `out`,
        // which outlives it.
        check(
            unsafe { sys::mpp_packet_init(&mut raw, out.as_mut_ptr().cast(), out.len()) },
            "mpp_packet_init",
        )?;
        let pkt = RawPacket(raw);
        // SAFETY: `pkt.0` is a valid packet we own.
        unsafe { sys::mpp_packet_set_length(pkt.0, 0) };
        self.ctx.control(sys::MPP_ENC_GET_HDR_SYNC, pkt.0)?;
        // SAFETY: as above.
        let len = unsafe { sys::mpp_packet_get_length(pkt.0) };
        drop(pkt);
        out.truncate(len.min(MPP_HDR_BUF_SIZE));
        Ok(out)
    }

    /// Make the next frame an IDR (key) frame.
    pub fn request_keyframe(&mut self) -> Result<()> {
        self.ctx
            .control(sys::MPP_ENC_SET_IDR_FRAME, ptr::null_mut())
    }

    /// Encode one frame, and return the packets it produced.
    ///
    /// Normally this is one packet per frame; slice splitting
    /// (`keys::enc::SPLIT_*`) can produce several, and rate control that
    /// drops frames can produce none. This blocks until the hardware is
    /// done.
    ///
    /// If MPP reports an error while queueing the frame, it may still be
    /// using it, so the encoder leaks the frame's buffer reference and
    /// refuses all further calls to `encode`. The input buffer stays
    /// allocated; your handle to it remains valid, but avoid writing to it
    /// again.
    pub fn encode<'a>(&mut self, frame: impl Into<InputFrame<'a>>) -> Result<Vec<EncodedPacket>> {
        if self.poisoned {
            return Err(Error::InvalidArgument(
                "encoder unusable after an earlier encode_put_frame failure",
            ));
        }
        let frame = frame.into();
        let layout = self.layout;
        let buffer = frame.raw_buffer();
        if buffer.is_null() {
            return Err(Error::InvalidArgument("decoded frame has no buffer"));
        }

        // Make sure the hardware won't read past the end of the buffer.
        // SAFETY: the input holds a reference to the buffer.
        let size = unsafe { raw_size(buffer) };
        match (layout.frame_size(), frame.source) {
            (Some(required), _) => {
                if size < required {
                    return Err(Error::BufferTooSmall {
                        required,
                        actual: size,
                    });
                }
            }
            // We can't compute the size of compressed formats, but a decoded
            // frame with the same layout came from a buffer sized for it.
            (None, Source::Decoded(f))
                if f.format() == layout.format
                    && f.width() == layout.width
                    && f.height() == layout.height
                    && f.hor_stride() == layout.hor_stride
                    && f.ver_stride() == layout.ver_stride => {}
            (None, _) => return Err(Error::UnsupportedFormat(layout.format)),
        }

        // Describe the frame to MPP.
        let mut raw = ptr::null_mut();
        // SAFETY: `raw` is a valid out-pointer.
        check(unsafe { sys::mpp_frame_init(&mut raw) }, "mpp_frame_init")?;
        struct OwnedFrame(sys::MppFrame);
        impl Drop for OwnedFrame {
            fn drop(&mut self) {
                // SAFETY: we own the frame; this releases its buffer reference.
                unsafe { sys::mpp_frame_deinit(&mut self.0) };
            }
        }
        let mpp_frame = OwnedFrame(raw);
        // SAFETY: `raw` is a valid frame we own; setting the buffer adds a
        // reference to it, released when `mpp_frame` is dropped.
        unsafe {
            sys::mpp_frame_set_width(raw, layout.width);
            sys::mpp_frame_set_height(raw, layout.height);
            sys::mpp_frame_set_hor_stride(raw, layout.hor_stride);
            sys::mpp_frame_set_ver_stride(raw, layout.ver_stride);
            sys::mpp_frame_set_fmt(raw, layout.format.0);
            sys::mpp_frame_set_pts(raw, frame.pts);
            sys::mpp_frame_set_dts(raw, frame.dts);
            sys::mpp_frame_set_eos(raw, 0);
            if let Source::Decoded(f) = frame.source {
                let src = f.as_raw();
                sys::mpp_frame_set_offset_x(raw, sys::mpp_frame_get_offset_x(src));
                sys::mpp_frame_set_offset_y(raw, sys::mpp_frame_get_offset_y(src));
                sys::mpp_frame_set_fbc_hdr_stride(raw, sys::mpp_frame_get_fbc_hdr_stride(src));
            }
            sys::mpp_frame_set_buffer(raw, buffer);
        }

        let put = self
            .ctx
            .api()
            .encode_put_frame
            .ok_or(Error::mpp(sys::MPP_NOK, "encode_put_frame"))?;
        // SAFETY: the context is live and the frame is valid. Because the
        // input timeout is blocking, MPP has finished reading the buffer and
        // dropped its references to the frame when this returns successfully.
        let ret = unsafe { put(self.ctx.raw(), raw) };
        if ret < 0 {
            // MPP's blocking poll waits on its condition variable only once,
            // so `encode_put_frame` can fail while the encoder thread still
            // holds the frame and the hardware is reading its buffer. Leak
            // the frame (and with it a reference to the buffer, so the
            // memory stays allocated), and refuse further use.
            std::mem::forget(mpp_frame);
            self.poisoned = true;
            return Err(Error::mpp(ret, "encode_put_frame"));
        }
        drop(mpp_frame);

        // Everything the frame produced is already queued.
        let get = self
            .ctx
            .api()
            .encode_get_packet
            .ok_or(Error::mpp(sys::MPP_NOK, "encode_get_packet"))?;
        let mut packets = Vec::with_capacity(1);
        loop {
            let mut pkt = ptr::null_mut();
            // SAFETY: the context is live; `pkt` is a valid out-pointer.
            check(
                unsafe { get(self.ctx.raw(), &mut pkt) },
                "encode_get_packet",
            )?;
            if pkt.is_null() {
                break;
            }
            // SAFETY: MPP gives us the packet, whose buffer it no longer
            // writes.
            let mut pkt = unsafe { EncodedPacket::from_raw(pkt) };
            if self.strip_ivf {
                pkt.strip_ivf();
            }
            let end = pkt.is_end_of_frame();
            packets.push(pkt);
            if end {
                break;
            }
        }
        Ok(packets)
    }
}
