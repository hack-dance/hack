//! The Dock and app-switcher icon on macOS.
//!
//! The app runs as a plain executable (`target/<profile>/hack-desktop`), not
//! an `.app` bundle, so macOS has no bundle icon to show and falls back to
//! the generic "exec" tile. Setting the application icon image at launch
//! gives the running app the Hack mark wherever it is started from, in a
//! dark or light tile that follows the system appearance. The PNGs are
//! rendered from `scripts/hack-mark.ts` by `scripts/render-app-icon.sh`;
//! regenerate them when the mark changes.

use gpui_kit::WindowAppearance;
use objc2::{AllocAnyThread, MainThreadMarker};
use objc2_app_kit::{NSApplication, NSImage};
use objc2_foundation::NSData;

static DARK_PNG: &[u8] = include_bytes!("../assets/app-icon-dark.png");
static LIGHT_PNG: &[u8] = include_bytes!("../assets/app-icon-light.png");

/// Sets the running app's icon to the tile matching `appearance`. Does
/// nothing off the main thread or when AppKit cannot decode the image: the
/// generic icon is only cosmetic.
pub(crate) fn set(appearance: WindowAppearance) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let png = match appearance {
        WindowAppearance::Dark | WindowAppearance::VibrantDark => DARK_PNG,
        WindowAppearance::Light | WindowAppearance::VibrantLight => LIGHT_PNG,
    };
    let data = NSData::with_bytes(png);
    let Some(image) = NSImage::initWithData(NSImage::alloc(), &data) else {
        return;
    };
    let app = NSApplication::sharedApplication(mtm);
    // SAFETY: called on the main thread with a valid, retained image.
    unsafe { app.setApplicationIconImage(Some(&image)) };
}
