//! Error handling.

use crate::PixelFormat;
use rockchip_mpp_sys as sys;
use std::fmt;

/// A result whose error type is [`Error`].
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// An error reported by MPP or detected by this crate.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// An MPP function returned an error code.
    Mpp {
        /// The code MPP returned.
        code: ErrorCode,
        /// The operation that failed, such as `"mpp_init"`.
        op: &'static str,
    },

    /// A buffer is too small for the frame layout it was used with.
    BufferTooSmall {
        /// The number of bytes the layout requires.
        required: usize,
        /// The buffer's size in bytes.
        actual: usize,
    },

    /// The pixel format isn't supported by the operation.
    UnsupportedFormat(PixelFormat),

    /// An argument was out of range or inconsistent.
    InvalidArgument(&'static str),

    /// MPP rejected a configuration key. This means the installed MPP
    /// library is older or newer than the headers this crate was built from.
    UnknownConfigKey(&'static std::ffi::CStr),
}

impl Error {
    pub(crate) fn mpp(code: sys::MPP_RET, op: &'static str) -> Self {
        Error::Mpp {
            code: ErrorCode(code),
            op,
        }
    }

    /// Return the MPP error code, if this error came from MPP.
    pub fn code(&self) -> Option<ErrorCode> {
        match *self {
            Error::Mpp { code, .. } => Some(code),
            _ => None,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Mpp { code, op } => write!(f, "{op} failed: {code}"),
            Error::BufferTooSmall { required, actual } => write!(
                f,
                "buffer too small for frame layout: {actual} bytes, need {required}"
            ),
            Error::UnsupportedFormat(fmt) => write!(f, "unsupported pixel format {fmt:?}"),
            Error::InvalidArgument(what) => write!(f, "invalid argument: {what}"),
            Error::UnknownConfigKey(key) => write!(f, "MPP rejected configuration key {key:?}"),
        }
    }
}

impl std::error::Error for Error {}

/// Check an `MPP_RET`, treating zero and positive values as success.
pub(crate) fn check(ret: sys::MPP_RET, op: &'static str) -> Result<()> {
    if ret >= 0 {
        Ok(())
    } else {
        Err(Error::mpp(ret, op))
    }
}

/// An MPP error code (`MPP_RET`).
///
/// The associated constants name the codes MPP defines. MPP functions don't
/// document which codes they return, and many return the generic
/// [`ErrorCode::NOK`].
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct ErrorCode(pub i32);

macro_rules! error_codes {
    ($($name:ident = $sys:ident, $desc:literal;)*) => {
        impl ErrorCode {
            $(
                #[doc = $desc]
                pub const $name: ErrorCode = ErrorCode(sys::$sys);
            )*

            /// Return MPP's name for this code, if it has one.
            pub fn name(self) -> Option<&'static str> {
                match self {
                    $( ErrorCode::$name => Some(stringify!($sys)), )*
                    _ => None,
                }
            }

            fn description(self) -> Option<&'static str> {
                match self {
                    $( ErrorCode::$name => Some($desc), )*
                    _ => None,
                }
            }
        }
    }
}

error_codes! {
    NOK = MPP_NOK, "Unspecified failure.";
    UNKNOWN = MPP_ERR_UNKNOW, "Unknown error.";
    NULL_PTR = MPP_ERR_NULL_PTR, "Null pointer or invalid object.";
    MALLOC = MPP_ERR_MALLOC, "Memory allocation failed.";
    OPEN_FILE = MPP_ERR_OPEN_FILE, "Could not open a file.";
    VALUE = MPP_ERR_VALUE, "Invalid value.";
    READ_BIT = MPP_ERR_READ_BIT, "Bitstream read error.";
    TIMEOUT = MPP_ERR_TIMEOUT, "Timed out.";
    PERM = MPP_ERR_PERM, "Operation not permitted.";
    LIST_STREAM = MPP_ERR_LIST_STREAM, "Stream list error.";
    INIT = MPP_ERR_INIT, "Not initialized, or initialization failed.";
    VPU_CODEC_INIT = MPP_ERR_VPU_CODEC_INIT, "Codec initialization failed.";
    STREAM = MPP_ERR_STREAM, "Bitstream error.";
    FATAL_THREAD = MPP_ERR_FATAL_THREAD, "Fatal error in an MPP thread.";
    NOMEM = MPP_ERR_NOMEM, "Out of memory.";
    PROTOCOL = MPP_ERR_PROTOL, "Protocol error.";
    SPLIT_FRAME = MPP_FAIL_SPLIT_FRAME, "Failed to split the stream into frames.";
    VPU_HW = MPP_ERR_VPUHW, "Hardware error.";
    EOS_STREAM_REACHED = MPP_EOS_STREAM_REACHED, "End of stream reached.";
    BUFFER_FULL = MPP_ERR_BUFFER_FULL, "Input queue full.";
    DISPLAY_FULL = MPP_ERR_DISPLAY_FULL, "Output queue full.";
}

impl fmt::Debug for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.name() {
            Some(name) => write!(f, "{name}"),
            None => write!(f, "ErrorCode({})", self.0),
        }
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.name(), self.description()) {
            (Some(name), Some(desc)) => write!(f, "{desc} ({name}, {})", self.0),
            _ => write!(f, "MPP error {}", self.0),
        }
    }
}
