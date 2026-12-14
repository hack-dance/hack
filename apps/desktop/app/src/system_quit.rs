//! Protect unsaved Config edits on Dock Quit, logout and shutdown (HACK-2968).
//!
//! GPUI 0.9.1 handles applicationWillTerminate:, which is too late to veto.
//! Add only the missing, optional applicationShouldTerminate: method to this
//! process's GPUI delegate before Cocoa starts using it. Leave the delegate,
//! its lifetime, and all existing method implementations in GPUI's hands.

use std::cell::RefCell;
use std::ffi::CString;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::rc::Rc;

use gpui_kit::{AnyWindowHandle, App, AppContext as _, Entity};
use objc2::runtime::{AnyClass, AnyObject, MethodImplementation as _, Sel};
use objc2::{Encode, MainThreadMarker, ffi, sel};
use objc2_app_kit::{NSApplication, NSApplicationTerminateReply as Reply};

use crate::view::HackApp;

type Check = Rc<dyn Fn(MainThreadMarker) -> bool>;

thread_local! {
    // Desktop has one window. The callback holds only weak handles and is
    // removed when the window closes, even if the app stays in the Dock.
    static CHECK: RefCell<Option<Check>> = const { RefCell::new(None) };
}

pub(crate) fn watch(window: AnyWindowHandle, app: &Entity<HackApp>, hidden: bool, cx: &mut App) {
    let app = app.downgrade();
    let context = cx.to_async();
    CHECK.set(Some(Rc::new(move |mtm| {
        // A released editor has no draft left. If a live editor is busy
        // (for example a reentrant request), defer to the next quit.
        let Some(app) = app.upgrade() else {
            return true;
        };
        let allowed = context.clone().update_window(window, |_, window, cx| {
            app.update(cx, |app, cx| {
                let allowed = app.system_quit_allowed(window, cx);
                if !allowed && !hidden {
                    window.activate_window();
                }
                allowed
            })
        });
        // AppKit may send focus events synchronously. Release GPUI's
        // mutable borrow before restoring the window or activating the app.
        if matches!(allowed, Ok(false)) && !hidden {
            reveal_prompt(mtm);
        }
        allowed.unwrap_or(false)
    })));
    cx.on_app_quit(|_| {
        CHECK.set(None);
        async {}
    })
    .detach();
    cx.on_window_closed(move |_, closed| {
        if closed == window.window_id() {
            CHECK.set(None);
        }
    })
    .detach();
}

// Desktop has one main window. Leave panels and other applications alone.
// Use the same activation API as GPUI's App::activate(true).
#[allow(deprecated)]
fn reveal_prompt(mtm: MainThreadMarker) {
    let app = NSApplication::sharedApplication(mtm);
    if app.isHidden() {
        app.unhideWithoutActivation();
    }
    let windows = app.windows();
    for index in 0..windows.count() {
        let window = windows.objectAtIndex(index);
        if window.canBecomeMainWindow() && window.isMiniaturized() {
            window.deminiaturize(None);
            break;
        }
    }
    app.activateIgnoringOtherApps(true);
}

extern "C-unwind" fn should_terminate(_: *mut AnyObject, _: Sel, _: *mut AnyObject) -> Reply {
    let Some(mtm) = MainThreadMarker::new() else {
        return Reply::TerminateCancel;
    };
    // Return control to the normal event loop while the user decides.
    // A later confirmed quit is a new request, with a fresh draft check.
    let allowed = catch_unwind(AssertUnwindSafe(|| {
        let check = CHECK.with_borrow(Clone::clone);
        check.is_none_or(|check| check(mtm))
    }));
    if matches!(allowed, Ok(true)) {
        Reply::TerminateNow
    } else {
        Reply::TerminateCancel
    }
}

pub(crate) fn install() -> bool {
    let Some(class) = AnyClass::get(c"GPUIApplicationDelegate") else {
        return false;
    };
    let selector = sel!(applicationShouldTerminate:);
    if class.instance_method(selector).is_some() {
        // A future GPUI might implement this itself. Never replace it.
        return false;
    }
    // Encode the bound AppKit signature, just as objc2's ClassBuilder does.
    // This does not depend on runtime metadata for an optional protocol method.
    let object = <*mut AnyObject>::ENCODING;
    let types = CString::new(format!(
        "{}{object}{}{object}",
        Reply::ENCODING,
        Sel::ENCODING
    ))
    .expect("Objective-C type encodings contain no NUL");
    let callback: extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject) -> Reply =
        should_terminate;
    // SAFETY: applicationShouldTerminate: takes the delegate, selector and
    // NSApplication sender, and returns NSApplicationTerminateReply. Both
    // objects are borrowed only for the call. No runtime method is replaced.
    unsafe {
        ffi::class_addMethod(
            ptr::from_ref(class).cast_mut(),
            selector,
            callback.__imp(),
            types.as_ptr(),
        )
        .as_bool()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delegate_supports_a_termination_decision_without_replacing_an_existing_method() {
        // libtest replaces main. Keep the platform entry point linked so
        // GPUI's constructor registers its real delegate in this binary too.
        // Do not create an application on the test worker thread.
        std::hint::black_box(gpui_kit::application as fn() -> _);
        let delegate = AnyClass::get(c"GPUIApplicationDelegate")
            .expect("GPUI must register its delegate before main");
        let selector = sel!(applicationShouldTerminate:);
        assert!(delegate.instance_method(selector).is_none());
        assert!(install(), "register the missing termination method");
        delegate
            .verify_sel::<(&NSApplication,), Reply>(selector)
            .expect("match the AppKit applicationShouldTerminate: signature");
        let method = delegate.instance_method(selector).unwrap();
        let installed = method.implementation();
        assert!(!install());
        assert!(std::ptr::fn_addr_eq(installed, method.implementation()));
        assert!(
            delegate
                .instance_method(sel!(applicationWillTerminate:))
                .is_some()
        );
    }
}
