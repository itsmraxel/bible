//! Safe Rust wrapper over the native macOS 14.2+ CoreAudio Process Tap (`macos_tap.m`).
//!
//! Captures clean OS system audio directly (Zoom, Google Meet in browsers, WhatsApp, OBS, etc.)
//! without requiring any third-party virtual audio driver.

use std::ffi::{CStr, c_char, c_void};
use std::slice;

use anyhow::{Result, anyhow};

#[repr(C)]
struct BibleMacOsTap {
    _private: [u8; 0],
}

type TapCallback = extern "C" fn(user_data: *mut c_void, samples: *const f32, count: u32, sample_rate: u32);

unsafe extern "C" {
    fn bible_macos_tap_supported() -> i32;
    fn bible_macos_tap_start(
        callback: TapCallback,
        user_data: *mut c_void,
        out_sample_rate: *mut u32,
        err_buf: *mut c_char,
        err_len: usize,
    ) -> *mut BibleMacOsTap;
    fn bible_macos_tap_stop(tap: *mut BibleMacOsTap);
}

type AudioTapHandler = Box<dyn FnMut(&[f32], u32) + Send>;

struct TapContext {
    handler: AudioTapHandler,
}

extern "C" fn trampoline(user_data: *mut c_void, samples: *const f32, count: u32, sample_rate: u32) {
    if user_data.is_null() || samples.is_null() || count == 0 {
        return;
    }
    // SAFETY: `user_data` points to a live `TapContext` owned by `MacOsSystemTap` until
    // `bible_macos_tap_stop` returns (which stops the CoreAudio IOProc before freeing).
    let ctx = unsafe { &mut *(user_data as *mut TapContext) };
    let slice = unsafe { slice::from_raw_parts(samples, count as usize) };
    (ctx.handler)(slice, sample_rate);
}

/// Live macOS CoreAudio Process Tap handle. Stopping/dropping tears down the private aggregate
/// device and tap cleanly before freeing the callback context.
pub struct MacOsSystemTap {
    raw: *mut BibleMacOsTap,
    ctx: *mut TapContext,
    pub sample_rate: u32,
}

// SAFETY: `raw` is an opaque CoreAudio handle whose IOProc callback runs on CoreAudio's realtime
// thread and is synchronously halted in `Drop` before freeing `ctx`.
unsafe impl Send for MacOsSystemTap {}

impl MacOsSystemTap {
    pub fn is_supported() -> bool {
        // SAFETY: pure macOS version availability check.
        unsafe { bible_macos_tap_supported() != 0 }
    }

    pub fn start(handler: impl FnMut(&[f32], u32) + Send + 'static) -> Result<Self> {
        let ctx_box = Box::new(TapContext { handler: Box::new(handler) });
        let ctx_ptr = Box::into_raw(ctx_box);
        let mut sample_rate: u32 = 48_000;
        let mut err_buf = [0 as c_char; 512];

        // SAFETY: `ctx_ptr` remains valid for the entire lifetime of the tap until `bible_macos_tap_stop`
        // finishes in `Drop`.
        let raw = unsafe {
            bible_macos_tap_start(
                trampoline,
                ctx_ptr.cast::<c_void>(),
                &mut sample_rate,
                err_buf.as_mut_ptr(),
                err_buf.len(),
            )
        };
        if raw.is_null() {
            // SAFETY: tap failed to start, so no callback can run; reclaim `ctx_ptr`.
            unsafe {
                drop(Box::from_raw(ctx_ptr));
            }
            let msg = unsafe { CStr::from_ptr(err_buf.as_ptr()) }.to_string_lossy().into_owned();
            return Err(anyhow!(
                "{}",
                if msg.is_empty() { "Could not start macOS System Audio Tap".into() } else { msg }
            ));
        }

        Ok(Self { raw, ctx: ctx_ptr, sample_rate: sample_rate.max(8_000) })
    }
}

impl Drop for MacOsSystemTap {
    fn drop(&mut self) {
        // SAFETY: stop CoreAudio IOProc synchronously first, then free callback context.
        unsafe {
            bible_macos_tap_stop(self.raw);
            drop(Box::from_raw(self.ctx));
        }
    }
}
