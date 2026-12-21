//! Typed configuration keys, and the configuration builders.

use crate::error::{Error, Result, check};
use rockchip_mpp_sys as sys;
use std::ffi::CStr;
use std::fmt;
use std::marker::PhantomData;
use std::ptr;

mod sealed {
    pub trait Sealed {}
}

/// A value type that MPP configuration fields can hold.
///
/// Implemented for `i32`, `u32`, `i64` and `u64`.
pub trait ConfigValue: sealed::Sealed + Copy + fmt::Debug + 'static {
    #[doc(hidden)]
    fn into_value(self) -> Value;
}

/// A configuration value of one of the types MPP supports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[doc(hidden)]
pub enum Value {
    I32(i32),
    U32(u32),
    I64(i64),
    U64(u64),
}

macro_rules! config_value {
    ($($t:ty => $v:ident),*) => {$(
        impl sealed::Sealed for $t {}
        impl ConfigValue for $t {
            fn into_value(self) -> Value { Value::$v(self) }
        }
    )*}
}
config_value!(i32 => I32, u32 => U32, i64 => I64, u64 => U64);

macro_rules! key_type {
    ($(#[$attr:meta])* $name:ident) => {
        $(#[$attr])*
        ///
        /// The type parameter is the field's value type, so a key can only be
        /// set to a value of the right width. The [`keys`](crate::keys) module
        /// names every scalar key MPP defines.
        pub struct $name<T> {
            name: &'static CStr,
            _type: PhantomData<fn() -> T>,
        }

        impl<T> $name<T> {
            #[doc(hidden)]
            pub const fn new(name: &'static CStr) -> Self {
                $name { name, _type: PhantomData }
            }

            pub(crate) const fn name_cstr(&self) -> &'static CStr {
                self.name
            }

            /// Return the key's name, such as `"rc:gop"`.
            pub fn name(&self) -> &'static str {
                self.name.to_str().unwrap_or("?")
            }
        }

        impl<T> Clone for $name<T> {
            fn clone(&self) -> Self { *self }
        }
        impl<T> Copy for $name<T> {}

        impl<T> fmt::Debug for $name<T> {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}({:?})", stringify!($name), self.name)
            }
        }
    }
}

key_type! {
    /// The name of an encoder configuration field, such as `rc:gop`.
    EncKey
}

key_type! {
    /// The name of a decoder configuration field, such as `base:fast_out`.
    DecKey
}

/// A list of typed settings to apply to an MPP configuration object.
#[derive(Debug, Clone, Default)]
pub(crate) struct Settings(Vec<(&'static CStr, Value)>);

impl Settings {
    pub(crate) fn push(&mut self, name: &'static CStr, value: Value) {
        // Later settings of the same key replace earlier ones, but keep the
        // order of first appearance; MPP's change tracking doesn't care.
        if let Some(slot) = self.0.iter_mut().find(|(n, _)| *n == name) {
            slot.1 = value;
        } else {
            self.0.push((name, value));
        }
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = &(&'static CStr, Value)> {
        self.0.iter()
    }
}

/// An owned `MppEncCfg` or `MppDecCfg` object.
pub(crate) struct CfgObject {
    raw: *mut std::ffi::c_void,
    kind: CfgKind,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum CfgKind {
    Enc,
    Dec,
}

impl CfgObject {
    pub(crate) fn new(kind: CfgKind) -> Result<Self> {
        let mut raw = ptr::null_mut();
        // SAFETY: `raw` is a valid out-pointer.
        let ret = unsafe {
            match kind {
                CfgKind::Enc => sys::mpp_enc_cfg_init(&mut raw),
                CfgKind::Dec => sys::mpp_dec_cfg_init(&mut raw),
            }
        };
        check(ret, "mpp_*_cfg_init")?;
        if raw.is_null() {
            return Err(Error::mpp(sys::MPP_ERR_NULL_PTR, "mpp_*_cfg_init"));
        }
        Ok(CfgObject { raw, kind })
    }

    pub(crate) fn raw(&self) -> *mut std::ffi::c_void {
        self.raw
    }

    /// Store `value` in the field `name`.
    ///
    /// The caller must ensure that `value` has the field's type: MPP doesn't
    /// check, and a value wider than the field overruns it. The typed keys
    /// in `keys.rs` guarantee this.
    pub(crate) fn set(&mut self, name: &'static CStr, value: Value) -> Result<()> {
        let n = name.as_ptr();
        // SAFETY: `self.raw` is live; `n` is NUL-terminated; the key's type
        // matches the field (see above).
        let ret = unsafe {
            match (self.kind, value) {
                (CfgKind::Enc, Value::I32(v)) => sys::mpp_enc_cfg_set_s32(self.raw, n, v),
                (CfgKind::Enc, Value::U32(v)) => sys::mpp_enc_cfg_set_u32(self.raw, n, v),
                (CfgKind::Enc, Value::I64(v)) => sys::mpp_enc_cfg_set_s64(self.raw, n, v),
                (CfgKind::Enc, Value::U64(v)) => sys::mpp_enc_cfg_set_u64(self.raw, n, v),
                (CfgKind::Dec, Value::I32(v)) => sys::mpp_dec_cfg_set_s32(self.raw, n, v),
                (CfgKind::Dec, Value::U32(v)) => sys::mpp_dec_cfg_set_u32(self.raw, n, v),
                (CfgKind::Dec, Value::I64(v)) => sys::mpp_dec_cfg_set_s64(self.raw, n, v),
                (CfgKind::Dec, Value::U64(v)) => sys::mpp_dec_cfg_set_u64(self.raw, n, v),
            }
        };
        check(ret, "mpp_*_cfg_set").map_err(|_| Error::UnknownConfigKey(name))
    }

    pub(crate) fn apply(&mut self, settings: &Settings) -> Result<()> {
        for &(name, value) in settings.iter() {
            self.set(name, value)?;
        }
        Ok(())
    }

    /// Read an `i32` field. As with `set`, the field must be an `i32`.
    pub(crate) fn get_i32(&self, key: EncKey<i32>) -> Result<i32> {
        debug_assert!(self.kind == CfgKind::Enc);
        let mut v = 0;
        // SAFETY: `self.raw` is live and the key names an `s32` field.
        let ret = unsafe { sys::mpp_enc_cfg_get_s32(self.raw, key.name.as_ptr(), &mut v) };
        check(ret, "mpp_enc_cfg_get_s32").map_err(|_| Error::UnknownConfigKey(key.name))?;
        Ok(v)
    }
}

impl Drop for CfgObject {
    fn drop(&mut self) {
        // SAFETY: we own the object.
        unsafe {
            match self.kind {
                CfgKind::Enc => sys::mpp_enc_cfg_deinit(self.raw),
                CfgKind::Dec => sys::mpp_dec_cfg_deinit(self.raw),
            };
        }
    }
}
