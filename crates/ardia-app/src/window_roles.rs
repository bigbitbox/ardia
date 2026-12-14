use ardia_engine::NativeWindowHandle;
use ardia_state::WindowId;
use ardia_state::windows::WindowKind;
use ardia_ui::host::UtilityWindowKind;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowRole {
    Dialog,
    Floating,
}

impl WindowRole {
    pub const fn subrole(self) -> &'static str {
        match self {
            WindowRole::Dialog => "AXDialog",
            WindowRole::Floating => "AXFloatingWindow",
        }
    }
}

pub const STANDARD_SUBROLE: &str = "AXStandardWindow";

pub fn utility_role(kind: UtilityWindowKind) -> WindowRole {
    match kind {
        UtilityWindowKind::Settings
        | UtilityWindowKind::Import
        | UtilityWindowKind::Onboarding
        | UtilityWindowKind::Intro => WindowRole::Dialog,
        UtilityWindowKind::PluginInspector => WindowRole::Floating,
    }
}

pub fn browser_role(kind: WindowKind) -> Option<WindowRole> {
    (kind == WindowKind::LittleArdia).then_some(WindowRole::Floating)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowLayer {
    Normal,
    AboveOtherApps,
}

pub const NORMAL_LEVEL: isize = 0;
pub const FLOATING_LEVEL: isize = 3;

impl WindowLayer {
    pub const fn level(self) -> isize {
        match self {
            WindowLayer::Normal => NORMAL_LEVEL,
            WindowLayer::AboveOtherApps => FLOATING_LEVEL,
        }
    }
}

pub fn browser_layer(kind: WindowKind) -> WindowLayer {
    if kind == WindowKind::LittleArdia {
        WindowLayer::AboveOtherApps
    } else {
        WindowLayer::Normal
    }
}

pub fn utility_layer(floating_window_open: bool) -> WindowLayer {
    if floating_window_open {
        WindowLayer::AboveOtherApps
    } else {
        WindowLayer::Normal
    }
}

pub fn keep_above_other_apps(window: NativeWindowHandle) -> bool {
    #[cfg(target_os = "macos")]
    {
        mac::keep_above_other_apps(window.0.cast())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = window;
        false
    }
}

pub fn open_above_floating_windows(window: NativeWindowHandle) -> WindowLayer {
    #[cfg(target_os = "macos")]
    {
        mac::open_above_floating_windows(window.0.cast())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = window;
        WindowLayer::Normal
    }
}

pub fn mark_browser_window(
    handle: gpui::AnyWindowHandle,
    window: &WindowId,
    kind: WindowKind,
    cx: &mut gpui::App,
) {
    let role = browser_role(kind);
    let layer = browser_layer(kind);
    let kept = handle
        .update(cx, |_, native_window, _| {
            let native = crate::window_frames::utility_native(native_window)?;
            if let Some(role) = role {
                float_for_window_managers(native, role);
            }
            Some(layer == WindowLayer::AboveOtherApps && keep_above_other_apps(native))
        })
        .ok()
        .flatten()
        .unwrap_or(false);
    if kept {
        ardia_ui::sidebar::strip_drag::note_window_floating(window, true);
    }
}

pub fn float_utility(window: &mut gpui::Window, kind: UtilityWindowKind) {
    if let Some(native) = crate::window_frames::utility_native(window) {
        float_for_window_managers(native, utility_role(kind));
        open_above_floating_windows(native);
    }
}

pub fn bring_app_forward(background: bool, cx: &mut gpui::App) {
    #[cfg(target_os = "macos")]
    if !background {
        cx.activate(true);
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (background, cx);
}

pub fn float_for_window_managers(window: NativeWindowHandle, role: WindowRole) {
    #[cfg(target_os = "macos")]
    mac::mark(window.0.cast(), role);
    #[cfg(not(target_os = "macos"))]
    let _ = (window, role);
}

pub fn subrole_of(window: NativeWindowHandle) -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        mac::subrole(window.0.cast())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = window;
        None
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use std::ffi::c_void;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicPtr, Ordering};

    use block2::{Block, RcBlock};
    use objc2::ffi;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject, Imp, Sel};
    use objc2::{msg_send, sel};
    use objc2_foundation::NSString;
    use parking_lot::Mutex;

    use super::{FLOATING_LEVEL, WindowLayer, WindowRole};

    static ROLE_KEY: u8 = 0;
    static HOOKED: Mutex<Vec<(usize, Imp)>> = Mutex::new(Vec::new());

    type SubroleGetter = unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> *mut AnyObject;

    fn key() -> *const c_void {
        std::ptr::addr_of!(ROLE_KEY).cast()
    }

    fn answer_for_class(class: *const AnyClass) {
        if class.is_null() {
            return;
        }
        let mut hooked = HOOKED.lock();
        if hooked.iter().any(|(c, _)| *c == class as usize) {
            return;
        }
        let selector = sel!(accessibilitySubrole);
        let method = unsafe { ffi::class_getInstanceMethod(class, selector) };
        if method.is_null() {
            return;
        }
        let Some(inherited) = (unsafe { ffi::method_getImplementation(method) }) else {
            return;
        };
        if hooked
            .iter()
            .any(|(_, imp)| std::ptr::fn_addr_eq(*imp, inherited))
        {
            return;
        }
        let types = unsafe { ffi::method_getTypeEncoding(method) };
        let original = Arc::new(AtomicPtr::new(inherited as *mut c_void));
        let fallback = Arc::clone(&original);
        let block = RcBlock::new(move |this: *mut AnyObject| -> *mut AnyObject {
            let marked = unsafe { ffi::objc_getAssociatedObject(this, key()) };
            if !marked.is_null() {
                return marked.cast_mut();
            }
            let ptr = fallback.load(Ordering::Acquire);
            if ptr.is_null() {
                return std::ptr::null_mut();
            }
            let getter: SubroleGetter = unsafe { std::mem::transmute(ptr) };
            unsafe { getter(this, selector) }
        });
        let raw_block: *const Block<dyn Fn(*mut AnyObject) -> *mut AnyObject> = &*block;
        let answered: Imp =
            unsafe { ffi::imp_implementationWithBlock(raw_block.cast_mut().cast()) };
        let added = unsafe { ffi::class_addMethod(class.cast_mut(), selector, answered, types) };
        if !added.as_bool()
            && let Some(previous) = unsafe { ffi::method_setImplementation(method, answered) }
            && !std::ptr::fn_addr_eq(previous, answered)
        {
            original.store(previous as *mut c_void, Ordering::Release);
        }
        hooked.push((class as usize, answered));
    }

    pub fn mark(window: *mut AnyObject, role: WindowRole) {
        if window.is_null() {
            return;
        }
        let value: Retained<NSString> = NSString::from_str(role.subrole());
        unsafe {
            ffi::objc_setAssociatedObject(
                window,
                key(),
                Retained::as_ptr(&value).cast_mut().cast(),
                ffi::OBJC_ASSOCIATION_RETAIN_NONATOMIC,
            );
        }
        answer_for_class(unsafe { ffi::object_getClass(window) });
    }

    pub fn keep_above_other_apps(window: *mut AnyObject) -> bool {
        if window.is_null() {
            return false;
        }
        unsafe {
            let _: () = msg_send![window, setHidesOnDeactivate: false];
            let _: () = msg_send![window, setLevel: FLOATING_LEVEL];
        }
        true
    }

    pub fn open_above_floating_windows(window: *mut AnyObject) -> WindowLayer {
        if window.is_null() {
            return WindowLayer::Normal;
        }
        let layer = super::utility_layer(another_floating_window_shows(window));
        if layer == WindowLayer::AboveOtherApps {
            unsafe {
                let _: () = msg_send![window, setLevel: layer.level()];
            }
        }
        layer
    }

    fn another_floating_window_shows(except: *mut AnyObject) -> bool {
        let app = crate::main_thread::mac::app();
        if app.is_null() {
            return false;
        }
        unsafe {
            let windows: Option<Retained<AnyObject>> = msg_send![app, windows];
            let Some(windows) = windows else {
                return false;
            };
            let count: usize = msg_send![&*windows, count];
            (0..count).any(|index| {
                let other: *mut AnyObject = msg_send![&*windows, objectAtIndex: index];
                if other.is_null() || std::ptr::eq(other, except) {
                    return false;
                }
                let visible: bool = msg_send![other, isVisible];
                let level: isize = msg_send![other, level];
                visible && level == FLOATING_LEVEL
            })
        }
    }

    pub fn subrole(window: *mut AnyObject) -> Option<String> {
        if window.is_null() {
            return None;
        }
        let value: Option<Retained<NSString>> = unsafe { msg_send![window, accessibilitySubrole] };
        value.map(|v| v.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_import_onboarding_and_intro_float_as_dialogs() {
        for kind in [
            UtilityWindowKind::Settings,
            UtilityWindowKind::Import,
            UtilityWindowKind::Onboarding,
            UtilityWindowKind::Intro,
        ] {
            assert_eq!(utility_role(kind).subrole(), "AXDialog", "{kind:?}");
        }
    }

    #[test]
    fn little_ardia_floats_and_main_windows_keep_tiling() {
        assert_eq!(
            browser_role(WindowKind::LittleArdia).map(WindowRole::subrole),
            Some("AXFloatingWindow")
        );
        assert_eq!(browser_role(WindowKind::Main), None);
        assert_eq!(browser_role(WindowKind::Incognito), None);
    }

    #[test]
    fn floating_windows_answer_a_subrole_aerospace_tracks() {
        assert_eq!(
            utility_role(UtilityWindowKind::PluginInspector).subrole(),
            "AXFloatingWindow"
        );
        assert_ne!(WindowRole::Floating.subrole(), "AXSystemFloatingWindow");
    }

    #[test]
    fn little_ardia_stays_above_other_apps_and_browser_windows_stay_normal() {
        assert_eq!(
            browser_layer(WindowKind::LittleArdia),
            WindowLayer::AboveOtherApps
        );
        assert_eq!(browser_layer(WindowKind::LittleArdia).level(), 3);
        assert_eq!(browser_layer(WindowKind::Main), WindowLayer::Normal);
        assert_eq!(browser_layer(WindowKind::Incognito), WindowLayer::Normal);
        assert_eq!(WindowLayer::Normal.level(), 0);
    }

    #[test]
    fn utility_windows_open_above_a_floating_window_and_normal_otherwise() {
        assert_eq!(utility_layer(true), WindowLayer::AboveOtherApps);
        assert_eq!(utility_layer(false), WindowLayer::Normal);
    }
}
