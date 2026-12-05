// The plugin thread on Windows: a thread of its own with a hidden window and a message loop
// (plugins' windows and their timers need one), in a single-threaded apartment with OLE (their
// drag and drop). Commands wake it with a message to the hidden window; the tick is a timer on it.
// And loading a plugin's binary: `LoadLibraryExW`, `InitDll`, `GetPluginFactory`.

pub mod editor;

use crate::bundle::Located;
use crate::host;
use std::cell::Cell;
use std::sync::mpsc;
use vst3::Steinberg::IPluginFactory;
use windows::core::{PCSTR, PCWSTR};
use windows::Win32::Foundation::{HINSTANCE, HMODULE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryExW, LOAD_WITH_ALTERED_SEARCH_PATH};
use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};
use windows::Win32::UI::WindowsAndMessaging::*;

const CLASS: &str = "QustPluginHost";
const WM_COMMAND_READY: u32 = WM_APP + 1;
/// To the host's window, when an editor closed: wParam is the plugin's id.
const WM_EDITOR_CLOSED: u32 = WM_APP + 2;
const WM_STOP: u32 = WM_APP + 3;

thread_local! {
    // The hidden window, on the plugin thread.
    static WINDOW: Cell<isize> = const { Cell::new(0) };
}

/// Wakes the plugin thread to drain its commands. From any thread.
#[derive(Clone)]
pub struct Waker {
    window: isize,
}

impl Waker {
    pub fn wake(&self) {
        unsafe {
            let _ = PostMessageW(Some(HWND(self.window as *mut _)), WM_COMMAND_READY, WPARAM(0), LPARAM(0));
        }
    }
}

fn instance() -> HINSTANCE {
    unsafe { GetModuleHandleW(None).map(|module| HINSTANCE(module.0)).unwrap_or_default() }
}

/// Starts the plugin thread, runs `setup` on it, then its message loop.
pub fn spawn(setup: impl FnOnce(Waker) + Send + 'static) -> Option<Waker> {
    let (ready_tx, ready_rx) = mpsc::channel::<Option<Waker>>();
    let spawned = std::thread::Builder::new().name("qust-plugins".into()).spawn(move || run(setup, ready_tx));
    if spawned.is_err() {
        return None;
    }
    ready_rx.recv().ok().flatten()
}

fn run(setup: impl FnOnce(Waker), ready: mpsc::Sender<Option<Waker>>) {
    unsafe {
        let ole = OleInitialize(None).is_ok();
        let class: Vec<u16> = CLASS.encode_utf16().chain(Some(0)).collect();
        let wnd_class = WNDCLASSW { lpfnWndProc: Some(proc), hInstance: instance(), lpszClassName: PCWSTR(class.as_ptr()), ..Default::default() };
        RegisterClassW(&wnd_class);
        let Ok(window) = CreateWindowExW(WINDOW_EX_STYLE::default(), PCWSTR(class.as_ptr()), PCWSTR::null(), WS_OVERLAPPED, 0, 0, 0, 0, Some(HWND_MESSAGE), None, Some(instance()), None) else {
            let _ = ready.send(None);
            return;
        };
        let raw = window.0 as isize;
        WINDOW.with(|cell| cell.set(raw));
        let waker = Waker { window: raw };
        setup(waker.clone());
        let _ = ready.send(Some(waker));
        let mut message = MSG::default();
        while GetMessageW(&mut message, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
        let _ = DestroyWindow(window);
        host::finish();
        if ole {
            OleUninitialize();
        }
    }
}

unsafe extern "system" fn proc(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match message {
        WM_COMMAND_READY => {
            host::drain();
            LRESULT(0)
        }
        WM_TIMER => {
            host::tick();
            LRESULT(0)
        }
        WM_EDITOR_CLOSED => {
            host::editor_closed(wparam.0 as u64);
            LRESULT(0)
        }
        WM_STOP => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(window, message, wparam, lparam),
    }
}

/// On the plugin thread: the tick on or off.
pub fn set_ticking(on: bool) {
    let window = Some(HWND(WINDOW.with(Cell::get) as *mut _));
    unsafe {
        if on {
            SetTimer(window, 1, host::TICK.as_millis() as u32, None);
        } else {
            let _ = KillTimer(window, 1);
        }
    }
}

/// On the plugin thread, after shutting down: the loop ends.
pub fn quit() {
    unsafe {
        let _ = PostMessageW(Some(HWND(WINDOW.with(Cell::get) as *mut _)), WM_STOP, WPARAM(0), LPARAM(0));
    }
}

/// Whether this is the plugin thread.
pub fn on_host_thread() -> bool {
    WINDOW.with(Cell::get) != 0
}

/// On the plugin thread: tells the host an editor closed, once the current call is over.
pub(crate) fn post_editor_closed(plugin: u64) {
    unsafe {
        let _ = PostMessageW(Some(HWND(WINDOW.with(Cell::get) as *mut _)), WM_EDITOR_CLOSED, WPARAM(plugin as usize), LPARAM(0));
    }
}

/* Loading a binary */

pub struct Library(#[allow(dead_code)] HMODULE);

type InitDll = unsafe extern "system" fn() -> bool;
type GetPluginFactory = unsafe extern "system" fn() -> *mut IPluginFactory;

impl Library {
    /// The binary loaded and started, and its factory.
    pub fn load(located: &Located) -> Result<(Library, *mut IPluginFactory), String> {
        let binary = &located.binary;
        crate::bundle::check_binary(binary)?;
        let path: Vec<u16> = {
            use std::os::windows::ffi::OsStrExt;
            binary.as_os_str().encode_wide().chain(Some(0)).collect()
        };
        unsafe {
            // Altered search path: the DLLs it depends on are found next to it.
            let library = LoadLibraryExW(PCWSTR(path.as_ptr()), None, LOAD_WITH_ALTERED_SEARCH_PATH).map_err(|error| format!("Couldn't load the plugin: {}", error.message().trim_end_matches(['\r', '\n', '.'])))?;
            if let Some(init) = GetProcAddress(library, PCSTR(c"InitDll".as_ptr() as *const u8)) {
                let init: InitDll = std::mem::transmute(init);
                if !init() {
                    return Err(host::NOT_STARTED.into());
                }
            }
            let Some(get_factory) = GetProcAddress(library, PCSTR(c"GetPluginFactory".as_ptr() as *const u8)) else {
                return Err(crate::bundle::NOT_VST3.into());
            };
            let get_factory: GetPluginFactory = std::mem::transmute(get_factory);
            Ok((Library(library), get_factory()))
        }
    }
}
