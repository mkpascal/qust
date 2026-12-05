// The plugin thread on macOS is the main thread. AppKit views, which plugins' windows are, live
// only there, and plugins expect every call but `process` on it (as in any Mac host). GPUI runs
// the main thread's run loop, which also serves its dispatch queue: commands are queued on it
// (`dispatch_async_f`), so they run between two of GPUI's events, never inside one, and the tick
// is `dispatch_after_f`.
//
// And loading a plugin's binary: the bundle through `CFBundle` (plugins find their resources
// through the `CFBundleRef` they're given), `bundleEntry`, `GetPluginFactory`.

pub mod editor;

use crate::bundle::Located;
use crate::host;
use std::ffi::{c_char, c_void, CString};
use std::os::unix::ffi::OsStrExt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use vst3::Steinberg::IPluginFactory;

#[repr(C)]
struct DispatchQueue {
    _private: [u8; 0],
}

type DispatchFunction = extern "C" fn(*mut c_void);

extern "C" {
    // `dispatch_get_main_queue()` is a macro for this.
    static _dispatch_main_q: DispatchQueue;
    fn dispatch_async_f(queue: *const DispatchQueue, context: *mut c_void, work: DispatchFunction);
    fn dispatch_after_f(when: u64, queue: *const DispatchQueue, context: *mut c_void, work: DispatchFunction);
    fn dispatch_time(when: u64, delta: i64) -> u64;
    fn pthread_main_np() -> i32;
}

const DISPATCH_TIME_NOW: u64 = 0;

fn main_queue() -> *const DispatchQueue {
    std::ptr::addr_of!(_dispatch_main_q)
}

// A drain is queued and hasn't started: more wakes needn't queue another.
static PENDING: AtomicBool = AtomicBool::new(false);

/// Wakes the plugin thread (the main thread) to drain its commands. From any thread.
#[derive(Clone)]
pub struct Waker;

impl Waker {
    pub fn wake(&self) {
        if !PENDING.swap(true, Ordering::AcqRel) {
            unsafe { dispatch_async_f(main_queue(), std::ptr::null_mut(), drain_work) };
        }
    }
}

extern "C" fn drain_work(_: *mut c_void) {
    PENDING.store(false, Ordering::Release);
    host::drain();
}

type Setup = Box<dyn FnOnce(Waker) + Send>;

/// Runs `setup` on the main thread: now when called there, else as soon as it is free.
pub fn spawn(setup: impl FnOnce(Waker) + Send + 'static) -> Option<Waker> {
    if on_host_thread() {
        setup(Waker);
    } else {
        let setup: Box<Setup> = Box::new(Box::new(setup));
        unsafe { dispatch_async_f(main_queue(), Box::into_raw(setup) as *mut c_void, setup_work) };
    }
    Some(Waker)
}

extern "C" fn setup_work(context: *mut c_void) {
    let setup = unsafe { Box::from_raw(context as *mut Setup) };
    setup(Waker);
}

// The tick's generation: a scheduled tick from an older one (turned off since) does nothing.
static GENERATION: AtomicU64 = AtomicU64::new(0);

/// On the main thread: the tick on or off.
pub fn set_ticking(on: bool) {
    let generation = GENERATION.fetch_add(1, Ordering::AcqRel) + 1;
    if on {
        schedule_tick(generation);
    }
}

fn schedule_tick(generation: u64) {
    unsafe {
        let when = dispatch_time(DISPATCH_TIME_NOW, host::TICK.as_nanos() as i64);
        dispatch_after_f(when, main_queue(), generation as usize as *mut c_void, tick_work);
    }
}

extern "C" fn tick_work(context: *mut c_void) {
    let generation = context as usize as u64;
    if GENERATION.load(Ordering::Acquire) != generation {
        return;
    }
    host::tick();
    if GENERATION.load(Ordering::Acquire) == generation {
        schedule_tick(generation);
    }
}

/// After shutting down. The main thread's loop is GPUI's: nothing ends.
pub fn quit() {}

/// Whether this is the plugin thread: the main thread.
pub fn on_host_thread() -> bool {
    unsafe { pthread_main_np() != 0 }
}

/// Tells the host an editor closed, once the current call (or AppKit's close) is over.
pub(crate) fn post_editor_closed(plugin: u64) {
    unsafe { dispatch_async_f(main_queue(), plugin as usize as *mut c_void, closed_work) };
}

