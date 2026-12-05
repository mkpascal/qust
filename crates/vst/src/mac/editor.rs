// A plugin's own window on macOS: an NSWindow on the main thread with the plugin's view attached
// to its content view, titled with the plugin's name, centered over the window that opened it
// (Settings) and kept on its screen, in the app's appearance (light or dark). It follows the size
// the plugin asks for, and the plugin follows the window when it can be resized. Sizes are in
// points: plugins handle the screen's scale themselves on macOS.
//
// The window's delegate only touches the editors (never the host's state), so it may run inside
// any call into a plugin. Closing it tells the host afterwards, which saves the plugin's settings.

use crate::host::objects::Frame;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{define_class, msg_send, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{NSAppearance, NSAppearanceCustomization, NSAppearanceNameAqua, NSAppearanceNameDarkAqua, NSBackingStoreType, NSView, NSWindow, NSWindowDelegate, NSWindowStyleMask};
use objc2_foundation::{NSNotification, NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use vst3::Steinberg::Vst::{IEditController, IEditControllerTrait};
use vst3::Steinberg::*;
use vst3::{ComPtr, ComWrapper};

pub const NO_WINDOW: &str = "This plugin has no window of its own.";

pub struct Editor {
    pub plugin: u64,
    window: Retained<NSWindow>,
    _delegate: Retained<Delegate>,
    view: ComPtr<IPlugView>,
    frame: ComWrapper<Frame>,
    resizable: bool,
}

thread_local! {
    static EDITORS: RefCell<Vec<Rc<Editor>>> = const { RefCell::new(Vec::new()) };
    // Editors whose window AppKit is closing: kept until it is done with them.
    static CLOSED: RefCell<Vec<Rc<Editor>>> = const { RefCell::new(Vec::new()) };
}

struct Ivars {
    plugin: u64,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and Delegate doesn't implement Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "QustPluginWindowDelegate"]
    #[ivars = Ivars]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl NSWindowDelegate for Delegate {
        #[unsafe(method(windowWillClose:))]
        fn window_will_close(&self, _notification: &NSNotification) {
            closing(self.ivars().plugin);
        }

        #[unsafe(method(windowDidResize:))]
        fn window_did_resize(&self, _notification: &NSNotification) {
            resized(self.ivars().plugin);
        }
    }
);

impl Delegate {
    fn new(mtm: MainThreadMarker, plugin: u64) -> Retained<Delegate> {
        let this = Delegate::alloc(mtm).set_ivars(Ivars { plugin });
        unsafe { msg_send![super(this), init] }
    }
}

fn by_plugin(plugin: u64) -> Option<Rc<Editor>> {
    EDITORS.with(|editors| editors.borrow().iter().find(|editor| editor.plugin == plugin).cloned())
}

fn take(plugin: u64) -> Option<Rc<Editor>> {
    EDITORS.with(|editors| {
        let mut editors = editors.borrow_mut();
        let index = editors.iter().position(|editor| editor.plugin == plugin)?;
        Some(editors.remove(index))
    })
}

pub fn is_open(plugin: u64) -> bool {
    by_plugin(plugin).is_some()
}

/// The content area to `width` × `height` points, keeping the window's top left where it is.
/// `window` is the editor's NSWindow, from its frame.
pub fn set_content_size(window: isize, width: i32, height: i32) {
    if MainThreadMarker::new().is_none() || window == 0 {
        return;
    }
    // SAFETY: the frame holds the window's pointer only while the editor (which retains the
    // window) is open, and this is the main thread.
    let window = unsafe { &*(window as *const NSWindow) };
    let before = window.frame();
    window.setContentSize(NSSize::new(width.max(1) as f64, height.max(1) as f64));
    // AppKit keeps the bottom left: the top stays put instead, as on Windows.
    let after = window.frame();
    window.setFrameOrigin(NSPoint::new(after.origin.x, before.origin.y + before.size.height - after.size.height));
}

fn appearance(dark: bool) -> Option<Retained<NSAppearance>> {
    // SAFETY: AppKit's constant strings.
    let name = unsafe { if dark { NSAppearanceNameDarkAqua } else { NSAppearanceNameAqua } };
    NSAppearance::appearanceNamed(name)
}

/// Every open editor in the new theme.
pub fn set_dark(dark: bool) {
    let editors: Vec<Rc<Editor>> = EDITORS.with(|editors| editors.borrow().clone());
    let appearance = appearance(dark);
    for editor in editors {
        editor.window.setAppearance(appearance.as_deref());
    }
}

fn front(window: &NSWindow) {
    if window.isMiniaturized() {
        window.deminiaturize(None);
    }
    window.makeKeyAndOrderFront(None);
}

/// Opens the plugin's window (or brings it to the front). `near` is the NSView of the window
/// that asked (Settings).
pub fn open(plugin: u64, title: &str, controller: &ComPtr<IEditController>, near: Option<isize>, dark: bool) -> Result<(), String> {
    let Some(mtm) = MainThreadMarker::new() else { return Err(NO_WINDOW.into()) };
    if let Some(editor) = by_plugin(plugin) {
        front(&editor.window);
        return Ok(());
    }
    unsafe {
        let view = ComPtr::from_raw(controller.createView(c"editor".as_ptr())).ok_or(NO_WINDOW)?;
        if view.isPlatformTypeSupported(kPlatformTypeNSView) != kResultOk {
            return Err(NO_WINDOW.into());
        }
        let resizable = view.canResize() == kResultOk;
        let mut size: ViewRect = std::mem::zeroed();
        let (width, height) = if view.getSize(&mut size) == kResultOk { (size.right - size.left, size.bottom - size.top) } else { (400, 300) };
        let mut style = NSWindowStyleMask::Titled | NSWindowStyleMask::Closable | NSWindowStyleMask::Miniaturizable;
        if resizable {
            style |= NSWindowStyleMask::Resizable;
        }
        let rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(width.max(1) as f64, height.max(1) as f64));
        let window = NSWindow::initWithContentRect_styleMask_backing_defer(NSWindow::alloc(mtm), rect, style, NSBackingStoreType::Buffered, false);
        // Ours to release (with the editor), not AppKit's when it closes.
        window.setReleasedWhenClosed(false);
        window.setTitle(&NSString::from_str(title));
        window.setAppearance(appearance(dark).as_deref());
        let delegate = Delegate::new(mtm, plugin);
        window.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        let Some(content) = window.contentView() else {
            window.setDelegate(None);
            return Err(NO_WINDOW.into());
        };
        let frame = ComWrapper::new(Frame { window: (Retained::as_ptr(&window) as isize).into(), resizing: false.into() });
        if let Some(frame) = frame.as_com_ref::<IPlugFrame>() {
            view.setFrame(frame.as_ptr());
        }
        let editor = Rc::new(Editor { plugin, window, _delegate: delegate, view: Clone::clone(&view), frame, resizable });
        EDITORS.with(|editors| editors.borrow_mut().push(editor.clone()));
        if view.attached(Retained::as_ptr(&content) as *mut std::ffi::c_void, kPlatformTypeNSView) != kResultOk {
            take(plugin);
            view.setFrame(std::ptr::null_mut());
            editor.frame.window.store(0, Ordering::Release);
            editor.window.setDelegate(None);
            editor.window.close();
            return Err(NO_WINDOW.into());
        }
        // Some views know their size only once attached.
        let mut rect: ViewRect = std::mem::zeroed();
        if view.getSize(&mut rect) == kResultOk {
            editor.frame.resizing.store(true, Ordering::Release);
            editor.window.setContentSize(NSSize::new((rect.right - rect.left).max(1) as f64, (rect.bottom - rect.top).max(1) as f64));
            editor.frame.resizing.store(false, Ordering::Release);
        }
        place(&editor.window, near);
        front(&editor.window);
        Ok(())
    }
}

