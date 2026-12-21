//! Basic value types: codecs, pixel formats, color metadata, and timeouts.

use crate::{Error, Result};
use rockchip_mpp_sys as sys;
use std::fmt;
use std::time::Duration;

/// A compressed video format.
///
/// Which codecs work depends on the SoC and how MPP was built; use
/// [`is_supported`](crate::is_supported) to check. On the RK3588, MPP decodes
/// H.264, H.265, VP9, AV1, MPEG-2/4, H.263, VP8, AVS2 and JPEG, and encodes
/// H.264, H.265, VP8 and JPEG.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum CodingType {
    /// H.264 / AVC.
    H264,
    /// H.265 / HEVC.
    H265,
    /// VP8.
    Vp8,
    /// VP9.
    Vp9,
    /// AV1.
    Av1,
    /// Motion JPEG, or single JPEG images.
    Mjpeg,
    /// MPEG-2 / H.262.
    Mpeg2,
    /// MPEG-4 Part 2.
    Mpeg4,
    /// H.263.
    H263,
    /// Sorenson H.263 (FLV1).
    Flv1,
    /// AVS.
    Avs,
    /// AVS+.
    AvsPlus,
    /// AVS2.
    Avs2,
}

impl CodingType {
    /// Return MPP's `MppCodingType` value for this codec.
    pub fn to_raw(self) -> sys::MppCodingType {
        use CodingType::*;
        match self {
            H264 => sys::MPP_VIDEO_CodingAVC,
            H265 => sys::MPP_VIDEO_CodingHEVC,
            Vp8 => sys::MPP_VIDEO_CodingVP8,
            Vp9 => sys::MPP_VIDEO_CodingVP9,
            Av1 => sys::MPP_VIDEO_CodingAV1,
            Mjpeg => sys::MPP_VIDEO_CodingMJPEG,
            Mpeg2 => sys::MPP_VIDEO_CodingMPEG2,
            Mpeg4 => sys::MPP_VIDEO_CodingMPEG4,
            H263 => sys::MPP_VIDEO_CodingH263,
            Flv1 => sys::MPP_VIDEO_CodingFLV1,
            Avs => sys::MPP_VIDEO_CodingAVS,
            AvsPlus => sys::MPP_VIDEO_CodingAVSPLUS,
            Avs2 => sys::MPP_VIDEO_CodingAVS2,
        }
    }

    /// Return the codec for an `MppCodingType` value, if this crate knows it.
    pub fn from_raw(raw: sys::MppCodingType) -> Option<Self> {
        use CodingType::*;
        Some(match raw {
            sys::MPP_VIDEO_CodingAVC => H264,
            sys::MPP_VIDEO_CodingHEVC => H265,
            sys::MPP_VIDEO_CodingVP8 => Vp8,
            sys::MPP_VIDEO_CodingVP9 => Vp9,
            sys::MPP_VIDEO_CodingAV1 => Av1,
            sys::MPP_VIDEO_CodingMJPEG => Mjpeg,
            sys::MPP_VIDEO_CodingMPEG2 => Mpeg2,
            sys::MPP_VIDEO_CodingMPEG4 => Mpeg4,
            sys::MPP_VIDEO_CodingH263 => H263,
            sys::MPP_VIDEO_CodingFLV1 => Flv1,
            sys::MPP_VIDEO_CodingAVS => Avs,
            sys::MPP_VIDEO_CodingAVSPLUS => AvsPlus,
            sys::MPP_VIDEO_CodingAVS2 => Avs2,
            _ => return None,
        })
    }

    /// All the codecs this crate knows about.
    pub const ALL: &'static [CodingType] = &[
        CodingType::H264,
        CodingType::H265,
        CodingType::Vp8,
        CodingType::Vp9,
        CodingType::Av1,
        CodingType::Mjpeg,
        CodingType::Mpeg2,
        CodingType::Mpeg4,
        CodingType::H263,
        CodingType::Flv1,
        CodingType::Avs,
        CodingType::AvsPlus,
        CodingType::Avs2,
    ];
}