extern "C" fn closed_work(context: *mut c_void) {
    editor::release_closed();
    host::editor_closed(context as usize as u64);
}

/* Loading a bundle */

type CFTypeRef = *const c_void;

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFURLCreateFromFileSystemRepresentation(allocator: CFTypeRef, buffer: *const u8, length: isize, is_directory: u8) -> CFTypeRef;
    fn CFBundleCreate(allocator: CFTypeRef, url: CFTypeRef) -> CFTypeRef;
    fn CFBundleLoadExecutableAndReturnError(bundle: CFTypeRef, error: *mut CFTypeRef) -> u8;
    fn CFBundleGetFunctionPointerForName(bundle: CFTypeRef, name: CFTypeRef) -> *mut c_void;
    fn CFStringCreateWithCString(allocator: CFTypeRef, text: *const c_char, encoding: u32) -> CFTypeRef;
    fn CFStringGetCString(string: CFTypeRef, buffer: *mut c_char, size: isize, encoding: u32) -> u8;
    fn CFErrorCopyDescription(error: CFTypeRef) -> CFTypeRef;
    fn CFRelease(object: CFTypeRef);
}

const UTF8: u32 = 0x0800_0100;

/// A loaded bundle. Kept (never unloaded) for as long as Qust runs.
pub struct Library(#[allow(dead_code)] CFTypeRef);

type BundleEntry = unsafe extern "C" fn(CFTypeRef) -> bool;
type GetPluginFactory = unsafe extern "C" fn() -> *mut IPluginFactory;

unsafe fn symbol(bundle: CFTypeRef, name: &str) -> Option<*mut c_void> {
    let name = CString::new(name).ok()?;
    let string = CFStringCreateWithCString(std::ptr::null(), name.as_ptr(), UTF8);
    if string.is_null() {
        return None;
    }
    let pointer = CFBundleGetFunctionPointerForName(bundle, string);
    CFRelease(string);
    (!pointer.is_null()).then_some(pointer)
}

unsafe fn describe(error: CFTypeRef) -> String {
    if error.is_null() {
        return String::new();
    }
    let description = CFErrorCopyDescription(error);
    CFRelease(error);
    if description.is_null() {
        return String::new();
    }
    let mut buffer = vec![0 as c_char; 1024];
    let found = CFStringGetCString(description, buffer.as_mut_ptr(), buffer.len() as isize, UTF8) != 0;
    CFRelease(description);
    if !found {
        return String::new();
    }
    std::ffi::CStr::from_ptr(buffer.as_ptr()).to_string_lossy().trim().trim_end_matches('.').to_string()
}

impl Library {
    /// The bundle loaded and started, and its factory.
    pub fn load(located: &Located) -> Result<(Library, *mut IPluginFactory), String> {
        crate::bundle::check_binary(&located.binary)?;
        let path = located.bundle.as_os_str().as_bytes();
        unsafe {
            let url = CFURLCreateFromFileSystemRepresentation(std::ptr::null(), path.as_ptr(), path.len() as isize, 1);
            if url.is_null() {
                return Err(crate::bundle::MISSING.into());
            }
            let bundle = CFBundleCreate(std::ptr::null(), url);
            CFRelease(url);
            if bundle.is_null() {
                return Err(crate::bundle::NOT_VST3.into());
            }
            let mut error: CFTypeRef = std::ptr::null();
            if CFBundleLoadExecutableAndReturnError(bundle, &mut error) == 0 {
                let why = describe(error);
                CFRelease(bundle);
                return Err(if why.is_empty() { "Couldn't load the plugin.".into() } else { format!("Couldn't load the plugin: {why}.") });
            }
            // Older plugins name it BundleEntry.
            if let Some(entry) = symbol(bundle, "bundleEntry").or_else(|| symbol(bundle, "BundleEntry")) {
                let entry: BundleEntry = std::mem::transmute(entry);
                if !entry(bundle) {
                    return Err(host::NOT_STARTED.into());
                }
            }
            let Some(get_factory) = symbol(bundle, "GetPluginFactory") else {
                return Err(crate::bundle::NOT_VST3.into());
            };
            let get_factory: GetPluginFactory = std::mem::transmute(get_factory);
            Ok((Library(bundle), get_factory()))
        }
    }
}
