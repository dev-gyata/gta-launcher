//! Plain C API; callbacks can run on every runtime thread.
use crate::engine::{RunConfig, Runtime};
use std::{
    ffi::{CStr, CString, c_char, c_void},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};
type LogFn = unsafe extern "C" fn(*const c_char, *mut c_void);
static CONTROL: Mutex<()> = Mutex::new(());
static PENDING_LOGS: AtomicU64 = AtomicU64::new(0);
static LOG: Mutex<Option<(LogFn, usize)>> = Mutex::new(None);
static RUNTIME: Mutex<Option<Arc<Runtime>>> = Mutex::new(None);
static STARTER: Mutex<Option<std::thread::JoinHandle<()>>> = Mutex::new(None);
static STARTING: AtomicBool = AtomicBool::new(false);
static START_ERROR: Mutex<String> = Mutex::new(String::new());
static STATUS: Mutex<Option<CString>> = Mutex::new(None);
pub fn emit(line: &str) {
    eprintln!("{line}");
    // Unregistration waits until every native callback invocation has returned.
    let callback = LOG.lock().unwrap();
    if let Some((f, user)) = *callback {
        if let Ok(s) = CString::new(line) {
            PENDING_LOGS.fetch_add(1, Ordering::AcqRel);
            unsafe { f(s.into_raw(), user as *mut c_void) }
        }
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn pg_set_log_callback(callback: Option<LogFn>, user: *mut c_void) -> i32 {
    *LOG.lock().unwrap() = callback.map(|f| (f, user as usize));
    0
}
/// # Safety
/// `json` must point to a valid NUL-terminated UTF-8 configuration string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pg_start(json: *const c_char) -> i32 {
    let _control = CONTROL.lock().unwrap();
    if json.is_null() {
        return -1;
    }
    if STARTING.swap(true, Ordering::AcqRel) {
        return -1;
    }
    if RUNTIME.lock().unwrap().is_some() {
        STARTING.store(false, Ordering::Release);
        return -1;
    }
    let parsed = (|| -> anyhow::Result<RunConfig> {
        Ok(serde_json::from_str(
            unsafe { CStr::from_ptr(json) }.to_str()?,
        )?)
    })();
    START_MODE_CHOICE.store(0, Ordering::Release); // a new run: no choice yet
    let config = match parsed {
        Ok(c) => c,
        Err(e) => {
            emit(&format!("[ffi] config: {e:#}"));
            STARTING.store(false, Ordering::Release);
            return -1;
        }
    };
    START_ERROR.lock().unwrap().clear();
    match std::thread::Builder::new()
        .name("pg-compile".into())
        .spawn(move || {
            let run = (|| -> anyhow::Result<()> {
                let r = Runtime::prepare(config)?;
                r.launch()?;
                *RUNTIME.lock().unwrap() = Some(r);
                Ok(())
            })();
            if let Err(e) = run {
                emit(&format!("[ffi] startup failed: {e:#}"));
                *START_ERROR.lock().unwrap() = format!("{e:#}");
            }
            STARTING.store(false, Ordering::Release);
        }) {
        Ok(h) => {
            *STARTER.lock().unwrap() = Some(h);
            0
        }
        Err(e) => {
            emit(&format!("[ffi] start thread: {e}"));
            STARTING.store(false, Ordering::Release);
            -1
        }
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn pg_stop() -> i32 {
    let _control = CONTROL.lock().unwrap();
    if cfg!(any(target_os = "ios", target_os = "android")) {
        return -1;
    }
    if let Some(h) = STARTER.lock().unwrap().take() {
        let _ = h.join();
    }
    let r = RUNTIME.lock().unwrap().clone();
    let result = match r {
        Some(r) => match r.stop() {
            Ok(()) => 0,
            Err(e) => {
                emit(&format!("[ffi] stop: {e:#}"));
                -1
            }
        },
        None => 0,
    };
    if result == 0 {
        *RUNTIME.lock().unwrap() = None;
        crate::gpu::detach_surface();
    }
    result
}
#[unsafe(no_mangle)]
pub extern "C" fn pg_status() -> *const c_char {
    let json = if let Some(r) = RUNTIME.lock().unwrap().as_ref() {
        let mut s = r.status.lock().unwrap().clone();
        s.heap_mb = r.memory.0.data_size() as u64 / 1048576;
        s.footprint_mb = crate::footprint_mb();
        serde_json::to_string(&s).unwrap()
    } else {
        let err = START_ERROR.lock().unwrap().clone();
        serde_json::json!({"state":if STARTING.load(Ordering::Acquire){"compiling"}else if !err.is_empty(){"crashed"}else{"stopped"},"fps":0,"heap_mb":0,"footprint_mb":crate::footprint_mb(),"crash":err}).to_string()
    };
    let mut status = STATUS.lock().unwrap();
    *status = Some(CString::new(json).unwrap());
    status.as_ref().unwrap().as_ptr()
}
/// # Safety
/// The native layer/window must remain alive until pg_stop has joined the GPU thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pg_attach_surface(handle: *mut c_void, width: u32, height: u32) -> i32 {
    match unsafe { crate::gpu::attach_surface(handle, width, height) } {
        Ok(()) => {
            if let Some(r) = RUNTIME.lock().unwrap().as_ref() {
                let b = r.input_block.load(Ordering::Acquire);
                if b != 0 {
                    let _ = crate::input::resize(&r.memory, b, width, height);
                }
            }
            0
        }
        Err(e) => {
            emit(&format!("[gpu] attach surface: {e:#}"));
            -1
        }
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn pg_set_suspended(value: bool) {
    crate::gpu::set_suspended(value);
    if let Some(r) = RUNTIME.lock().unwrap().as_ref() {
        let block = r.input_block.load(Ordering::Acquire);
        if block != 0 {
            let _ = r.memory.store(block + 280, u32::from(!value));
        }
    }
}

/// Release a line delivered by pg_log_fn after the asynchronous consumer copied it.
/// # Safety
/// `line` must be a callback message from this library, released exactly once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pg_free_log_line(line: *const c_char) {
    if !line.is_null() {
        drop(unsafe { CString::from_raw(line.cast_mut()) });
        PENDING_LOGS.fetch_sub(1, Ordering::AcqRel);
    }
}

/// After unregistration, wait for queued listener messages to be freed before closing it.
#[unsafe(no_mangle)]
pub extern "C" fn pg_pending_log_lines() -> u64 {
    PENDING_LOGS.load(Ordering::Acquire)
}

/// Keyboard and mouse state of the launcher's game view (site/homepage.html installInput).
static INPUT: Mutex<Option<crate::input::WindowInput>> = Mutex::new(None);
/// Runs `f` with the input state and the game's input block, once the game has published one.
fn with_input(
    f: impl FnOnce(&mut crate::input::WindowInput, &crate::memory::Memory, u64) -> anyhow::Result<()>,
) -> i32 {
    let Some(r) = RUNTIME.lock().unwrap().clone() else {
        return -1;
    };
    let block = r.input_block.load(Ordering::Acquire);
    if block == 0 {
        return -1;
    }
    let mut input = INPUT.lock().unwrap();
    match f(input.get_or_insert_with(Default::default), &r.memory, block) {
        Ok(()) => 0,
        Err(e) => {
            emit(&format!("[input] {e:#}"));
            -1
        }
    }
}
/// `code`: the DOM KeyboardEvent.code of the key ("KeyW", "ShiftLeft"). `text`: the UTF-16 unit the press typed, or 0.
/// # Safety
/// `code` must point to a valid NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pg_key(code: *const c_char, pressed: bool, text: u32) -> i32 {
    if code.is_null() {
        return -1;
    }
    let Ok(code) = unsafe { CStr::from_ptr(code) }.to_str() else {
        return -1;
    };
    with_input(|i, m, b| {
        i.key(
            m,
            b,
            code,
            pressed,
            u16::try_from(text).ok().filter(|c| *c != 0),
        )
    })
}
/// `button`: 0 left, 1 right, 2 middle, 3 back, 4 forward.
#[unsafe(no_mangle)]
pub extern "C" fn pg_mouse_button(button: u32, pressed: bool) -> i32 {
    with_input(|i, m, b| i.button(m, b, button, pressed))
}
/// Pointer position in back-buffer pixels, or a movement when `relative` (captured mouse).
#[unsafe(no_mangle)]
pub extern "C" fn pg_mouse_move(x: f64, y: f64, relative: bool) -> i32 {
    with_input(|i, m, b| i.motion(m, b, x, y, relative))
}
/// Wheel detents (fractions accumulate).
#[unsafe(no_mangle)]
pub extern "C" fn pg_mouse_wheel(notches: f64) -> i32 {
    with_input(|i, m, b| i.wheel(m, b, notches))
}
/// Whether the game holds the pointer (the page's pointer lock): mouse movement then arrives as relative motion.
#[unsafe(no_mangle)]
pub extern "C" fn pg_set_pointer_locked(locked: bool) -> i32 {
    with_input(|i, m, b| i.set_locked(m, b, locked))
}
/// Focus of the game view; losing it releases every key and button.
#[unsafe(no_mangle)]
pub extern "C" fn pg_set_focus(focused: bool) -> i32 {
    with_input(|i, m, b| i.focus(m, b, focused))
}

/// The surface is going away (Android destroys it when the app leaves the screen): the game stops presenting to it.
/// Returns once the GPU thread can no longer be inside a present to that surface.
#[unsafe(no_mangle)]
pub extern "C" fn pg_detach_surface() {
    crate::gpu::detach_surface();
    // The GPU thread takes the new (empty) surface request at its next present; presents are a frame apart.
    std::thread::sleep(std::time::Duration::from_millis(100));
}

/// Android: the `ANativeWindow*` of a `android.view.Surface`, for pg_attach_surface (JNI has to make it; the
/// launcher's NativeGameView calls this). Release it with [Java_..._releaseWindow] after pg_detach_surface.
#[cfg(target_os = "android")]
mod android {
    use std::ffi::c_void;
    #[link(name = "android")]
    unsafe extern "C" {
        fn ANativeWindow_fromSurface(env: *mut c_void, surface: *mut c_void) -> *mut c_void;
        fn ANativeWindow_release(window: *mut c_void);
    }
    /// # Safety
    /// Called by the JVM with a valid environment and Surface.
    #[unsafe(no_mangle)]
    pub unsafe extern "system" fn Java_com_playgta5_playgta5_1launcher_NativeGameView_windowOf(
        env: *mut c_void,
        _class: *mut c_void,
        surface: *mut c_void,
    ) -> i64 {
        unsafe { ANativeWindow_fromSurface(env, surface) as i64 }
    }
    /// # Safety
    /// `window` came from windowOf and is not used by the runtime any more.
    #[unsafe(no_mangle)]
    pub unsafe extern "system" fn Java_com_playgta5_playgta5_1launcher_NativeGameView_releaseWindow(
        _env: *mut c_void,
        _class: *mut c_void,
        window: i64,
    ) {
        if window != 0 {
            unsafe { ANativeWindow_release(window as *mut c_void) }
        }
    }
}

/// The start-mode choice made after the game started (the page's Story Mode / Sandbox Mode buttons): 1 Story Mode,
/// 2 Sandbox Mode, 3 Sandbox Mode on env_test. The engine waits for it part-way through loading when the run
/// configuration left it at 0; it can change until the engine takes it.
pub static START_MODE_CHOICE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
#[unsafe(no_mangle)]
pub extern "C" fn pg_set_start_mode(mode: u32) -> i32 {
    if !(1..=3).contains(&mode) {
        return -1;
    }
    // kept for an input block the game has not published yet
    START_MODE_CHOICE.store(mode, Ordering::Release);
    if let Some(r) = RUNTIME.lock().unwrap().as_ref() {
        let block = r.input_block.load(Ordering::Acquire);
        if block != 0 {
            let _ = r.memory.store(block + 440, mode);
        }
    }
    0
}
