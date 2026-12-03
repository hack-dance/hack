//! The system's Reduce Motion setting, on macOS.
//!
//! GPUI draws repeating animations (the loader) still when
//! `App::reduce_motion` is set, but nothing sets it from the OS. The app
//! reads the accessibility setting when its window opens and whenever the
//! window becomes active again, so turning the setting on in System Settings
//! takes effect as soon as you come back to the app.

use gpui_kit::App;
use objc2_app_kit::NSWorkspace;

/// Mirror the system setting into `App::reduce_motion`. GPUI redraws the
/// windows when the value changes.
pub(crate) fn sync(cx: &mut App) {
    let reduce = NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion();
    cx.set_reduce_motion(reduce);
}
