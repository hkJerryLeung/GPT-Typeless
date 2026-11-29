use objc2::{define_class, msg_send, rc::Retained, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSBackingStoreType, NSColor, NSFloatingWindowLevel, NSPanel, NSResponder, NSScreen, NSView,
    NSWindow, NSWindowCollectionBehavior, NSWindowStyleMask,
};
use objc2_foundation::{NSObject, NSPoint, NSSize, NSString};
use std::cell::RefCell;
use tauri::{AppHandle, Manager, WebviewWindow};

define_class!(
    #[unsafe(super(NSPanel, NSWindow, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "GPTTypelessVoicePanel"]
    struct VoicePanel;

    impl VoicePanel {
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key_window(&self) -> bool {
            false
        }

        #[unsafe(method(canBecomeMainWindow))]
        fn can_become_main_window(&self) -> bool {
            false
        }
    }
);

thread_local! {
    static PANEL: RefCell<Option<Retained<VoicePanel>>> = const { RefCell::new(None) };
}

fn native_window(window: &WebviewWindow, _main: MainThreadMarker) -> Result<&NSWindow, String> {
    let pointer = window.ns_window().map_err(|error| error.to_string())?;
    // SAFETY: this runs on the main thread, and Tauri owns the live NSWindow.
    Ok(unsafe { &*pointer.cast::<NSWindow>() })
}

pub fn attach(window: &WebviewWindow) -> Result<(), String> {
    let main = MainThreadMarker::new().ok_or("錄音浮窗需要喺主執行緒建立")?;
    let host = native_window(window, main)?;
    let content = host.contentView().ok_or("搵唔到錄音浮窗內容")?;
    let panel: Retained<VoicePanel> = unsafe {
        msg_send![VoicePanel::alloc(main),
            initWithContentRect: content.frame(),
            styleMask: NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel,
            backing: NSBackingStoreType::Buffered,
            defer: false
        ]
    };
    panel.setTitle(&NSString::from_str("GPT-Typeless Voice"));
    panel.setLevel(NSFloatingWindowLevel);
    panel.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::FullScreenAuxiliary,
    );
    panel.setExcludedFromWindowsMenu(true);
    panel.setHidesOnDeactivate(false);
    panel.setHasShadow(false);
    panel.setOpaque(false);
    panel.setBackgroundColor(Some(&NSColor::clearColor()));
    panel.setAcceptsMouseMovedEvents(true);

    host.setContentView(Some(&NSView::new(main)));
    panel.setContentView(Some(&content));
    content.setWantsLayer(true);
    if let Some(layer) = content.layer() {
        layer.setCornerRadius(0.0);
        layer.setMasksToBounds(false);
    }
    PANEL.with(|slot| slot.replace(Some(panel)));
    Ok(())
}

pub fn update(app: &AppHandle, size: Option<(f64, f64)>) -> Result<(), String> {
    let main = MainThreadMarker::new().ok_or("錄音浮窗需要喺主執行緒更新")?;
    PANEL.with_borrow(|slot| {
        let Some(panel) = slot else { return Ok(()) };
        let Some((width, height)) = size else {
            panel.orderOut(None);
            return Ok(());
        };
        let screen = app
            .get_webview_window("main")
            .and_then(|window| native_window(&window, main).ok()?.screen())
            .or_else(|| NSScreen::mainScreen(main));
        let mut frame = panel.frame();
        if let Some(screen) = screen {
            let bounds = screen.frame();
            frame.origin = NSPoint::new(
                bounds.origin.x + (bounds.size.width - width) / 2.0,
                bounds.origin.y + 66.0,
            );
        }
        frame.size = NSSize::new(width, height);
        panel.setFrame_display(frame, true);
        if !panel.isVisible() {
            panel.orderFrontRegardless();
        }
        Ok(())
    })
}
