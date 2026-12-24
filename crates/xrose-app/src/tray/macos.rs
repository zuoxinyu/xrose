//! AppKit status item; the dashboard itself is the shared GPUI flyout.

use std::ffi::{c_char, c_void};
use std::sync::Once;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::brand_assets::TrayGlyph;
use block::ConcreteBlock;
use cocoa::appkit::{NSApplication, NSStatusBar, NSVariableStatusItemLength};
use cocoa::base::{BOOL, NO, YES, id, nil};
use cocoa::foundation::{NSAutoreleasePool, NSPoint, NSRect, NSSize, NSString};
use gpui_kit::{Window, point, px};
use objc::declare::ClassDecl;
use objc::runtime::{Object, Sel};
use objc::{class, msg_send, sel, sel_impl};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use xrose_core::AppService;
use xrose_core::service::TrayStatus;

static POPUP_TARGET: AtomicUsize = AtomicUsize::new(0);
static POPUP_OPS: parking_lot::Mutex<Vec<PopupOp>> = parking_lot::Mutex::new(Vec::new());
static PENDING_ANCHOR: parking_lot::Mutex<Option<super::PopupAnchor>> =
    parking_lot::Mutex::new(None);
static LAST_ICON_RECT: parking_lot::Mutex<Option<AppKitRect>> = parking_lot::Mutex::new(None);
static DOCK_ICON_HIDDEN: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, Debug, PartialEq)]
struct AppKitPoint {
    x: f64,
    y: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct AppKitRect {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

impl AppKitRect {
    fn from_ns(rect: NSRect) -> Self {
        Self {
            x: rect.origin.x,
            y: rect.origin.y,
            width: rect.size.width,
            height: rect.size.height,
        }
    }

    fn min_x(self) -> f64 {
        self.x
    }

    fn max_x(self) -> f64 {
        self.x + self.width
    }

    fn min_y(self) -> f64 {
        self.y
    }

    fn max_y(self) -> f64 {
        self.y + self.height
    }

    fn center(self) -> AppKitPoint {
        AppKitPoint {
            x: self.x + self.width / 2.0,
            y: self.y + self.height / 2.0,
        }
    }

    fn is_non_empty(self) -> bool {
        self.width > 0.0 && self.height > 0.0
    }

    fn contains_half_open(self, p: AppKitPoint) -> bool {
        p.x >= self.min_x() && p.x < self.max_x() && p.y >= self.min_y() && p.y < self.max_y()
    }

    fn contains_closed(self, p: AppKitPoint) -> bool {
        p.x >= self.min_x() && p.x <= self.max_x() && p.y >= self.min_y() && p.y <= self.max_y()
    }

    fn squared_distance_to(self, p: AppKitPoint) -> f64 {
        let dx = if p.x < self.min_x() {
            self.min_x() - p.x
        } else if p.x > self.max_x() {
            p.x - self.max_x()
        } else {
            0.0
        };
        let dy = if p.y < self.min_y() {
            self.min_y() - p.y
        } else if p.y > self.max_y() {
            p.y - self.max_y()
        } else {
            0.0
        };
        dx * dx + dy * dy
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct ScreenGeometry {
    frame: AppKitRect,
    visible_frame: AppKitRect,
}

#[derive(Clone, Copy, Debug)]
struct ResolvedAnchor {
    anchor: super::PopupAnchor,
    hit_rect: AppKitRect,
}

enum PopupOp {
    Hide(usize),
    Resize(usize, gpui_kit::Bounds<gpui_kit::Pixels>),
    Show(
        usize,
        gpui_kit::Bounds<gpui_kit::Pixels>,
        tokio::sync::oneshot::Sender<()>,
    ),
    FocusMainWindow(usize),
}

fn screen_index_for_point(screens: &[ScreenGeometry], p: AppKitPoint) -> Option<usize> {
    if screens.is_empty() {
        return None;
    }
    screens
        .iter()
        .position(|screen| screen.frame.contains_half_open(p))
        .or_else(|| {
            screens
                .iter()
                .position(|screen| screen.frame.contains_closed(p))
        })
        .or_else(|| {
            screens
                .iter()
                .enumerate()
                .min_by(|(_, a), (_, b)| {
                    a.frame
                        .squared_distance_to(p)
                        .total_cmp(&b.frame.squared_distance_to(p))
                })
                .map(|(index, _)| index)
        })
}

fn appkit_rect_to_top_left(
    rect: AppKitRect,
    primary_height: f64,
) -> gpui_kit::Bounds<gpui_kit::Pixels> {
    gpui_kit::Bounds::new(
        point(
            px(rect.x as f32),
            px((primary_height - rect.max_y()) as f32),
        ),
        gpui_kit::size(px(rect.width as f32), px(rect.height as f32)),
    )
}

fn top_left_bounds_to_appkit_content_rect(
    bounds: gpui_kit::Bounds<gpui_kit::Pixels>,
    primary_height: f64,
) -> NSRect {
    NSRect::new(
        NSPoint::new(
            f32::from(bounds.origin.x) as f64,
            primary_height - f32::from(bounds.bottom()) as f64,
        ),
        NSSize::new(
            f32::from(bounds.size.width) as f64,
            f32::from(bounds.size.height) as f64,
        ),
    )
}

fn resolve_popup_anchor(
    screens: &[ScreenGeometry],
    button_rect: Option<AppKitRect>,
    event_window_rect: Option<AppKitRect>,
    mouse: Option<AppKitPoint>,
) -> Option<ResolvedAnchor> {
    let primary_height = screens.first()?.frame.height;
    let button_rect = button_rect.filter(|rect| rect.is_non_empty());
    let event_window_rect = event_window_rect.filter(|rect| rect.is_non_empty());
    let mouse_screen = mouse.and_then(|p| screen_index_for_point(screens, p));
    let button_screen = button_rect.and_then(|rect| screen_index_for_point(screens, rect.center()));
    let event_screen =
        event_window_rect.and_then(|rect| screen_index_for_point(screens, rect.center()));

    let (target_idx, anchor_x, anchor_bottom_y, hit_rect) = if let Some(p) = mouse {
        let target_idx = mouse_screen.or(button_screen).unwrap_or(0);
        let screen = screens[target_idx];
        if let Some(rect) = button_rect
            && button_screen == Some(target_idx)
        {
            (target_idx, rect.center().x, rect.min_y(), rect)
        } else if let Some(rect) = event_window_rect
            && event_screen == Some(target_idx)
            && rect.width < screen.frame.width * 0.5
        {
            (target_idx, rect.center().x, rect.min_y(), rect)
        } else {
            // AppKit may keep NSStatusBarWindow on another display while the
            // click occurred on a secondary display's menu bar.
            let menu_bottom = if screen.visible_frame.max_y() < screen.frame.max_y() {
                screen.visible_frame.max_y()
            } else {
                let bar_height = button_rect
                    .map(|rect| rect.height)
                    .filter(|h| *h > 0.0)
                    .unwrap_or(24.0);
                (screen.frame.max_y() - bar_height).min(p.y)
            };
            let hit_width = button_rect
                .map(|rect| rect.width)
                .filter(|w| *w > 0.0)
                .unwrap_or(28.0);
            let hit_height = (screen.frame.max_y() - menu_bottom).max(24.0);
            let hit_rect = AppKitRect {
                x: p.x - hit_width / 2.0,
                y: screen.frame.max_y() - hit_height,
                width: hit_width,
                height: hit_height,
            };
            (target_idx, p.x, menu_bottom, hit_rect)
        }
    } else if let Some(rect) = button_rect {
        let target_idx = button_screen.unwrap_or(0);
        (target_idx, rect.center().x, rect.min_y(), rect)
    } else {
        // Fallback when opened programmatically before AppKit finishes placing
        // the status item: anchor beneath the top-right of the primary menu bar.
        let screen = screens[0];
        let menu_bottom = screen.visible_frame.max_y();
        let anchor_x = (screen.visible_frame.max_x() - 208.0).max(screen.visible_frame.min_x());
        let hit_rect = AppKitRect {
            x: anchor_x - 14.0,
            y: menu_bottom,
            width: 28.0,
            height: (screen.frame.max_y() - menu_bottom).max(24.0),
        };
        (0, anchor_x, menu_bottom, hit_rect)
    };

    let target_screen = screens[target_idx];
    let work_area = appkit_rect_to_top_left(target_screen.visible_frame, primary_height);
    let position = point(
        px(anchor_x as f32),
        px((primary_height - anchor_bottom_y) as f32),
    );
    Some(ResolvedAnchor {
        anchor: super::PopupAnchor {
            position,
            work_area: Some(work_area),
        },
        hit_rect,
    })
}

fn reposition_window_to_screen(
    screens: &[ScreenGeometry],
    current_frame: AppKitRect,
    mouse: AppKitPoint,
    is_fullscreen: bool,
) -> Option<AppKitRect> {
    if is_fullscreen || !current_frame.is_non_empty() {
        return None;
    }
    let target_idx = screen_index_for_point(screens, mouse)?;
    let window_idx = screen_index_for_point(screens, current_frame.center());
    if window_idx == Some(target_idx) {
        return None;
    }
    let visible = screens[target_idx].visible_frame;
    if !visible.is_non_empty() {
        return None;
    }
    let width = current_frame.width.min(visible.width).max(1.0);
    let height = current_frame.height.min(visible.height).max(1.0);
    let x = visible.min_x() + ((visible.width - width) / 2.0).max(0.0);
    let y = visible.min_y() + ((visible.height - height) / 2.0).max(0.0);
    Some(AppKitRect {
        x: x.round(),
        y: y.round(),
        width: width.round(),
        height: height.round(),
    })
}

unsafe fn all_screens() -> Vec<ScreenGeometry> {
    unsafe {
        let screens: id = msg_send![class!(NSScreen), screens];
        if screens == nil {
            return Vec::new();
        }
        let count: usize = msg_send![screens, count];
        let mut out = Vec::with_capacity(count);
        for index in 0..count {
            let screen: id = msg_send![screens, objectAtIndex: index];
            if screen == nil {
                continue;
            }
            let frame: NSRect = msg_send![screen, frame];
            let visible_frame: NSRect = msg_send![screen, visibleFrame];
            out.push(ScreenGeometry {
                frame: AppKitRect::from_ns(frame),
                visible_frame: AppKitRect::from_ns(visible_frame),
            });
        }
        out
    }
}

unsafe fn primary_screen_height() -> Option<f64> {
    unsafe {
        let screens: id = msg_send![class!(NSScreen), screens];
        if screens == nil {
            return None;
        }
        let count: usize = msg_send![screens, count];
        if count == 0 {
            return None;
        }
        let primary: id = msg_send![screens, objectAtIndex: 0usize];
        if primary == nil {
            return None;
        }
        let frame: NSRect = msg_send![primary, frame];
        Some(frame.size.height)
    }
}

unsafe fn apply_popup_frame(native: id, bounds: gpui_kit::Bounds<gpui_kit::Pixels>) {
    unsafe {
        let Some(primary_height) = primary_screen_height() else {
            return;
        };
        let content_rect = top_left_bounds_to_appkit_content_rect(bounds, primary_height);
        let frame_rect: NSRect = msg_send![native, frameRectForContentRect: content_rect];
        let _: () = msg_send![native, setFrame: frame_rect display: YES];
    }
}

unsafe fn string(value: &str) -> id {
    unsafe {
        let value = NSString::alloc(nil).init_str(value);
        msg_send![value, autorelease]
    }
}

fn post_popup(operation: PopupOp) {
    POPUP_OPS.lock().push(operation);
    let target = POPUP_TARGET.load(Ordering::Relaxed) as id;
    if target != nil {
        unsafe {
            let _: () = msg_send![target, performSelector: sel!(flushPopup:) withObject: nil afterDelay: 0.0_f64];
        }
    }
}

extern "C" fn flush_popup(_this: &Object, _sel: Sel, _sender: id) {
    let operations = std::mem::take(&mut *POPUP_OPS.lock());
    unsafe {
        let pool = NSAutoreleasePool::new(nil);
        for operation in operations {
            match operation {
                PopupOp::Hide(native) => {
                    let _: () = msg_send![native as id, orderOut: nil];
                }
                PopupOp::Resize(native, bounds) => {
                    apply_popup_frame(native as id, bounds);
                }
                PopupOp::Show(native, bounds, shown) => {
                    let native = native as id;
                    apply_popup_frame(native, bounds);
                    let app = NSApplication::sharedApplication(nil);
                    let _: () = msg_send![app, activateIgnoringOtherApps: YES];
                    let shown = std::cell::Cell::new(Some(shown));
                    let completion = ConcreteBlock::new(move || {
                        if let Some(shown) = shown.take() {
                            let _ = shown.send(());
                        }
                    })
                    .copy();
                    let _: () = msg_send![class!(NSAnimationContext), beginGrouping];
                    let context: id = msg_send![class!(NSAnimationContext), currentContext];
                    let _: () = msg_send![context, setCompletionHandler: &*completion];
                    let _: () = msg_send![native, makeKeyAndOrderFront: nil];
                    let _: () = msg_send![class!(NSAnimationContext), endGrouping];
                }
                PopupOp::FocusMainWindow(native) => {
                    let win = native as id;
                    let visible: BOOL = msg_send![win, isVisible];
                    if visible == YES {
                        let app = NSApplication::sharedApplication(nil);
                        let _: () = msg_send![app, activateIgnoringOtherApps: YES];
                        let _: () = msg_send![win, makeKeyAndOrderFront: nil];
                    }
                }
            }
        }
        let _: () = msg_send![pool, drain];
    }
}

static MAIN_WINDOW: AtomicUsize = AtomicUsize::new(0);
static STATUS_ITEM: AtomicUsize = AtomicUsize::new(0);
static READY: AtomicBool = AtomicBool::new(false);

extern "C" fn toggle_popup(_this: &Object, _sel: Sel, sender: id) {
    unsafe {
        let screens = all_screens();
        let mouse: NSPoint = msg_send![class!(NSEvent), mouseLocation];
        let button = if sender != nil {
            sender
        } else {
            let item = STATUS_ITEM.load(Ordering::Relaxed) as id;
            if item != nil {
                msg_send![item, button]
            } else {
                nil
            }
        };
        let button_rect = button_screen_rect(button);
        let app = NSApplication::sharedApplication(nil);
        let event: id = msg_send![app, currentEvent];
        let event_window_rect = if event != nil {
            let event_window: id = msg_send![event, window];
            if event_window != nil {
                let frame: NSRect = msg_send![event_window, frame];
                Some(AppKitRect::from_ns(frame))
            } else {
                None
            }
        } else {
            None
        };
        if let Some(resolved) = resolve_popup_anchor(
            &screens,
            button_rect,
            event_window_rect,
            Some(AppKitPoint {
                x: mouse.x,
                y: mouse.y,
            }),
        ) {
            *PENDING_ANCHOR.lock() = Some(resolved.anchor);
            *LAST_ICON_RECT.lock() = Some(resolved.hit_rect);
        }
    }
    super::queue_command(super::TrayCommand::TogglePopup);
}

fn format_fixed_speed(bytes_per_sec: u64) -> String {
    if bytes_per_sec == 0 {
        return "   0 B/s".to_string();
    }
    if bytes_per_sec < 1000 {
        return format!("{:>4} B/s", bytes_per_sec);
    }
    let kb = bytes_per_sec as f64 / 1024.0;
    if kb < 9.95 {
        return format!("{:>4.1} K/s", kb);
    }
    if kb < 999.5 {
        return format!("{:>4.0} K/s", kb);
    }
    let mb = kb / 1024.0;
    if mb < 9.95 {
        return format!("{:>4.1} M/s", mb);
    }
    if mb < 999.5 {
        return format!("{:>4.0} M/s", mb);
    }
    let gb = mb / 1024.0;
    if gb < 9.95 {
        return format!("{:>4.1} G/s", gb);
    }
    format!("{:>4.0} G/s", gb.min(999.0))
}

unsafe fn build_logo_image(glyph: TrayGlyph) -> id {
    let png_bytes = glyph.png();
    unsafe {
        let data: id = msg_send![
            class!(NSData),
            dataWithBytes: png_bytes.as_ptr() as *const c_void
            length: png_bytes.len()
        ];
        if data == nil {
            return nil;
        }
        let image: id = msg_send![class!(NSImage), alloc];
        let image: id = msg_send![image, initWithData: data];
        if image != nil {
            let _: () = msg_send![image, setSize: NSSize::new(18.0, 18.0)];
            let _: () = msg_send![image, setTemplate: NO];
        }
        image
    }
}

/// Menu bar appearance can differ from the app theme (for example over a dark wallpaper).
unsafe fn light_menu_ink(button: id) -> bool {
    unsafe {
        let appearance: id = msg_send![button, effectiveAppearance];
        let dark = string("NSAppearanceNameDarkAqua");
        let names = [dark, string("NSAppearanceNameAqua")];
        let choices: id =
            msg_send![class!(NSArray), arrayWithObjects: names.as_ptr() count: names.len()];
        let best: id = msg_send![appearance, bestMatchFromAppearancesWithNames: choices];
        let matches: BOOL = msg_send![best, isEqualToString: dark];
        matches == YES
    }
}

unsafe fn build_speed_image(logo: id, up_speed: u64, down_speed: u64, light_ink: bool) -> id {
    unsafe {
        let size = NSSize::new(80.0, 22.0);
        let image: id = msg_send![class!(NSImage), alloc];
        let image: id = msg_send![image, initWithSize: size];
        if image == nil {
            return nil;
        }
        let _: () = msg_send![image, lockFocus];

        if logo != nil {
            let logo_rect = NSRect::new(NSPoint::new(2.0, 2.0), NSSize::new(18.0, 18.0));
            let _: () = msg_send![logo, drawInRect: logo_rect];
        }

        let font: id = msg_send![
            class!(NSFont),
            monospacedSystemFontOfSize: 9.0f64
            weight: 0.0f64
        ];
        let color: id = if light_ink {
            msg_send![class!(NSColor), whiteColor]
        } else {
            msg_send![class!(NSColor), blackColor]
        };
        if font != nil && color != nil {
            let font_key = string("NSFont");
            let color_key = string("NSColor");
            let keys = [font_key, color_key];
            let objects = [font, color];
            let attrs: id = msg_send![
                class!(NSDictionary),
                dictionaryWithObjects: objects.as_ptr()
                forKeys: keys.as_ptr()
                count: 2usize
            ];
            if attrs != nil {
                let up_text = format!("↑{}", format_fixed_speed(up_speed));
                let down_text = format!("↓{}", format_fixed_speed(down_speed));
                let up_ns = string(&up_text);
                let down_ns = string(&down_text);
                let up_pt = NSPoint::new(24.0, 11.0);
                let down_pt = NSPoint::new(24.0, 1.0);
                let _: () = msg_send![up_ns, drawAtPoint: up_pt withAttributes: attrs];
                let _: () = msg_send![down_ns, drawAtPoint: down_pt withAttributes: attrs];
            }
        }

        let _: () = msg_send![image, unlockFocus];
        let _: () = msg_send![image, setTemplate: NO];
        image
    }
}

pub struct Backend {
    item: id,
    target: id,
    last_status: Option<TrayStatus>,
    glyph: TrayGlyph,
    speed_display: Option<(u64, u64, bool)>,
    logo_image: id,
}

impl Backend {
    pub fn new(service: &AppService) -> Option<Self> {
        unsafe {
            static REGISTER: Once = Once::new();
            REGISTER.call_once(|| {
                let mut decl = ClassDecl::new("XroseFlyoutTarget", class!(NSObject))
                    .expect("status target class");
                decl.add_method(
                    sel!(togglePopup:),
                    toggle_popup as extern "C" fn(&Object, Sel, id),
                );
                decl.add_method(
                    sel!(flushPopup:),
                    flush_popup as extern "C" fn(&Object, Sel, id),
                );
                decl.register();
            });
            let pool = NSAutoreleasePool::new(nil);
            let bar = NSStatusBar::systemStatusBar(nil);
            let item = bar.statusItemWithLength_(NSVariableStatusItemLength);
            if item == nil {
                let _: () = msg_send![pool, drain];
                return None;
            }
            let _: () = msg_send![item, retain];
            let target: id = msg_send![class!(XroseFlyoutTarget), new];
            POPUP_TARGET.store(target as usize, Ordering::Relaxed);
            let button: id = msg_send![item, button];
            let _: () = msg_send![button, setTarget: target];
            let _: () = msg_send![button, setAction: sel!(togglePopup:)];
            let _: isize = msg_send![button, sendActionOn: (1u64 << 2) | (1u64 << 4)];

            let glyph = TrayGlyph::new(&service.tray_status(), light_menu_ink(button));
            let logo_image = build_logo_image(glyph);
            if logo_image != nil {
                let _: () = msg_send![button, setImage: logo_image];
                let _: () = msg_send![button, setImagePosition: 1usize]; // NSImageOnly = 1
            }
            let _: () = msg_send![button, setTitle: string("")];
            STATUS_ITEM.store(item as usize, Ordering::Relaxed);
            READY.store(true, Ordering::Relaxed);
            let _: () = msg_send![pool, drain];
            Some(Self {
                item,
                target,
                last_status: None,
                glyph,
                speed_display: None,
                logo_image,
            })
        }
    }

    pub fn tick(
        &mut self,
        service: &AppService,
        _cx: &gpui_kit::App,
    ) -> Option<super::TrayCommand> {
        let status = service.tray_status();
        unsafe {
            let pool = NSAutoreleasePool::new(nil);
            let button: id = msg_send![self.item, button];
            let white_ink = light_menu_ink(button);
            let glyph = TrayGlyph::new(&status, white_ink);
            let speeds = (status.phase.is_alive() && status.show_speed).then_some((
                status.up_speed,
                status.down_speed,
                white_ink,
            ));
            let changed = glyph != self.glyph;
            if changed {
                let image = build_logo_image(glyph);
                if image != nil {
                    let _: () = msg_send![self.logo_image, release];
                    self.logo_image = image;
                    self.glyph = glyph;
                }
            }
            if changed || speeds != self.speed_display {
                if let Some((up, down, light_ink)) = speeds {
                    let image = build_speed_image(self.logo_image, up, down, light_ink);
                    if image != nil {
                        let _: () = msg_send![button, setImage: image];
                        let _: () = msg_send![image, release];
                        let _: () = msg_send![self.item, setLength: 82.0f64];
                    }
                } else {
                    let _: () = msg_send![button, setImage: self.logo_image];
                    let _: () = msg_send![self.item, setLength: NSVariableStatusItemLength];
                }
                self.speed_display = speeds;
            }
            if self.last_status != Some(status) {
                let tip = super::dashboard::tooltip(&status);
                let _: () = msg_send![button, setToolTip: string(&tip)];
                self.last_status = Some(status);
            }
            let _: () = msg_send![pool, drain];
        }
        None
    }
}

impl Drop for Backend {
    fn drop(&mut self) {
        READY.store(false, Ordering::Relaxed);
        STATUS_ITEM.store(0, Ordering::Relaxed);
        POPUP_TARGET.store(0, Ordering::Relaxed);
        *PENDING_ANCHOR.lock() = None;
        *LAST_ICON_RECT.lock() = None;
        unsafe {
            let bar = NSStatusBar::systemStatusBar(nil);
            let _: () = msg_send![bar, removeStatusItem: self.item];
            let _: () = msg_send![self.item, release];
            let _: () = msg_send![self.target, release];
            if self.logo_image != nil {
                let _: () = msg_send![self.logo_image, release];
            }
        }
    }
}

pub fn available() -> bool {
    READY.load(Ordering::Relaxed)
}

pub fn init_dock_icon_hidden(hidden: bool) {
    DOCK_ICON_HIDDEN.store(hidden, Ordering::Relaxed);
}

pub fn set_dock_icon_hidden(hidden: bool, cx: &mut gpui_kit::App) {
    let effective = hidden && available();
    if DOCK_ICON_HIDDEN.swap(effective, Ordering::Relaxed) == effective {
        return;
    }
    let policy = if effective {
        gpui_kit::ActivationPolicy::Accessory
    } else {
        gpui_kit::ActivationPolicy::Regular
    };
    cx.set_activation_policy(policy);
    if !effective {
        crate::app_icon::install();
    }
    let main_window = MAIN_WINDOW.load(Ordering::Relaxed);
    if main_window != 0 {
        unsafe {
            let visible: BOOL = msg_send![main_window as id, isVisible];
            if visible == YES {
                post_popup(PopupOp::FocusMainWindow(main_window));
            }
        }
    }
}

pub fn register_main_window(window: &Window) {
    if let Ok(handle) = HasWindowHandle::window_handle(window) {
        if let RawWindowHandle::AppKit(raw) = handle.as_raw() {
            unsafe {
                let view = raw.ns_view.as_ptr() as id;
                let window: id = msg_send![view, window];
                MAIN_WINDOW.store(window as usize, Ordering::Relaxed);
                crate::app_icon::setup_window_icon(window);
            }
        }
    }
}

pub fn hide_main_window() {
    let window = MAIN_WINDOW.load(Ordering::Relaxed) as id;
    if window != nil {
        unsafe {
            let _: () = msg_send![window, orderOut: nil];
        }
    }
}

unsafe fn move_main_window_to_current_screen(window: id) {
    unsafe {
        let screens = all_screens();
        if screens.is_empty() {
            return;
        }
        let style_mask: usize = msg_send![window, styleMask];
        let is_fullscreen = (style_mask & (1 << 14)) != 0; // NSWindowStyleMaskFullScreen
        let current_frame = AppKitRect::from_ns(msg_send![window, frame]);
        let raw_mouse: NSPoint = msg_send![class!(NSEvent), mouseLocation];
        let mouse = AppKitPoint {
            x: raw_mouse.x,
            y: raw_mouse.y,
        };
        if let Some(target) =
            reposition_window_to_screen(&screens, current_frame, mouse, is_fullscreen)
        {
            let frame = NSRect::new(
                NSPoint::new(target.x, target.y),
                NSSize::new(target.width, target.height),
            );
            let _: () = msg_send![window, setFrame: frame display: YES];
        }
    }
}

pub fn show_main_window() {
    let window = MAIN_WINDOW.load(Ordering::Relaxed) as id;
    if window != nil {
        unsafe {
            let minimized: BOOL = msg_send![window, isMiniaturized];
            if minimized == YES {
                let _: () = msg_send![window, deminiaturize: nil];
            }
            move_main_window_to_current_screen(window);
            let app = NSApplication::sharedApplication(nil);
            let _: () = msg_send![app, activateIgnoringOtherApps: YES];
            let _: () = msg_send![window, makeKeyAndOrderFront: nil];
        }
    }
}

unsafe fn button_screen_rect(button: id) -> Option<AppKitRect> {
    if button == nil {
        return None;
    }
    unsafe {
        let window: id = msg_send![button, window];
        if window == nil {
            return None;
        }
        // Before AppKit finishes laying out a newly created status item, its
        // NSStatusBarWindow reports zero height at the origin; ignore that
        // unplaced geometry instead of anchoring to y < 0.
        let window_frame = AppKitRect::from_ns(msg_send![window, frame]);
        if !window_frame.is_non_empty() {
            return None;
        }
        let bounds: NSRect = msg_send![button, bounds];
        let in_window: NSRect = msg_send![button, convertRect: bounds toView: nil];
        let on_screen: NSRect = msg_send![window, convertRectToScreen: in_window];
        let rect = AppKitRect::from_ns(on_screen);
        if rect.is_non_empty() {
            Some(rect)
        } else {
            Some(window_frame)
        }
    }
}

unsafe fn icon_frame() -> Option<AppKitRect> {
    let item = STATUS_ITEM.load(Ordering::Relaxed) as id;
    if item == nil {
        return None;
    }
    unsafe {
        let button: id = msg_send![item, button];
        button_screen_rect(button)
    }
}

pub fn popup_anchor() -> Option<super::PopupAnchor> {
    if let Some(anchor) = PENDING_ANCHOR.lock().take() {
        return Some(anchor);
    }
    unsafe {
        let screens = all_screens();
        let rect = icon_frame();
        let resolved = resolve_popup_anchor(&screens, rect, None, None)?;
        *LAST_ICON_RECT.lock() = Some(resolved.hit_rect);
        Some(resolved.anchor)
    }
}

pub fn pointer_on_icon() -> bool {
    unsafe {
        let raw: NSPoint = msg_send![class!(NSEvent), mouseLocation];
        let p = AppKitPoint { x: raw.x, y: raw.y };
        if let Some(rect) = icon_frame()
            && rect.contains_closed(p)
        {
            return true;
        }
        if let Some(rect) = *LAST_ICON_RECT.lock()
            && rect.contains_closed(p)
        {
            return true;
        }
        false
    }
}

pub fn setup_window() {
    setup_macos_window();
}

unsafe extern "C" {
    fn class_replaceMethod(
        cls: *const objc::runtime::Class,
        name: Sel,
        imp: objc::runtime::Imp,
        types: *const c_char,
    ) -> objc::runtime::Imp;
}

extern "C" fn custom_blurred_view_update_layer(this: &Object, _sel: Sel) {
    unsafe {
        let superclass = class!(NSVisualEffectView);
        let _: () = msg_send![super(this, superclass), updateLayer];
        let layer: id = msg_send![this, layer];
        if layer != nil {
            let sublayers: id = msg_send![layer, sublayers];
            if sublayers != nil {
                let count: usize = msg_send![sublayers, count];
                for i in 0..count {
                    let sl: id = msg_send![sublayers, objectAtIndex: i];
                    let _: () = msg_send![sl, setHidden: cocoa::base::NO];
                }
            }
        }
    }
}

pub fn setup_macos_window() {
    unsafe {
        let pool = NSAutoreleasePool::new(nil);
        static SWIZZLE_ONCE: Once = Once::new();
        SWIZZLE_ONCE.call_once(|| {
            if let Some(cls) = objc::runtime::Class::get("BlurredView") {
                let types = b"v@:\0";
                class_replaceMethod(
                    cls as *const _,
                    sel!(updateLayer),
                    std::mem::transmute::<extern "C" fn(&Object, Sel), objc::runtime::Imp>(
                        custom_blurred_view_update_layer,
                    ),
                    types.as_ptr() as *const _,
                );
            }
        });

        let app = NSApplication::sharedApplication(nil);
        let windows: id = msg_send![app, windows];
        let count: usize = msg_send![windows, count];
        for i in 0..count {
            let win: id = msg_send![windows, objectAtIndex: i];
            if win as usize == MAIN_WINDOW.load(Ordering::Relaxed) {
                let mask: usize = msg_send![win, styleMask];
                let full_size_mask: usize = 1 << 15; // NSWindowStyleMaskFullSizeContentView
                let _: () = msg_send![win, setStyleMask: mask | full_size_mask];
                let _: () = msg_send![win, setTitlebarAppearsTransparent: YES];
                let _: () = msg_send![win, setOpaque: cocoa::base::NO];
                let _: () = msg_send![win, setHasShadow: YES];
                let clear_color: id = msg_send![class!(NSColor), clearColor];
                let _: () = msg_send![win, setBackgroundColor: clear_color];
                let _: () = msg_send![win, setMovableByWindowBackground: cocoa::base::NO];

                let content_view: id = msg_send![win, contentView];
                configure_views_tree(content_view);
            }
        }
        let _: () = msg_send![pool, drain];
    }
}

unsafe fn configure_views_tree(view: id) {
    if view == nil {
        return;
    }
    let is_effect: BOOL = msg_send![view, isKindOfClass: class!(NSVisualEffectView)];
    if is_effect == YES {
        // Material 7: NSVisualEffectMaterialSidebar.
        let _: () = msg_send![view, setMaterial: 7isize];
        let _: () = msg_send![view, setBlendingMode: 0isize]; // BehindWindow
        let _: () = msg_send![view, setState: 1isize]; // Active
        let _: () = msg_send![view, setWantsLayer: YES];
    }

    let layer: id = msg_send![view, layer];
    if layer != nil {
        let _: () = msg_send![layer, setOpaque: cocoa::base::NO];
        let sublayers: id = msg_send![layer, sublayers];
        if sublayers != nil {
            let sl_count: usize = msg_send![sublayers, count];
            for s in 0..sl_count {
                let sl: id = msg_send![sublayers, objectAtIndex: s];
                let _: () = msg_send![sl, setHidden: cocoa::base::NO];
            }
        }
    }

    let subviews: id = msg_send![view, subviews];
    if subviews != nil {
        let count: usize = msg_send![subviews, count];
        for i in 0..count {
            let sub: id = msg_send![subviews, objectAtIndex: i];
            unsafe { configure_views_tree(sub) };
        }
    }
}

fn native_window(window: &Window) -> Option<id> {
    let handle = HasWindowHandle::window_handle(window).ok()?;
    if let RawWindowHandle::AppKit(raw) = handle.as_raw() {
        unsafe {
            let view = raw.ns_view.as_ptr() as id;
            Some(msg_send![view, window])
        }
    } else {
        None
    }
}

pub fn hide_popup(window: &mut Window) {
    *LAST_ICON_RECT.lock() = None;
    if let Some(native) = native_window(window) {
        post_popup(PopupOp::Hide(native as usize));
    }
}

pub fn hide_popup_immediately(window: &mut Window) {
    hide_popup(window);
}

pub fn show_popup(
    window: &mut Window,
    bounds: gpui_kit::Bounds<gpui_kit::Pixels>,
    shown: tokio::sync::oneshot::Sender<()>,
) {
    if let Some(native) = native_window(window) {
        post_popup(PopupOp::Show(native as usize, bounds, shown));
    }
}

pub fn resize_popup(window: &mut Window, bounds: gpui_kit::Bounds<gpui_kit::Pixels>) {
    if let Some(native) = native_window(window) {
        post_popup(PopupOp::Resize(native as usize, bounds));
    }
}

pub fn wake_existing(paths: &xrose_core::paths::AppPaths) -> bool {
    xrose_core::system::SingleInstance::notify_existing(&paths.lock_file())
}

#[cfg(test)]
mod tests {
    use super::{
        AppKitPoint, AppKitRect, ScreenGeometry, format_fixed_speed, reposition_window_to_screen,
        resolve_popup_anchor, top_left_bounds_to_appkit_content_rect,
    };
    use gpui_kit::{Bounds, point, px, size};

    fn screen(
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        menu_bar: f64,
        dock_bottom: f64,
    ) -> ScreenGeometry {
        ScreenGeometry {
            frame: AppKitRect {
                x,
                y,
                width,
                height,
            },
            visible_frame: AppKitRect {
                x,
                y: y + dock_bottom,
                width,
                height: height - menu_bar - dock_bottom,
            },
        }
    }

    #[test]
    fn fixed_speed_always_returns_eight_ascii_chars() {
        for sample in [
            0,
            1,
            9,
            188,
            999,
            1000,
            1024,
            3993,
            10_180,
            10_240,
            512_000,
            1_023_488,
            1_048_576,
            10_485_760,
            999_000_000,
            1_073_741_824,
            100_000_000_000,
            u64::MAX,
        ] {
            let formatted = format_fixed_speed(sample);
            assert_eq!(
                formatted.len(),
                8,
                "expected 8 chars for {sample}, got {formatted:?}"
            );
            assert!(formatted.is_ascii());
            assert!(formatted.starts_with(' '));
        }
    }

    #[test]
    fn popup_anchor_follows_secondary_screen_across_all_arrangements() {
        let primary = screen(0.0, 0.0, 1728.0, 1117.0, 37.0, 70.0);
        let arrangements = [
            // Secondary monitor to the right and taller than primary.
            screen(1728.0, 0.0, 2560.0, 1440.0, 25.0, 0.0),
            // Secondary monitor to the left with a negative vertical offset.
            screen(-1920.0, -200.0, 1920.0, 1080.0, 25.0, 0.0),
            // Secondary monitor stacked above primary.
            screen(0.0, 1117.0, 2560.0, 1440.0, 25.0, 0.0),
            // Secondary monitor stacked below primary.
            screen(0.0, -1080.0, 1920.0, 1080.0, 25.0, 0.0),
        ];

        for secondary in arrangements {
            let screens = [primary, secondary];
            let icon = AppKitRect {
                x: secondary.frame.max_x() - 120.0,
                y: secondary.visible_frame.max_y(),
                width: 30.0,
                height: 25.0,
            };
            let click = AppKitPoint {
                x: icon.center().x,
                y: secondary.frame.max_y(), // Exact top edge pixel of the secondary screen.
            };
            let resolved = resolve_popup_anchor(&screens, Some(icon), None, Some(click))
                .expect("secondary anchor");
            let work = resolved.anchor.work_area.expect("work area");
            let popup = crate::tray::popup::popup_bounds(
                Some(resolved.anchor.position),
                work,
                size(px(400.), px(520.)),
            );
            let appkit = top_left_bounds_to_appkit_content_rect(popup, primary.frame.height);
            assert!(appkit.origin.x >= secondary.visible_frame.min_x() + 7.9);
            assert!(appkit.origin.x + appkit.size.width <= secondary.visible_frame.max_x() - 7.9);
            assert!(appkit.origin.y >= secondary.visible_frame.min_y() + 7.9);
            assert!(
                (appkit.origin.y + appkit.size.height - (secondary.visible_frame.max_y() - 8.0))
                    .abs()
                    < 0.5
            );
        }
    }

    #[test]
    fn popup_anchor_prefers_clicked_monitor_when_status_window_stays_on_primary() {
        let primary = screen(0.0, 0.0, 1728.0, 1117.0, 37.0, 70.0);
        let secondary = screen(1728.0, 0.0, 2560.0, 1440.0, 25.0, 0.0);
        let screens = [primary, secondary];
        let primary_button = AppKitRect {
            x: 1500.0,
            y: 1080.0,
            width: 30.0,
            height: 37.0,
        };
        let click_on_secondary = AppKitPoint {
            x: 3800.0,
            y: 1428.0,
        };

        let resolved = resolve_popup_anchor(
            &screens,
            Some(primary_button),
            None,
            Some(click_on_secondary),
        )
        .expect("fallback secondary anchor");
        let work = resolved.anchor.work_area.expect("work area");
        assert_eq!(
            work,
            Bounds::new(
                point(px(1728.0), px(1117.0 - 1415.0)),
                size(px(2560.0), px(1415.0)),
            )
        );
        assert_eq!(f32::from(resolved.anchor.position.x), 3800.0);
        assert!(resolved.hit_rect.contains_closed(click_on_secondary));
    }

    #[test]
    fn popup_anchor_uses_cloned_event_window_when_it_is_on_clicked_screen() {
        let primary = screen(0.0, 0.0, 1728.0, 1117.0, 37.0, 70.0);
        let secondary = screen(-1920.0, 0.0, 1920.0, 1080.0, 25.0, 0.0);
        let screens = [primary, secondary];
        let primary_button = AppKitRect {
            x: 1500.0,
            y: 1080.0,
            width: 30.0,
            height: 37.0,
        };
        let cloned_event_win = AppKitRect {
            x: -320.0,
            y: 1055.0,
            width: 82.0,
            height: 25.0,
        };
        let click = AppKitPoint {
            x: -290.0,
            y: 1068.0,
        };

        let resolved = resolve_popup_anchor(
            &screens,
            Some(primary_button),
            Some(cloned_event_win),
            Some(click),
        )
        .expect("cloned event window anchor");
        assert_eq!(f32::from(resolved.anchor.position.x), -279.0);
        assert_eq!(resolved.hit_rect, cloned_event_win);
    }

    #[test]
    fn popup_anchor_handles_autohidden_menu_bar_without_overlapping_icon() {
        let primary = screen(0.0, 0.0, 1512.0, 982.0, 0.0, 0.0);
        let icon = AppKitRect {
            x: 1200.0,
            y: 957.0,
            width: 28.0,
            height: 25.0,
        };
        let resolved = resolve_popup_anchor(
            &[primary],
            Some(icon),
            None,
            Some(AppKitPoint {
                x: 1214.0,
                y: 969.0,
            }),
        )
        .expect("autohidden anchor");
        let work = resolved.anchor.work_area.expect("work area");
        let popup = crate::tray::popup::popup_bounds(
            Some(resolved.anchor.position),
            work,
            size(px(400.), px(500.)),
        );
        let appkit = top_left_bounds_to_appkit_content_rect(popup, primary.frame.height);
        assert!((appkit.origin.y + appkit.size.height - (957.0 - 8.0)).abs() < 0.5);
    }

    #[test]
    fn popup_anchor_falls_back_below_primary_menu_bar_when_icon_is_unplaced() {
        let primary = screen(0.0, 0.0, 1920.0, 1080.0, 30.0, 60.0);
        let resolved = resolve_popup_anchor(&[primary], None, None, None)
            .expect("unplaced icon fallback anchor");
        let work = resolved.anchor.work_area.expect("work area");
        let popup = crate::tray::popup::popup_bounds(
            Some(resolved.anchor.position),
            work,
            size(px(400.), px(484.)),
        );
        let appkit = top_left_bounds_to_appkit_content_rect(popup, primary.frame.height);
        // Should sit 8pt below the 30pt menu bar at the top-right, never flipped to bottom.
        assert!((appkit.origin.y + appkit.size.height - (1050.0 - 8.0)).abs() < 0.5);
        assert!((appkit.origin.x - (1920.0 - 400.0 - 8.0)).abs() < 0.5);
    }

    #[test]
    fn main_window_moves_centered_to_pointer_screen_only_when_on_another_display() {
        let primary = screen(0.0, 0.0, 2560.0, 1440.0, 30.0, 0.0);
        let secondary = screen(-1560.0, 400.0, 1560.0, 1040.0, 30.0, 60.0);
        let screens = [primary, secondary];
        let on_primary = AppKitRect {
            x: 680.0,
            y: 305.0,
            width: 1200.0,
            height: 800.0,
        };

        // Already on the pointer's screen: keep user's exact position and size.
        assert_eq!(
            reposition_window_to_screen(
                &screens,
                on_primary,
                AppKitPoint {
                    x: 1000.0,
                    y: 700.0
                },
                false,
            ),
            None
        );

        // Pointer is on secondary screen: center inside secondary visible frame.
        let moved = reposition_window_to_screen(
            &screens,
            on_primary,
            AppKitPoint {
                x: -400.0,
                y: 1200.0,
            },
            false,
        )
        .expect("window should move to secondary display");
        assert_eq!(
            moved,
            AppKitRect {
                x: -1380.0,
                y: 535.0,
                width: 1200.0,
                height: 800.0,
            }
        );

        // Oversized window clamps to the smaller target display's visible frame.
        let oversized = AppKitRect {
            x: 100.0,
            y: 100.0,
            width: 2200.0,
            height: 1200.0,
        };
        let clamped = reposition_window_to_screen(
            &screens,
            oversized,
            AppKitPoint {
                x: -400.0,
                y: 1200.0,
            },
            false,
        )
        .expect("oversized window should clamp to target visible frame");
        assert_eq!(clamped, secondary.visible_frame);

        // Native fullscreen windows are never moved across displays.
        assert_eq!(
            reposition_window_to_screen(
                &screens,
                on_primary,
                AppKitPoint {
                    x: -400.0,
                    y: 1200.0,
                },
                true,
            ),
            None
        );
    }
}
