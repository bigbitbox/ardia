#[cfg(not(target_os = "macos"))]
fn main() {}

#[cfg(target_os = "macos")]
fn main() {
    std::process::exit(macos::run());
}

#[cfg(target_os = "macos")]
mod macos {
    use std::cell::RefCell;
    use std::ffi::CStr;
    use std::rc::Rc;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use ardia_app::shell::{Shell, ShellMode};
    use ardia_app::{AppCoordinator, CoordinatorConfig};
    use ardia_engine::MockBrowserEngine;
    use ardia_state::actions::Action;
    use ardia_state::ids::IdGen;
    use ardia_state::persistence::session::{LoadOptions, SessionData};
    use ardia_state::windows::WindowKind;
    use ardia_state::{BrowserState, BrowserStore};
    use gpui::ApplicationHandle;
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};

    const NORMAL_LEVEL: isize = 0;
    const FLOATING_LEVEL: isize = 3;
    const PROHIBITED: isize = 2;

    fn native_app() -> *mut AnyObject {
        unsafe { msg_send![class!(NSApplication), sharedApplication] }
    }

    fn pump_native() {
        unsafe {
            let run_loop: *mut AnyObject = msg_send![class!(NSRunLoop), currentRunLoop];
            let until: *mut AnyObject =
                msg_send![class!(NSDate), dateWithTimeIntervalSinceNow: 0.02f64];
            let _: () = msg_send![run_loop, runUntilDate: until];
        }
    }

    fn text(value: *mut AnyObject) -> Option<String> {
        if value.is_null() {
            return None;
        }
        let utf8: *const std::ffi::c_char = unsafe { msg_send![value, UTF8String] };
        (!utf8.is_null()).then(|| {
            unsafe { CStr::from_ptr(utf8) }
                .to_string_lossy()
                .into_owned()
        })
    }

    fn app_windows() -> Vec<Retained<AnyObject>> {
        unsafe {
            let windows: *mut AnyObject = msg_send![native_app(), windows];
            let count: usize = msg_send![windows, count];
            (0..count)
                .filter_map(|index| {
                    let window: *mut AnyObject = msg_send![windows, objectAtIndex: index];
                    Retained::retain(window)
                })
                .collect()
        }
    }

    fn visible(window: &AnyObject) -> bool {
        unsafe { msg_send![window, isVisible] }
    }

    fn title(window: &AnyObject) -> String {
        let named: *mut AnyObject = unsafe { msg_send![window, title] };
        text(named).unwrap_or_default()
    }

    fn describe_windows() -> String {
        app_windows()
            .iter()
            .map(|window| {
                format!(
                    "{:?} visible={} level={}",
                    title(window),
                    visible(window),
                    level(window)
                )
            })
            .collect::<Vec<_>>()
            .join("; ")
    }

    fn level(window: &AnyObject) -> isize {
        unsafe { msg_send![window, level] }
    }

    fn hides_on_deactivate(window: &AnyObject) -> bool {
        unsafe { msg_send![window, hidesOnDeactivate] }
    }

    fn subrole(window: &AnyObject) -> Option<String> {
        let value: *mut AnyObject = unsafe { msg_send![window, accessibilitySubrole] };
        text(value)
    }

    fn close(window: &AnyObject) {
        unsafe {
            let _: () = msg_send![window, close];
        }
    }

    struct Rig {
        application: Rc<ApplicationHandle>,
        coordinator: Arc<AppCoordinator>,
        shell: Rc<RefCell<Shell>>,
    }

    impl Rig {
        fn new() -> Self {
            let application =
                Rc::new(gpui_platform::attached_macos_application().run_embedded(|_| {}));
            let store = Arc::new(BrowserStore::in_memory(
                BrowserState::from_session(
                    SessionData::fresh(LoadOptions::default()),
                    1_795_000_000_000,
                ),
                IdGen::with_launch("window-layers"),
            ));
            let engine = Arc::new(MockBrowserEngine::started());
            let config = CoordinatorConfig {
                background: true,
                ..CoordinatorConfig::default()
            };
            let coordinator = AppCoordinator::new(store, engine, config);
            coordinator.set_waker(|| {});
            coordinator.start();
            coordinator.pump();
            coordinator.take_effects();
            application.update(|cx| {
                let executor = cx.foreground_executor().clone();
                coordinator.attach_spawner(move |task| executor.spawn(task).detach());
            });
            let shell = Rc::new(RefCell::new(Shell::new(
                coordinator.clone(),
                ShellMode::Hosted,
            )));
            Self {
                application,
                coordinator,
                shell,
            }
        }

        fn settle(&self) {
            self.application.update(|cx| {
                self.shell.borrow_mut().run_pump(cx);
            });
            pump_native();
        }

        fn wait_for_new(&self, before: &[Retained<AnyObject>]) -> Option<Retained<AnyObject>> {
            let deadline = Instant::now() + Duration::from_secs(30);
            while Instant::now() < deadline {
                self.settle();
                let opened = app_windows().into_iter().find(|window| {
                    visible(window) && !before.iter().any(|old| std::ptr::eq(&**old, &**window))
                });
                if opened.is_some() {
                    return opened;
                }
            }
            eprintln!("no new window showed; windows: {}", describe_windows());
            None
        }

        fn open_little_ardia(&self) -> Option<Retained<AnyObject>> {
            let before = app_windows();
            self.coordinator
                .dispatch_action(Action::OpenWindow {
                    kind: WindowKind::LittleArdia,
                    profile: None,
                    url: Some("https://little.example/".to_owned()),
                    frame: None,
                })
                .ok()?;
            self.wait_for_new(&before)
        }

        fn open_settings(&self) -> Option<Retained<AnyObject>> {
            let before = app_windows();
            self.coordinator.run_command("openSettings", None).ok()?;
            self.wait_for_new(&before)
        }
    }

    struct Run {
        failed: usize,
    }

    impl Run {
        fn check(&mut self, what: &str, passed: bool) {
            if passed {
                eprintln!("ok   {what}");
            } else {
                self.failed += 1;
                eprintln!("FAIL {what}");
            }
        }
    }

    pub fn run() -> i32 {
        unsafe {
            let _: bool = msg_send![native_app(), setActivationPolicy: PROHIBITED];
        }
        let rig = Rig::new();
        let mut run = Run { failed: 0 };

        let settings_alone = rig.open_settings();
        run.check("Settings opens on screen", settings_alone.is_some());
        if let Some(settings) = settings_alone.as_deref() {
            run.check(
                "Settings with no floating window open stays at the normal level",
                level(settings) == NORMAL_LEVEL,
            );
            run.check(
                "Settings answers AXDialog so tiling window managers float it",
                subrole(settings).as_deref() == Some("AXDialog"),
            );
            close(settings);
            rig.settle();
        }

        let little = rig.open_little_ardia();
        run.check("Little Ardia opens on screen", little.is_some());
        if let Some(little) = little.as_deref() {
            run.check(
                "Little Ardia floats above other apps' windows (NSFloatingWindowLevel, kCGWindowLayer 3)",
                level(little) == FLOATING_LEVEL,
            );
            run.check(
                "Little Ardia stays on screen when another app takes focus",
                !hides_on_deactivate(little),
            );
            run.check(
                "Little Ardia answers AXFloatingWindow, which AeroSpace tracks instead of treating as a popup",
                subrole(little).as_deref() == Some("AXFloatingWindow"),
            );
        }

        let settings = rig.open_settings();
        run.check(
            "Settings opens on screen while Little Ardia floats",
            settings.is_some(),
        );
        if let (Some(settings), Some(little)) = (settings.as_deref(), little.as_deref()) {
            run.check(
                "Settings opened while Little Ardia floats opens above it, not behind it",
                level(settings) >= level(little),
            );
            run.check(
                "Settings opened over Little Ardia keeps its normal hiding behavior",
                !hides_on_deactivate(settings),
            );
        }
        for window in [settings, little].into_iter().flatten() {
            close(&window);
        }
        rig.settle();
        if run.failed == 0 {
            eprintln!("window layers: all checks passed");
            0
        } else {
            eprintln!("window layers: {} check(s) failed", run.failed);
            1
        }
    }
}