/// How long a blocking MPP call may wait.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Timeout {
    /// Return immediately if the operation can't proceed.
    #[default]
    NonBlocking,
    /// Wait indefinitely.
    Blocking,
    /// Wait up to the given number of milliseconds. MPP allows at most 8000.
    Millis(u16),
}

impl Timeout {
    /// The longest finite timeout MPP accepts.
    pub const MAX: Duration = Duration::from_millis(sys::MPP_POLL_MAX as u64);

    /// Convert a [`Duration`] to a timeout, or fail if it exceeds [`Timeout::MAX`].
    pub fn from_duration(d: Duration) -> Result<Self> {
        if d > Self::MAX {
            return Err(Error::InvalidArgument("timeout longer than 8 seconds"));
        }
        Ok(match d.as_millis() {
            0 => Timeout::NonBlocking,
            ms => Timeout::Millis(ms as u16),
        })
    }

    pub(crate) fn to_raw(self) -> Result<sys::MppPollType> {
        Ok(match self {
            Timeout::NonBlocking => sys::MPP_POLL_NON_BLOCK,
            Timeout::Blocking => sys::MPP_POLL_BLOCK,
            Timeout::Millis(ms) if (ms as i32) <= sys::MPP_POLL_MAX => ms as i32,
            Timeout::Millis(_) => {
                return Err(Error::InvalidArgument("timeout longer than 8000 ms"));
            }
        })
    }
}

/// A rational number, such as a sample aspect ratio.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Rational {
    /// Numerator.
    pub num: i32,
    /// Denominator.
    pub den: i32,
}

/// A pixel format: MPP's `MppFrameFormat`.
///
/// The low 20 bits select a base layout ([`PixelFormat::NV12`],
/// [`PixelFormat::RGB888`], ...). Higher bits are flags for frame buffer
/// compression ([`PixelFormat::FBC_AFBC_V2`], ...), HDR, tiling, and byte
/// order. Combine them with `|`, for example `PixelFormat::NV12 |
/// PixelFormat::FBC_AFBC_V2` to ask a decoder for AFBC output.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct PixelFormat(pub u32);