// Centered over the window of `near` (an NSView), inside its screen's visible area; else centered
// on the screen.
unsafe fn place(window: &NSWindow, near: Option<isize>) {
    let around = near.filter(|near| *near != 0).and_then(|near| (*(near as *const NSView)).window());
    let Some(around) = around else {
        window.center();
        return;
    };
    let (own, over) = (window.frame(), around.frame());
    let mut x = over.origin.x + (over.size.width - own.size.width) / 2.0;
    let mut y = over.origin.y + (over.size.height - own.size.height) / 2.0;
    if let Some(screen) = around.screen() {
        let visible = screen.visibleFrame();
        x = x.min(visible.origin.x + visible.size.width - own.size.width).max(visible.origin.x);
        y = y.min(visible.origin.y + visible.size.height - own.size.height).max(visible.origin.y);
    }
    window.setFrameOrigin(NSPoint::new(x.round(), y.round()));
}

// The view leaves; the editor is kept until AppKit is done closing its window.
fn detach(editor: &Rc<Editor>) {
    unsafe {
        editor.view.removed();
        editor.view.setFrame(std::ptr::null_mut());
    }
    editor.frame.window.store(0, Ordering::Release);
}

// The user closed the window (the delegate, inside AppKit's close).
fn closing(plugin: u64) {
    let Some(editor) = take(plugin) else { return };
    detach(&editor);
    CLOSED.with(|closed| closed.borrow_mut().push(editor));
    super::post_editor_closed(plugin);
}

/// Lets go of the editors whose windows have closed (after AppKit's close is over).
pub(crate) fn release_closed() {
    let closed = CLOSED.with(|closed| std::mem::take(&mut *closed.borrow_mut()));
    drop(closed);
}

// The user resized the window: the plugin follows, when it can.
fn resized(plugin: u64) {
    let Some(editor) = by_plugin(plugin) else { return };
    if !editor.resizable || editor.frame.resizing.load(Ordering::Acquire) {
        return;
    }
    let content = editor.window.contentRectForFrameRect(editor.window.frame());
    let mut rect = ViewRect { left: 0, top: 0, right: content.size.width.round() as i32, bottom: content.size.height.round() as i32 };
    unsafe {
        editor.view.checkSizeConstraint(&mut rect);
        editor.view.onSize(&mut rect);
    }
}

/// Closes the plugin's window, if open (before the plugin goes).
pub fn close(plugin: u64) {
    let Some(editor) = take(plugin) else { return };
    detach(&editor);
    editor.window.setDelegate(None);
    editor.window.close();
    super::post_editor_closed(plugin);
    CLOSED.with(|closed| closed.borrow_mut().push(editor));
}

pub fn close_all() {
    let plugins: Vec<u64> = EDITORS.with(|editors| editors.borrow().iter().map(|editor| editor.plugin).collect());
    for plugin in plugins {
        close(plugin);
    }
}
