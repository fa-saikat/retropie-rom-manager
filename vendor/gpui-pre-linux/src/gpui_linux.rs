#![cfg(any(target_os = "linux", target_os = "freebsd"))]
mod linux;

pub use linux::{current_platform, linux_platform};

use std::sync::atomic::{AtomicU32, Ordering};

/// No colour set: leave new X11 windows without a background, as upstream does.
const UNSET: u32 = u32::MAX;

static INITIAL_BACKGROUND: AtomicU32 = AtomicU32::new(UNSET);

/// Have the X server fill windows opened from now on with `rgb`
/// (`0xRRGGBB`) as they map, until their first frame is presented.
///
/// Without it a new X11 window has no background, so a compositor shows
/// whatever was behind it until GPUI draws (retropie-rom-manager#71).
/// Wayland needs nothing: a surface isn't shown before its first buffer.
pub fn set_initial_window_background(rgb: u32) {
    INITIAL_BACKGROUND.store(rgb & 0x00FF_FFFF, Ordering::Relaxed);
}

#[cfg_attr(not(feature = "x11"), allow(dead_code))]
pub(crate) fn initial_window_background() -> Option<u32> {
    Some(INITIAL_BACKGROUND.load(Ordering::Relaxed)).filter(|rgb| *rgb != UNSET)
}
