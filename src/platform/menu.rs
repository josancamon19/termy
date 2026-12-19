//! The menu bar beyond winit's menu of the application: a Window menu, where AppKit
//! lists the windows. There is no Edit menu: Cmd+C and Cmd+V are the app's own.

use objc2::rc::Retained;
use objc2::runtime::Sel;
use objc2::sel;
use objc2_app_kit::{NSApplication, NSMenu, NSMenuItem};
use objc2_foundation::{MainThreadMarker, NSString};

/// Adds the Window menu: Minimize (Cmd+M), Zoom, Bring All to Front, and the windows.
/// Does nothing off the main thread, without a menu bar, or a second time.
pub fn install_window_menu() {
    let Some(main) = MainThreadMarker::new() else {
        return;
    };
    let app = NSApplication::sharedApplication(main);
    // SAFETY: reads properties of the application, on the main thread.
    let (bar, windows) = unsafe { (app.mainMenu(), app.windowsMenu()) };
    let Some(bar) = bar else {
        return;
    };
    if windows.is_some() {
        return;
    }
    let item = |title: &str, action: Option<Sel>, key: &str| -> Retained<NSMenuItem> {
        // SAFETY: a new item with a title, the action it sends along the responder
        // chain (or none) and its key, on the main thread.
        unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                main.alloc(),
                &NSString::from_str(title),
                action,
                &NSString::from_str(key),
            )
        }
    };
    // SAFETY: a new menu with a title, on the main thread.
    let menu = unsafe { NSMenu::initWithTitle(main.alloc(), &NSString::from_str("Window")) };
    menu.addItem(&item("Minimize", Some(sel!(performMiniaturize:)), "m"));
    menu.addItem(&item("Zoom", Some(sel!(performZoom:)), ""));
    menu.addItem(&NSMenuItem::separatorItem(main));
    menu.addItem(&item("Bring All to Front", Some(sel!(arrangeInFront:)), ""));
    let top = item("Window", None, "");
    top.setSubmenu(Some(&menu));
    bar.addItem(&top);
    // SAFETY: the menu is in the menu bar, and this is the main thread.
    unsafe { app.setWindowsMenu(Some(&menu)) };
}

/// The items of the menus in the menu bar, as `MENU: ITEM` and ` ⌘KEY` when they
/// have a key; for tests. Nothing off the main thread.
pub fn menu_titles() -> Vec<String> {
    let Some(main) = MainThreadMarker::new() else {
        return Vec::new();
    };
    let app = NSApplication::sharedApplication(main);
    let mut titles = Vec::new();
    // SAFETY: reads the menus of the application and their items, on the main
    // thread.
    unsafe {
        let Some(bar) = app.mainMenu() else {
            return titles;
        };
        for top in bar.itemArray().iter() {
            let Some(menu) = top.submenu() else {
                continue;
            };
            let name = menu.title().to_string();
            for item in menu.itemArray().iter() {
                if item.isSeparatorItem() {
                    continue;
                }
                let mut line = format!("{name}: {}", item.title());
                let key = item.keyEquivalent().to_string();
                if !key.is_empty() {
                    line.push_str(&format!(" ⌘{}", key.to_uppercase()));
                }
                titles.push(line);
            }
        }
    }
    titles
}
