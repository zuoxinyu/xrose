//! macOS application menu bar items and global actions.

use gpui_kit::App;
#[cfg(target_os = "macos")]
use gpui_kit::KeyBinding;
#[cfg(any(target_os = "macos", test))]
use gpui_kit::{Menu, MenuItem};
#[cfg(target_os = "macos")]
use parking_lot::Mutex;
use xrose_core::AppService;
use xrose_core::settings::Language;

#[cfg(any(target_os = "macos", test))]
use crate::i18n::tr;
#[cfg(target_os = "macos")]
use crate::tray::{self, TrayCommand};

#[cfg(any(target_os = "macos", test))]
gpui_kit::actions!(
    xrose,
    [About, CheckUpdates, Quit, Minimize, Zoom, BringAllToFront]
);

#[cfg(target_os = "macos")]
static INSTALLED_LANGUAGE: Mutex<Option<Language>> = Mutex::new(None);

#[cfg(any(target_os = "macos", test))]
fn build_menus(lang: Language) -> [Menu; 2] {
    [
        Menu::new("Xrose").items([
            MenuItem::action(tr(lang, "关于", "About"), About),
            MenuItem::action(tr(lang, "检查更新", "Check updates"), CheckUpdates),
            MenuItem::separator(),
            MenuItem::action(tr(lang, "退出", "Quit"), Quit),
        ]),
        Menu::new(tr(lang, "窗口", "Window")).items([
            MenuItem::action(tr(lang, "最小化", "Minimize"), Minimize),
            MenuItem::action(tr(lang, "缩放", "Zoom"), Zoom),
            MenuItem::separator(),
            MenuItem::action(
                tr(lang, "前置全部窗口", "Bring All to Front"),
                BringAllToFront,
            ),
        ]),
    ]
}

#[cfg(target_os = "macos")]
fn minimize_key_window() {
    use objc::{sel, sel_impl};
    perform_key_window_selector(sel!(performMiniaturize:));
}

#[cfg(target_os = "macos")]
fn zoom_key_window() {
    use objc::{sel, sel_impl};
    perform_key_window_selector(sel!(performZoom:));
}

#[cfg(target_os = "macos")]
fn perform_key_window_selector(selector: objc::runtime::Sel) {
    use cocoa::appkit::NSApplication;
    use cocoa::base::{id, nil};
    use objc::{msg_send, sel, sel_impl};

    unsafe {
        let app = NSApplication::sharedApplication(nil);
        let window: id = msg_send![app, keyWindow];
        if window != nil {
            let _: () = msg_send![window, performSelector: selector withObject: nil];
        }
    }
}

#[cfg(target_os = "macos")]
fn arrange_all_windows_in_front() {
    use cocoa::appkit::NSApplication;
    use cocoa::base::nil;
    use objc::{msg_send, sel, sel_impl};

    unsafe {
        let app = NSApplication::sharedApplication(nil);
        let _: () = msg_send![app, arrangeInFront: nil];
    }
}

/// Registers the second top-level menu as `NSApp.windowsMenu` and connects
/// standard responder-chain selectors so macOS populates native window tiling,
/// "Move to <Display>", and the open windows list in every UI language.
#[cfg(target_os = "macos")]
fn configure_native_windows_menu() {
    use cocoa::appkit::NSApplication;
    use cocoa::base::{id, nil};
    use objc::{msg_send, sel, sel_impl};

    unsafe {
        let app = NSApplication::sharedApplication(nil);
        let main_menu: id = msg_send![app, mainMenu];
        if main_menu == nil {
            return;
        }
        let count: isize = msg_send![main_menu, numberOfItems];
        if count < 2 {
            return;
        }
        let window_item: id = msg_send![main_menu, itemAtIndex: 1isize];
        if window_item == nil {
            return;
        }
        let window_menu: id = msg_send![window_item, submenu];
        if window_menu == nil {
            return;
        }
        let item_count: isize = msg_send![window_menu, numberOfItems];
        for (index, selector) in [
            (0isize, sel!(performMiniaturize:)),
            (1isize, sel!(performZoom:)),
            (3isize, sel!(arrangeInFront:)),
        ] {
            if index < item_count {
                let item: id = msg_send![window_menu, itemAtIndex: index];
                if item != nil {
                    let _: () = msg_send![item, setTarget: nil];
                    let _: () = msg_send![item, setAction: selector];
                }
            }
        }
        let _: () = msg_send![app, setWindowsMenu: window_menu];
    }
}

