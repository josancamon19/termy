//! The menu bar beyond winit's menu of the application: a Window menu, where AppKit
//! lists the windows. There is no Edit menu: Cmd+C and Cmd+V are the app's own.

use objc2::rc::Retained;
use objc2::runtime::Sel;
use objc2::{ClassType, DeclaredClass, declare_class, msg_send_id, mutability, sel};
use objc2_app_kit::{NSApplication, NSEventModifierFlags, NSMenu, NSMenuItem};
use objc2_foundation::{MainThreadMarker, NSObject, NSString};

const RENAME: isize = 101;

declare_class!(
    struct RenameTarget;

    unsafe impl ClassType for RenameTarget {
        type Super = NSObject;
        type Mutability = mutability::MainThreadOnly;
        const NAME: &'static str = "TermyRenameTarget";
    }

    impl DeclaredClass for RenameTarget {
        type Ivars = Box<dyn Fn()>;
    }

    unsafe impl RenameTarget {
        #[method(renameTab:)]
        fn rename(&self, _sender: &NSMenuItem) {
            (self.ivars())();
        }
    }
);

/// Keep AppKit from intercepting the default shortcut when it is rebound.
pub fn rename_shortcut(enabled: bool) {
    let Some(main) = MainThreadMarker::new() else {
        return;
    };
    let app = NSApplication::sharedApplication(main);
    // SAFETY: access our own menu item on the main thread.
    unsafe {
        if let Some(rename) = app.windowsMenu().and_then(|m| m.itemWithTag(RENAME)) {
            rename.setKeyEquivalent(&NSString::from_str(if enabled { "r" } else { "" }));
        }
    }
}

/// Adds the Window menu with a Rename Tab action for the current tab.
/// Does nothing off the main thread, without a menu bar, or a second time.
pub fn install_window_menu(on_rename: impl Fn() + 'static) {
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
    let rename = item("Rename Tab…", Some(sel!(renameTab:)), "");
    let target = main.alloc::<RenameTarget>().set_ivars(Box::new(on_rename));
    // SAFETY: initialize the NSObject on the main thread. The represented
    // object retains the target for the item's lifetime (target itself is weak).
    unsafe {
        let target: Retained<RenameTarget> = msg_send_id![super(target), init];
        rename.setRepresentedObject(Some(&target));
        rename.setTarget(Some(&target));
        rename.setTag(RENAME);
    }
    rename.setKeyEquivalentModifierMask(
        NSEventModifierFlags::NSEventModifierFlagCommand
            | NSEventModifierFlags::NSEventModifierFlagShift,
    );
    menu.addItem(&rename);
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
                    let shift = item
                        .keyEquivalentModifierMask()
                        .contains(NSEventModifierFlags::NSEventModifierFlagShift);
                    line.push_str(if shift { " ⌘⇧" } else { " ⌘" });
                    line.push_str(&key.to_uppercase());
                }
                titles.push(line);
            }
        }
    }
    titles
}
