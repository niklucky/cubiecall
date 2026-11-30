//! The Mac's menu bar (Cubie and Window), the Dock icon's menu, and a click
//! on the Dock icon. Each can bring Home back during a call without
//! touching the call.

use gpui::{App, KeyBinding, Menu, MenuItem, actions};

use crate::Shell;

actions!(cubie, [Quit, Minimize, Zoom, ShowHome, ShowCallWindow]);

pub fn start(cx: &mut App) {
    cx.bind_keys([
        // Only shown: `quit.rs` takes ⌘Q first, to ask for a hold or a
        // second press.
        KeyBinding::new("cmd-q", Quit, None),
        KeyBinding::new("cmd-0", ShowHome, None),
        KeyBinding::new("cmd-m", Minimize, None),
    ]);
    cx.on_action(|_: &Quit, cx| cx.quit());
    cx.on_action(|_: &ShowHome, cx| show_home(cx));
    cx.on_action(|_: &ShowCallWindow, cx| {
        if let Some(call) = Shell::global(cx).read(cx).call() {
            call.update(cx, |c, cx| c.show_window(cx));
        }
    });
    cx.on_action(|_: &Minimize, cx| {
        if let Some(window) = cx.active_window() {
            let _ = window.update(cx, |_, window, _| window.minimize_window());
        }
    });
    cx.on_action(|_: &Zoom, cx| {
        if let Some(window) = cx.active_window() {
            let _ = window.update(cx, |_, window, _| window.zoom_window());
        }
    });
    cx.set_dock_menu(vec![MenuItem::action("Show Home", ShowHome)]);
    set(false, cx);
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

/// The menu bar, with Call Window while there's a call. Rebuilt when a call
/// starts or ends: AppKit enables every item GPUI has a handler for, so an
/// item can't simply be greyed out.
pub fn set(in_call: bool, cx: &mut App) {
    let mut window = vec![
        MenuItem::action("Minimize", Minimize),
        MenuItem::action("Zoom", Zoom),
        MenuItem::separator(),
        MenuItem::action("Show Home", ShowHome),
    ];
    if in_call {
        window.push(MenuItem::action("Call Window", ShowCallWindow));
    }
    cx.set_menus([
        Menu {
            name: "Cubie".into(),
            items: vec![MenuItem::action("Quit Cubie", Quit)],
            disabled: false,
        },
        Menu {
            name: "Window".into(),
            items: window,
            disabled: false,
        },
    ]);
    // Rebuilding drops what Sparkle added to the Cubie menu.
    crate::update::menu_rebuilt();
}