macro_rules! pixel_formats {
    ($($(#[$attr:meta])* $name:ident = $sys:ident;)*) => {
        impl PixelFormat {
            $( $(#[$attr])* pub const $name: PixelFormat = PixelFormat(sys::$sys); )*

            fn base_name(self) -> Option<&'static str> {
                match self.base() {
                    $( PixelFormat::$name => Some(stringify!($name)), )*
                    _ => None,
                }
            }
        }
    }
}

pixel_formats! {
    /// 8-bit 4:2:0 semi-planar, Y plane then interleaved UV (NV12).
    NV12 = MPP_FMT_YUV420SP;
    /// 10-bit 4:2:0 semi-planar, with samples packed tightly (four samples
    /// in five bytes). This is Rockchip's NV15 layout, not P010.
    NV12_10BIT = MPP_FMT_YUV420SP_10BIT;
    /// 8-bit 4:2:2 semi-planar, Y plane then interleaved UV (NV16).
    NV16 = MPP_FMT_YUV422SP;
    /// 10-bit 4:2:2 semi-planar, tightly packed.
    NV16_10BIT = MPP_FMT_YUV422SP_10BIT;
    /// 8-bit 4:2:0 planar: Y, then U, then V (I420).
    I420 = MPP_FMT_YUV420P;
    /// 8-bit 4:2:0 semi-planar with VU order (NV21).
    NV21 = MPP_FMT_YUV420SP_VU;
    /// 8-bit 4:2:2 planar.
    YUV422P = MPP_FMT_YUV422P;
    /// 8-bit 4:2:2 semi-planar with VU order (NV61).
    NV61 = MPP_FMT_YUV422SP_VU;
    /// Packed 4:2:2, YUYV byte order (YUY2).
    YUYV = MPP_FMT_YUV422_YUYV;
    /// Packed 4:2:2, YVYU byte order.
    YVYU = MPP_FMT_YUV422_YVYU;
    /// Packed 4:2:2, UYVY byte order.
    UYVY = MPP_FMT_YUV422_UYVY;
    /// Packed 4:2:2, VYUY byte order.
    VYUY = MPP_FMT_YUV422_VYUY;
    /// Luma only (grayscale).
    YUV400 = MPP_FMT_YUV400;
    /// 8-bit 4:4:0 semi-planar.
    YUV440SP = MPP_FMT_YUV440SP;
    /// 8-bit 4:1:1 semi-planar.
    YUV411SP = MPP_FMT_YUV411SP;
    /// 8-bit 4:4:4 semi-planar (NV24).
    NV24 = MPP_FMT_YUV444SP;
    /// 8-bit 4:4:4 planar.
    YUV444P = MPP_FMT_YUV444P;
    /// 10-bit 4:4:4 semi-planar, tightly packed.
    NV24_10BIT = MPP_FMT_YUV444SP_10BIT;
    /// 16-bit RGB 5:6:5.
    RGB565 = MPP_FMT_RGB565;
    /// 16-bit BGR 5:6:5.
    BGR565 = MPP_FMT_BGR565;
    /// 15-bit RGB.
    RGB555 = MPP_FMT_RGB555;
    /// 15-bit BGR.
    BGR555 = MPP_FMT_BGR555;
    /// 12-bit RGB.
    RGB444 = MPP_FMT_RGB444;
    /// 12-bit BGR.
    BGR444 = MPP_FMT_BGR444;
    /// 24-bit RGB, bytes R, G, B.
    RGB888 = MPP_FMT_RGB888;
    /// 24-bit BGR, bytes B, G, R.
    BGR888 = MPP_FMT_BGR888;
    /// 30-bit RGB in 32 bits.
    RGB101010 = MPP_FMT_RGB101010;
    /// 30-bit BGR in 32 bits.
    BGR101010 = MPP_FMT_BGR101010;
    /// 32-bit ARGB, bytes A, R, G, B.
    ARGB8888 = MPP_FMT_ARGB8888;
    /// 32-bit ABGR, bytes A, B, G, R.
    ABGR8888 = MPP_FMT_ABGR8888;
    /// 32-bit BGRA, bytes B, G, R, A.
    BGRA8888 = MPP_FMT_BGRA8888;
    /// 32-bit RGBA, bytes R, G, B, A.
    RGBA8888 = MPP_FMT_RGBA8888;
}

impl PixelFormat {
    /// Flag: ARM frame buffer compression, version 1.
    pub const FBC_AFBC_V1: PixelFormat = PixelFormat(sys::MPP_FRAME_FBC_AFBC_V1);
    /// Flag: ARM frame buffer compression, version 2. Rockchip's display
    /// controller can scan this out directly.
    pub const FBC_AFBC_V2: PixelFormat = PixelFormat(sys::MPP_FRAME_FBC_AFBC_V2);
    /// Flag: Rockchip frame buffer compression.
    pub const FBC_RKFBC: PixelFormat = PixelFormat(sys::MPP_FRAME_FBC_RKFBC);
    /// Flag: HDR content.
    pub const HDR: PixelFormat = PixelFormat(sys::MPP_FRAME_HDR);
    /// Flag: tiled layout.
    pub const TILE: PixelFormat = PixelFormat(sys::MPP_FRAME_TILE_FLAG);
    /// Flag: little-endian samples (for formats where byte order matters).
    pub const LE: PixelFormat = PixelFormat(sys::MPP_FRAME_FMT_LE_MASK);

    /// Return the format with all flags cleared.
    pub const fn base(self) -> PixelFormat {
        PixelFormat(self.0 & sys::MPP_FRAME_FMT_MASK)
    }

    /// Return true if all the bits of `flags` are set in `self`.
    pub const fn contains(self, flags: PixelFormat) -> bool {
        self.0 & flags.0 == flags.0
    }

    /// Return true for YUV formats.
    pub fn is_yuv(self) -> bool {
        self.0 & sys::MPP_FRAME_FMT_COLOR_MASK == sys::MPP_FRAME_FMT_YUV
            && self.base().0 < sys::MPP_FMT_YUV_BUTT
    }

    /// Return true for RGB formats.
    pub fn is_rgb(self) -> bool {
        self.0 & sys::MPP_FRAME_FMT_COLOR_MASK == sys::MPP_FRAME_FMT_RGB
            && self.base().0 < sys::MPP_FMT_RGB_BUTT
    }

    /// Return true if any frame buffer compression flag is set.
    pub const fn is_fbc(self) -> bool {
        self.0 & sys::MPP_FRAME_FBC_MASK != 0
    }

    /// Return true if the tiled-layout flag is set.
    pub const fn is_tiled(self) -> bool {
        self.0 & sys::MPP_FRAME_TILE_FLAG != 0
    }

    /// Return true for the tightly packed 10-bit YUV formats.
    pub fn is_10bit(self) -> bool {
        matches!(
            self.base(),
            PixelFormat::NV12_10BIT | PixelFormat::NV16_10BIT | PixelFormat::NV24_10BIT
        )
    }

    /// Return the plane geometry of a linear (uncompressed, untiled) format,
    /// given the stride of its first plane in bytes and its height in rows.
    ///
    /// Returns `None` for compressed or tiled formats, and for formats whose
    /// layout this crate doesn't know.
    pub fn plane_layout(self, hor_stride: usize, ver_stride: usize) -> Option<PlaneLayout> {
        if self.is_fbc() || self.is_tiled() {
            return None;
        }
        let (s, v) = (hor_stride, ver_stride);
        let mut layout = PlaneLayout {
            planes: [PlaneGeometry::default(); 3],
            count: 0,
        };
        let mut push = |stride: usize, rows: usize| {
            let offset = layout.planes[..layout.count]
                .iter()
                .map(|p| p.stride * p.rows)
                .sum();
            layout.planes[layout.count] = PlaneGeometry {
                offset,
                stride,
                rows,
            };
            layout.count += 1;
        };
        match self.base() {
            PixelFormat::NV12 | PixelFormat::NV21 | PixelFormat::NV12_10BIT => {
                push(s, v);
                push(s, v.div_ceil(2));
            }
            PixelFormat::NV16 | PixelFormat::NV61 | PixelFormat::NV16_10BIT => {
                push(s, v);
                push(s, v);
            }
            PixelFormat::NV24 | PixelFormat::NV24_10BIT => {
                push(s, v);
                push(s * 2, v);
            }
            PixelFormat::I420 => {
                push(s, v);
                push(s.div_ceil(2), v.div_ceil(2));
                push(s.div_ceil(2), v.div_ceil(2));
            }
            PixelFormat::YUV422P => {
                push(s, v);
                push(s.div_ceil(2), v);
                push(s.div_ceil(2), v);
            }
            PixelFormat::YUV444P => {
                push(s, v);
                push(s, v);
                push(s, v);
            }
            PixelFormat::YUV400 => push(s, v),
            f if f.packed_bytes_per_pixel().is_some() => push(s, v),
            _ => return None,
        }
        Some(layout)
    }

    /// For packed single-plane formats, return the bytes per pixel.
    pub(crate) fn packed_bytes_per_pixel(self) -> Option<usize> {
        Some(match self.base() {
            PixelFormat::YUYV | PixelFormat::YVYU | PixelFormat::UYVY | PixelFormat::VYUY => 2,
            PixelFormat::RGB565
            | PixelFormat::BGR565
            | PixelFormat::RGB555
            | PixelFormat::BGR555
            | PixelFormat::RGB444
            | PixelFormat::BGR444 => 2,
            PixelFormat::RGB888 | PixelFormat::BGR888 => 3,
            PixelFormat::RGB101010
            | PixelFormat::BGR101010
            | PixelFormat::ARGB8888
            | PixelFormat::ABGR8888
            | PixelFormat::BGRA8888
            | PixelFormat::RGBA8888 => 4,
            _ => return None,
        })
    }
}

impl std::ops::BitOr for PixelFormat {
    type Output = PixelFormat;
    fn bitor(self, rhs: PixelFormat) -> PixelFormat {
        PixelFormat(self.0 | rhs.0)
    }
}

impl fmt::Debug for PixelFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.base_name() {
            Some(name) => f.write_str(name)?,
            None => write!(f, "PixelFormat({:#x})", self.base().0)?,
        }
        let flags = [
            (PixelFormat::FBC_AFBC_V1, "AFBC_V1"),
            (PixelFormat::FBC_AFBC_V2, "AFBC_V2"),
            (PixelFormat::FBC_RKFBC, "RKFBC"),
            (PixelFormat::HDR, "HDR"),
            (PixelFormat::TILE, "TILE"),
            (PixelFormat::LE, "LE"),
        ];
        for (flag, name) in flags {
            if self.contains(flag) {
                write!(f, "|{name}")?;
            }
        }
        Ok(())
    }
}

/// The geometry of one plane of a linear image.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PlaneGeometry {
    /// Byte offset of the plane from the start of the buffer.
    pub offset: usize,
    /// Bytes from the start of one row to the start of the next.
    pub stride: usize,
    /// Number of rows, including padding rows.
    pub rows: usize,
}

