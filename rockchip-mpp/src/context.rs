//! The MPP context (`MppCtx` and its `MppApi` vtable).

use crate::error::{Error, Result, check};
use crate::{CodingType, Timeout};
use rockchip_mpp_sys as sys;
use std::ffi::c_void;
use std::ptr;

/// Whether a context decodes or encodes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Role {
    Decoder,
    Encoder,
}

impl Role {
    fn to_raw(self) -> sys::MppCtxType {
        match self {
            Role::Decoder => sys::MPP_CTX_DEC,
            Role::Encoder => sys::MPP_CTX_ENC,
        }
    }
}

/// An owned MPP context.
///
/// MPP protects a context's input and output queues and its control path
/// with internal locks, and its own test programs feed a decoder from one
/// thread while draining it from another. So it is sound to share a context
/// between threads, as `Decoder::split` does.
pub(crate) struct Context {
    ctx: sys::MppCtx,
    api: *const sys::MppApi,
}

// SAFETY: see the type's documentation.
unsafe impl Send for Context {}
unsafe impl Sync for Context {}

impl Context {
    /// Create a context, apply `pre_init` controls, and initialize it.
    pub(crate) fn new(
        role: Role,
        coding: CodingType,
        input_timeout: Option<Timeout>,
        output_timeout: Option<Timeout>,
        pre_init: impl FnOnce(&Context) -> Result<()>,
    ) -> Result<Self> {
        let mut ctx = ptr::null_mut();
        let mut api = ptr::null_mut();
        // SAFETY: both are valid out-pointers.
        check(unsafe { sys::mpp_create(&mut ctx, &mut api) }, "mpp_create")?;
        if ctx.is_null() || api.is_null() {
            return Err(Error::mpp(sys::MPP_ERR_NULL_PTR, "mpp_create"));
        }
        let this = Context { ctx, api };

        // Timeouts must be set before `mpp_init`, which picks the encoder's
        // threading mode based on them.
        if let Some(t) = input_timeout {
            let mut raw = t.to_raw()?;
            this.control(sys::MPP_SET_INPUT_TIMEOUT, (&raw mut raw).cast())?;
        }
        if let Some(t) = output_timeout {
            let mut raw = t.to_raw()?;
            this.control(sys::MPP_SET_OUTPUT_TIMEOUT, (&raw mut raw).cast())?;
        }
        pre_init(&this)?;

        // SAFETY: `ctx` is a live, uninitialized context.
        check(
            unsafe { sys::mpp_init(ctx, role.to_raw(), coding.to_raw()) },
            "mpp_init",
        )?;
        Ok(this)
    }

    pub(crate) fn raw(&self) -> sys::MppCtx {
        self.ctx
    }

    pub(crate) fn api(&self) -> &sys::MppApi {
        // SAFETY: MPP's API table lives as long as the context.
        unsafe { &*self.api }
    }

    /// Issue an `MppApi::control` command.
    ///
    /// `param` must be whatever `cmd` expects.
    pub(crate) fn control(&self, cmd: sys::MpiCmd, param: *mut c_void) -> Result<()> {
        let f = self
            .api()
            .control
            .ok_or(Error::mpp(sys::MPP_NOK, "control"))?;
        // SAFETY: the context is live; the caller supplies the right
        // parameter type for `cmd`.
        check(unsafe { f(self.ctx, cmd, param) }, "MppApi::control")
    }

    /// Discard all queued input and output and reset the codec.
    pub(crate) fn reset(&self) -> Result<()> {
        let f = self.api().reset.ok_or(Error::mpp(sys::MPP_NOK, "reset"))?;
        // SAFETY: the context is live.
        check(unsafe { f(self.ctx) }, "MppApi::reset")
    }
}

impl Drop for Context {
    fn drop(&mut self) {
        // SAFETY: we own the context. MPP stops its threads, and buffers
        // that outlive the context keep their groups alive.
        unsafe {
            sys::mpp_destroy(self.ctx);
        }
    }
}

/// Return true if this build of MPP supports `coding` for decoding (or
/// encoding, if `encoder` is true).
///
/// This reflects how MPP was compiled. Whether the SoC has the hardware is
/// checked when a decoder or encoder is created.
pub fn is_supported(coding: CodingType, encoder: bool) -> bool {
    let role = if encoder {
        Role::Encoder
    } else {
        Role::Decoder
    };
    // SAFETY: no preconditions.
    unsafe { sys::mpp_check_support_format(role.to_raw(), coding.to_raw()) == sys::MPP_OK }
}