/// Installs the native macOS application menu and global action handlers.
pub fn install(service: &AppService, cx: &mut App) {
    #[cfg(target_os = "macos")]
    {
        cx.on_action(|_: &About, _| tray::queue_command(TrayCommand::ShowAbout));
        cx.on_action(|_: &CheckUpdates, _| tray::queue_command(TrayCommand::ShowUpdates));
        cx.on_action(|_: &Quit, _| tray::queue_command(TrayCommand::Quit));
        cx.on_action(|_: &Minimize, _| minimize_key_window());
        cx.on_action(|_: &Zoom, _| zoom_key_window());
        cx.on_action(|_: &BringAllToFront, _| arrange_all_windows_in_front());
        cx.bind_keys([
            KeyBinding::new("cmd-q", Quit, None),
            KeyBinding::new("cmd-m", Minimize, None),
        ]);
        *INSTALLED_LANGUAGE.lock() = None;
        sync(service.settings().language, cx);
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (service, cx);
}

/// Refreshes native macOS menu labels when the active UI language changes.
pub fn sync(lang: Language, cx: &mut App) {
    #[cfg(target_os = "macos")]
    {
        let mut current = INSTALLED_LANGUAGE.lock();
        if *current == Some(lang) {
            return;
        }
        cx.set_menus(build_menus(lang));
        configure_native_windows_menu();
        *current = Some(lang);
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (lang, cx);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels(menu: &Menu) -> Vec<Option<&str>> {
        menu.items
            .iter()
            .map(|item| match item {
                MenuItem::Separator => None,
                MenuItem::Action { name, .. } => Some(name.as_ref()),
                MenuItem::Submenu(sub) => Some(sub.name.as_ref()),
                MenuItem::SystemMenu(sys) => Some(sys.name.as_ref()),
            })
            .collect()
    }

    #[test]
    fn application_menu_contains_expected_items_in_both_languages() {
        let [zh_app, zh_window] = build_menus(Language::Zh);
        assert_eq!(zh_app.name.as_ref(), "Xrose");
        assert_eq!(
            labels(&zh_app),
            vec![Some("关于"), Some("检查更新"), None, Some("退出")]
        );
        assert_eq!(zh_window.name.as_ref(), "窗口");
        assert_eq!(
            labels(&zh_window),
            vec![Some("最小化"), Some("缩放"), None, Some("前置全部窗口")]
        );

        let [en_app, en_window] = build_menus(Language::En);
        assert_eq!(en_app.name.as_ref(), "Xrose");
        assert_eq!(
            labels(&en_app),
            vec![Some("About"), Some("Check updates"), None, Some("Quit")]
        );
        assert_eq!(en_window.name.as_ref(), "Window");
        assert_eq!(
            labels(&en_window),
            vec![
                Some("Minimize"),
                Some("Zoom"),
                None,
                Some("Bring All to Front"),
            ]
        );

        let action_names: Vec<&str> = zh_app
            .items
            .iter()
            .chain(zh_window.items.iter())
            .filter_map(|item| match item {
                MenuItem::Action { action, .. } => Some(action.name()),
                _ => None,
            })
            .collect();
        assert_eq!(
            action_names,
            vec![
                "xrose::About",
                "xrose::CheckUpdates",
                "xrose::Quit",
                "xrose::Minimize",
                "xrose::Zoom",
                "xrose::BringAllToFront",
            ]
        );
    }
}
