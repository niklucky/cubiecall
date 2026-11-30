//! The Mac's menu bar (Cubie and Window), the Dock icon's menu, and a click
//! on the Dock icon. Each can bring Home back during a call without
//! touching the call.

use gpui::{App, KeyBinding, Menu, MenuItem, actions};
use objc2::MainThreadMarker;
use objc2_app_kit::NSApplication;
use objc2_foundation::NSString;

use crate::Shell;

actions!(cubie, [Quit, Minimize, Zoom, ShowHome, ShowCallWindow]);

const WINDOW: &str = "Window";
const CALL_WINDOW: &str = "Call Window";

pub fn start(cx: &mut App) {
    cx.bind_keys([
        // Only shown: `quit.rs` takes ⌘Q first, to ask for a hold or a
        // second press.
        KeyBinding::new("cmd-q", Quit, None),
        KeyBinding::new("cmd-0", ShowHome, None),
        KeyBinding::new("cmd-m", Minimize, None),
    ]);
    cx.on_action(|_: &Quit, cx| cx.quit());
    // A menu action runs inside the active window's update, so a window
    // can only be reached once that's over.
    cx.on_action(|_: &ShowHome, cx| cx.defer(show_home));
    cx.on_action(|_: &ShowCallWindow, cx| {
        if let Some(call) = Shell::global(cx).read(cx).call() {
            call.update(cx, |c, cx| c.show_window(cx));
        }
    });
    cx.on_action(|_: &Minimize, cx| {
        if let Some(window) = cx.active_window() {
            cx.defer(move |cx| {
                if let Err(error) = window.update(cx, |_, window, _| window.minimize_window()) {
                    tracing::warn!("minimizing a window: {error:#}");
                }
            });
        }
    });
    cx.on_action(|_: &Zoom, cx| {
        if let Some(window) = cx.active_window() {
            cx.defer(move |cx| {
                if let Err(error) = window.update(cx, |_, window, _| window.zoom_window()) {
                    tracing::warn!("zooming a window: {error:#}");
                }
            });
        }
    });
    // Built once: GPUI keeps every item's action for good, so a menu built
    // again on each call would only grow. Call Window is hidden instead.
    cx.set_menus([
        Menu {
            name: "Cubie".into(),
            items: vec![MenuItem::action("Quit Cubie", Quit)],
            disabled: false,
        },
        Menu {
            name: WINDOW.into(),
            items: vec![
                MenuItem::action("Minimize", Minimize),
                MenuItem::action("Zoom", Zoom),
                MenuItem::separator(),
                MenuItem::action("Show Home", ShowHome),
                MenuItem::action(CALL_WINDOW, ShowCallWindow),
            ],
            disabled: false,
        },
    ]);
    cx.set_dock_menu(vec![MenuItem::action("Show Home", ShowHome)]);
    set(false);
}

/// The Dock icon clicked: during a call, that's for Home (the call has its
/// own windows on show). Otherwise AppKit does what it always does.
pub fn reopen(cx: &mut App) {
    if cx.try_global::<crate::GlobalShell>().is_some() && Shell::global(cx).read(cx).in_call() {
        show_home(cx);
    }
}

fn show_home(cx: &mut App) {
    Shell::global(cx).update(cx, |s, cx| s.show_home(cx));
}

/// Call Window is in the Window menu only while there's a call. It's
/// hidden, not greyed out: AppKit enables every item GPUI has a handler for.
pub fn set(in_call: bool) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let item = NSApplication::sharedApplication(mtm)
        .mainMenu()
        .and_then(|bar| bar.itemWithTitle(&NSString::from_str(WINDOW)))
        .and_then(|window| window.submenu())
        .and_then(|menu| menu.itemWithTitle(&NSString::from_str(CALL_WINDOW)));
    match item {
        Some(item) => item.setHidden(!in_call),
        None => tracing::warn!("no {CALL_WINDOW} item in the menu bar"),
    }
}