/// The planes of a linear image, as returned by [`PixelFormat::plane_layout`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlaneLayout {
    planes: [PlaneGeometry; 3],
    count: usize,
}

impl PlaneLayout {
    /// The planes, in memory order.
    pub fn planes(&self) -> &[PlaneGeometry] {
        &self.planes[..self.count]
    }

    /// The total size of all planes in bytes.
    pub fn size(&self) -> usize {
        self.planes()
            .last()
            .map_or(0, |p| p.offset + p.stride * p.rows)
    }
}

macro_rules! raw_enum {
    (
        $(#[$attr:meta])*
        $name:ident: $raw:ty {
            $( $(#[$vattr:meta])* $variant:ident = $sys:ident, )*
        }
    ) => {
        $(#[$attr])*
        ///
        /// This wraps the raw MPP value, so it can hold values this crate
        /// doesn't name.
        #[derive(Clone, Copy, PartialEq, Eq, Hash)]
        pub struct $name(pub $raw);

        impl $name {
            $( $(#[$vattr])* pub const $variant: $name = $name(sys::$sys as $raw); )*
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                match *self {
                    $( $name::$variant => f.write_str(stringify!($variant)), )*
                    _ => write!(f, "{}({})", stringify!($name), self.0),
                }
            }
        }
    }
}

raw_enum! {
    /// The range of YUV sample values: MPP's `MppFrameColorRange`.
    ColorRange: u32 {
        /// Unspecified.
        UNSPECIFIED = MPP_FRAME_RANGE_UNSPECIFIED,
        /// Limited ("MPEG", "TV") range: 16..=235 for 8-bit luma.
        LIMITED = MPP_FRAME_RANGE_MPEG,
        /// Full ("JPEG", "PC") range: 0..=255 for 8-bit luma.
        FULL = MPP_FRAME_RANGE_JPEG,
    }
}

raw_enum! {
    /// Color primaries: MPP's `MppFrameColorPrimaries`, numbered as in
    /// ITU-T H.273.
    ColorPrimaries: u32 {
        /// BT.709 / sRGB.
        BT709 = MPP_FRAME_PRI_BT709,
        /// Unspecified.
        UNSPECIFIED = MPP_FRAME_PRI_UNSPECIFIED,
        /// BT.470 System M.
        BT470M = MPP_FRAME_PRI_BT470M,
        /// BT.470 System B/G, BT.601 625-line.
        BT470BG = MPP_FRAME_PRI_BT470BG,
        /// SMPTE 170M, BT.601 525-line.
        SMPTE170M = MPP_FRAME_PRI_SMPTE170M,
        /// SMPTE 240M.
        SMPTE240M = MPP_FRAME_PRI_SMPTE240M,
        /// Generic film.
        FILM = MPP_FRAME_PRI_FILM,
        /// BT.2020 / BT.2100.
        BT2020 = MPP_FRAME_PRI_BT2020,
        /// SMPTE ST 428-1 (CIE XYZ).
        SMPTEST428_1 = MPP_FRAME_PRI_SMPTEST428_1,
        /// SMPTE RP 431-2 (DCI-P3).
        SMPTE431 = MPP_FRAME_PRI_SMPTE431,
        /// SMPTE EG 432-1 (Display P3).
        SMPTE432 = MPP_FRAME_PRI_SMPTE432,
        /// JEDEC P22.
        JEDEC_P22 = MPP_FRAME_PRI_JEDEC_P22,
    }
}

raw_enum! {
    /// Transfer characteristics: MPP's `MppFrameColorTransferCharacteristic`,
    /// numbered as in ITU-T H.273.
    ColorTransfer: u32 {
        /// BT.709.
        BT709 = MPP_FRAME_TRC_BT709,
        /// Unspecified.
        UNSPECIFIED = MPP_FRAME_TRC_UNSPECIFIED,
        /// Gamma 2.2.
        GAMMA22 = MPP_FRAME_TRC_GAMMA22,
        /// Gamma 2.8.
        GAMMA28 = MPP_FRAME_TRC_GAMMA28,
        /// SMPTE 170M / BT.601.
        SMPTE170M = MPP_FRAME_TRC_SMPTE170M,
        /// SMPTE 240M.
        SMPTE240M = MPP_FRAME_TRC_SMPTE240M,
        /// Linear.
        LINEAR = MPP_FRAME_TRC_LINEAR,
        /// Logarithmic, 100:1 range.
        LOG = MPP_FRAME_TRC_LOG,
        /// Logarithmic, 100·√10:1 range.
        LOG_SQRT = MPP_FRAME_TRC_LOG_SQRT,
        /// IEC 61966-2-4 (xvYCC).
        IEC61966_2_4 = MPP_FRAME_TRC_IEC61966_2_4,
        /// BT.1361 extended gamut.
        BT1361_ECG = MPP_FRAME_TRC_BT1361_ECG,
        /// IEC 61966-2-1 (sRGB).
        IEC61966_2_1 = MPP_FRAME_TRC_IEC61966_2_1,
        /// BT.2020, 10-bit.
        BT2020_10 = MPP_FRAME_TRC_BT2020_10,
        /// BT.2020, 12-bit.
        BT2020_12 = MPP_FRAME_TRC_BT2020_12,
        /// SMPTE ST 2084 (PQ).
        SMPTEST2084 = MPP_FRAME_TRC_SMPTEST2084,
        /// SMPTE ST 428-1.
        SMPTEST428_1 = MPP_FRAME_TRC_SMPTEST428_1,
        /// ARIB STD-B67 (HLG).
        ARIB_STD_B67 = MPP_FRAME_TRC_ARIB_STD_B67,
    }
}

raw_enum! {
    /// YUV matrix coefficients: MPP's `MppFrameColorSpace`, numbered as in
    /// ITU-T H.273.
    ColorSpace: u32 {
        /// Identity (RGB / GBR).
        RGB = MPP_FRAME_SPC_RGB,
        /// BT.709.
        BT709 = MPP_FRAME_SPC_BT709,
        /// Unspecified.
        UNSPECIFIED = MPP_FRAME_SPC_UNSPECIFIED,
        /// FCC.
        FCC = MPP_FRAME_SPC_FCC,
        /// BT.470 System B/G, BT.601 625-line.
        BT470BG = MPP_FRAME_SPC_BT470BG,
        /// SMPTE 170M, BT.601 525-line.
        SMPTE170M = MPP_FRAME_SPC_SMPTE170M,
        /// SMPTE 240M.
        SMPTE240M = MPP_FRAME_SPC_SMPTE240M,
        /// YCgCo.
        YCOCG = MPP_FRAME_SPC_YCOCG,
        /// BT.2020 non-constant luminance.
        BT2020_NCL = MPP_FRAME_SPC_BT2020_NCL,
        /// BT.2020 constant luminance.
        BT2020_CL = MPP_FRAME_SPC_BT2020_CL,
        /// SMPTE 2085.
        SMPTE2085 = MPP_FRAME_SPC_SMPTE2085,
        /// Chromaticity-derived non-constant luminance.
        CHROMA_DERIVED_NCL = MPP_FRAME_SPC_CHROMA_DERIVED_NCL,
        /// Chromaticity-derived constant luminance.
        CHROMA_DERIVED_CL = MPP_FRAME_SPC_CHROMA_DERIVED_CL,
        /// BT.2100 ICtCp.
        ICTCP = MPP_FRAME_SPC_ICTCP,
    }
}

raw_enum! {
    /// Chroma sample location: MPP's `MppFrameChromaLocation`.
    ChromaLocation: u32 {
        /// Unspecified.
        UNSPECIFIED = MPP_CHROMA_LOC_UNSPECIFIED,
        /// Left (MPEG-2/4, H.264 default for 4:2:0).
        LEFT = MPP_CHROMA_LOC_LEFT,
        /// Center (JPEG, MPEG-1).
        CENTER = MPP_CHROMA_LOC_CENTER,
        /// Top left.
        TOPLEFT = MPP_CHROMA_LOC_TOPLEFT,
        /// Top.
        TOP = MPP_CHROMA_LOC_TOP,
        /// Bottom left.
        BOTTOMLEFT = MPP_CHROMA_LOC_BOTTOMLEFT,
        /// Bottom.
        BOTTOM = MPP_CHROMA_LOC_BOTTOM,
    }
}

/// Color metadata for a frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ColorInfo {
    /// Sample value range.
    pub range: ColorRange,
    /// Color primaries.
    pub primaries: ColorPrimaries,
    /// Transfer characteristics.
    pub transfer: ColorTransfer,
    /// YUV matrix coefficients.
    pub space: ColorSpace,
    /// Chroma sample location.
    pub chroma_location: ChromaLocation,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nv12_layout() {
        let l = PixelFormat::NV12.plane_layout(1920, 1088).unwrap();
        assert_eq!(l.planes().len(), 2);
        assert_eq!(l.planes()[1].offset, 1920 * 1088);
        assert_eq!(l.size(), 1920 * 1088 * 3 / 2);
    }

    #[test]
    fn i420_layout() {
        let l = PixelFormat::I420.plane_layout(64, 32).unwrap();
        let p = l.planes();
        assert_eq!(p.len(), 3);
        assert_eq!(p[1].offset, 64 * 32);
        assert_eq!(p[2].offset, 64 * 32 + 32 * 16);
        assert_eq!(l.size(), 64 * 32 * 3 / 2);
    }

    #[test]
    fn compressed_has_no_layout() {
        let f = PixelFormat::NV12 | PixelFormat::FBC_AFBC_V2;
        assert!(f.is_fbc());
        assert_eq!(f.base(), PixelFormat::NV12);
        assert!(f.plane_layout(1920, 1088).is_none());
        assert_eq!(format!("{f:?}"), "NV12|AFBC_V2");
    }

    #[test]
    fn timeout_conversion() {
        assert_eq!(Timeout::NonBlocking.to_raw().unwrap(), 0);
        assert_eq!(Timeout::Blocking.to_raw().unwrap(), -1);
        assert_eq!(Timeout::Millis(100).to_raw().unwrap(), 100);
        assert!(Timeout::Millis(9000).to_raw().is_err());
        assert_eq!(
            Timeout::from_duration(Duration::from_millis(5)).unwrap(),
            Timeout::Millis(5)
        );
    }
}
