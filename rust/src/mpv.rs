//! The slice of the libmpv C API the player uses, loaded at run time from
//! `libmpv-2.dll` (or `libmpv.so.2`), the same library the Flutter app ships.
//! Loading it at run time needs no import library or headers to build.

use std::ffi::{CStr, CString, c_char, c_double, c_int, c_void};
use std::path::PathBuf;
use std::sync::OnceLock;

pub const FORMAT_NONE: c_int = 0;
pub const FORMAT_FLAG: c_int = 3;
pub const FORMAT_DOUBLE: c_int = 5;

pub const EVENT_SHUTDOWN: c_int = 1;
pub const EVENT_END_FILE: c_int = 7;
pub const EVENT_PROPERTY_CHANGE: c_int = 22;

pub const END_FILE_EOF: c_int = 0;
pub const END_FILE_ERROR: c_int = 4;

const RENDER_PARAM_INVALID: c_int = 0;
const RENDER_PARAM_API_TYPE: c_int = 1;
const RENDER_PARAM_OPENGL_INIT_PARAMS: c_int = 2;
const RENDER_PARAM_OPENGL_FBO: c_int = 3;
const RENDER_PARAM_FLIP_Y: c_int = 4;

#[repr(C)]
pub struct Event {
    pub event_id: c_int,
    pub error: c_int,
    pub reply_userdata: u64,
    pub data: *mut c_void,
}

#[repr(C)]
pub struct EventProperty {
    pub name: *const c_char,
    pub format: c_int,
    pub data: *mut c_void,
}

#[repr(C)]
pub struct EventEndFile {
    pub reason: c_int,
    pub error: c_int,
}

#[repr(C)]
struct RenderParam {
    kind: c_int,
    data: *mut c_void,
}

#[repr(C)]
struct OpenGlInitParams {
    get_proc_address: extern "C" fn(*mut c_void, *const c_char) -> *mut c_void,
    get_proc_address_ctx: *mut c_void,
}

#[repr(C)]
struct OpenGlFbo {
    fbo: c_int,
    w: c_int,
    h: c_int,
    internal_format: c_int,
}

enum Handle {}
enum RenderHandle {}

struct Api {
    _lib: libloading::Library,
    create: unsafe extern "C" fn() -> *mut Handle,
    initialize: unsafe extern "C" fn(*mut Handle) -> c_int,
    terminate_destroy: unsafe extern "C" fn(*mut Handle),
    set_option_string: unsafe extern "C" fn(*mut Handle, *const c_char, *const c_char) -> c_int,
    set_property_string: unsafe extern "C" fn(*mut Handle, *const c_char, *const c_char) -> c_int,
    get_property: unsafe extern "C" fn(*mut Handle, *const c_char, c_int, *mut c_void) -> c_int,
    command: unsafe extern "C" fn(*mut Handle, *mut *const c_char) -> c_int,
    observe_property: unsafe extern "C" fn(*mut Handle, u64, *const c_char, c_int) -> c_int,
    wait_event: unsafe extern "C" fn(*mut Handle, c_double) -> *mut Event,
    wakeup: unsafe extern "C" fn(*mut Handle),
    render_create: unsafe extern "C" fn(*mut *mut RenderHandle, *mut Handle, *mut RenderParam) -> c_int,
    render_set_update_callback: unsafe extern "C" fn(*mut RenderHandle, extern "C" fn(*mut c_void), *mut c_void),
    render_update: unsafe extern "C" fn(*mut RenderHandle) -> u64,
    render_render: unsafe extern "C" fn(*mut RenderHandle, *mut RenderParam) -> c_int,
    render_free: unsafe extern "C" fn(*mut RenderHandle),
}

const LIBRARY: &str = if cfg!(windows) { "libmpv-2.dll" } else { "libmpv.so.2" };

/// Next to the executable first, as the installer places it, then the
/// system's search path.
fn load() -> Result<Api, String> {
    let beside_exe = std::env::current_exe().ok().and_then(|p| Some(p.parent()?.join(LIBRARY)));
    let candidates = beside_exe.into_iter().chain([PathBuf::from(LIBRARY)]);
    let mut last_error = String::new();
    for path in candidates {
        // SAFETY: libmpv's initialisers have no preconditions.
        match unsafe { libloading::Library::new(&path) } {
            Ok(lib) => return bind(lib).map_err(|e| format!("{LIBRARY}: {e}")),
            Err(e) => last_error = e.to_string(),
        }
    }
    Err(format!("{LIBRARY} not found: {last_error}"))
}

fn bind(lib: libloading::Library) -> Result<Api, libloading::Error> {
    // SAFETY: each symbol is given its exact signature from mpv/client.h and
    // mpv/render.h (client API 2.x), and the pointers live as long as `_lib`.
    unsafe {
        Ok(Api {
            create: *lib.get(b"mpv_create")?,
            initialize: *lib.get(b"mpv_initialize")?,
            terminate_destroy: *lib.get(b"mpv_terminate_destroy")?,
            set_option_string: *lib.get(b"mpv_set_option_string")?,
            set_property_string: *lib.get(b"mpv_set_property_string")?,
            get_property: *lib.get(b"mpv_get_property")?,
            command: *lib.get(b"mpv_command")?,
            observe_property: *lib.get(b"mpv_observe_property")?,
            wait_event: *lib.get(b"mpv_wait_event")?,
            wakeup: *lib.get(b"mpv_wakeup")?,
            render_create: *lib.get(b"mpv_render_context_create")?,
            render_set_update_callback: *lib.get(b"mpv_render_context_set_update_callback")?,
            render_update: *lib.get(b"mpv_render_context_update")?,
            render_render: *lib.get(b"mpv_render_context_render")?,
            render_free: *lib.get(b"mpv_render_context_free")?,
            _lib: lib,
        })
    }
}

fn api() -> Result<&'static Api, String> {
    static API: OnceLock<Result<Api, String>> = OnceLock::new();
    API.get_or_init(load).as_ref().map_err(Clone::clone)
}

fn c(s: &str) -> CString {
    CString::new(s.replace('\0', "")).unwrap()
}

/// One mpv instance. libmpv's client API is thread-safe.
pub struct Mpv {
    api: &'static Api,
    handle: *mut Handle,
}

// SAFETY: every mpv_* client function may be called from any thread.
unsafe impl Send for Mpv {}
unsafe impl Sync for Mpv {}

impl Mpv {
    /// `options` are set before initialisation, as name and value.
    pub fn new(options: &[(&str, &str)]) -> Result<Self, String> {
        let api = api()?;
        // SAFETY: a null handle is checked; options precede mpv_initialize.
        unsafe {
            let handle = (api.create)();
            if handle.is_null() {
                return Err("mpv_create failed".into());
            }
            let mpv = Self { api, handle };
            for (name, value) in options {
                (api.set_option_string)(handle, c(name).as_ptr(), c(value).as_ptr());
            }
            if (api.initialize)(handle) < 0 {
                return Err("mpv_initialize failed".into());
            }
            Ok(mpv)
        }
    }

    pub fn set(&self, name: &str, value: &str) -> bool {
        // SAFETY: both strings outlive the call.
        unsafe { (self.api.set_property_string)(self.handle, c(name).as_ptr(), c(value).as_ptr()) >= 0 }
    }

    pub fn get_f64(&self, name: &str) -> Option<f64> {
        let mut out = 0.0f64;
        // SAFETY: MPV_FORMAT_DOUBLE writes one double into `out`.
        let ok = unsafe { (self.api.get_property)(self.handle, c(name).as_ptr(), FORMAT_DOUBLE, (&raw mut out).cast()) };
        (ok >= 0).then_some(out)
    }

    pub fn command(&self, args: &[&str]) -> bool {
        let owned: Vec<CString> = args.iter().map(|a| c(a)).collect();
        let mut pointers: Vec<*const c_char> = owned.iter().map(|a| a.as_ptr()).collect();
        pointers.push(std::ptr::null());
        // SAFETY: a null-terminated array of strings that outlive the call.
        unsafe { (self.api.command)(self.handle, pointers.as_mut_ptr()) >= 0 }
    }

    pub fn observe(&self, id: u64, name: &str, format: c_int) {
        // SAFETY: the name is copied by mpv.
        unsafe { (self.api.observe_property)(self.handle, id, c(name).as_ptr(), format) };
    }

    /// Waits up to `timeout` seconds; negative waits for ever. Only one
    /// thread may wait, and the event lives until the next wait.
    pub fn wait_event(&self, timeout: f64) -> &Event {
        // SAFETY: mpv returns a pointer valid until the next wait_event.
        unsafe { &*(self.api.wait_event)(self.handle, timeout) }
    }

    /// Ends a `wait_event` early.
    pub fn wakeup(&self) {
        // SAFETY: valid handle.
        unsafe { (self.api.wakeup)(self.handle) }
    }
}

impl Drop for Mpv {
    fn drop(&mut self) {
        // SAFETY: the last owner; render contexts hold an Arc and are gone.
        unsafe { (self.api.terminate_destroy)(self.handle) }
    }
}

/// A property change, read off an event.
pub fn property(event: &Event) -> Option<(&str, Option<f64>, Option<bool>)> {
    if event.event_id != EVENT_PROPERTY_CHANGE {
        return None;
    }
    // SAFETY: PROPERTY_CHANGE events carry an mpv_event_property, whose data
    // matches its format.
    unsafe {
        let p = &*(event.data as *const EventProperty);
        let name = CStr::from_ptr(p.name).to_str().ok()?;
        Some(match p.format {
            FORMAT_DOUBLE => (name, Some(*(p.data as *const f64)), None),
            FORMAT_FLAG => (name, None, Some(*(p.data as *const c_int) != 0)),
            _ => (name, None, None),
        })
    }
}

/// The reason of an END_FILE event.
pub fn end_file_reason(event: &Event) -> Option<c_int> {
    // SAFETY: END_FILE events carry an mpv_event_end_file.
    (event.event_id == EVENT_END_FILE).then(|| unsafe { (*(event.data as *const EventEndFile)).reason })
}

/// Renders into OpenGL. Create, render and drop it on the GL thread, with the
/// context current.
pub struct RenderContext {
    mpv: std::sync::Arc<Mpv>,
    handle: *mut RenderHandle,
    _proc_address: Box<ProcAddress>,
    _on_update: Box<Box<dyn Fn() + Send + Sync>>,
}

type ProcAddress = std::sync::Arc<dyn Fn(&CStr) -> *const c_void + Send + Sync>;

extern "C" fn proc_address(ctx: *mut c_void, name: *const c_char) -> *mut c_void {
    // SAFETY: ctx is the boxed ProcAddress this context owns.
    unsafe { (*(ctx as *const ProcAddress))(CStr::from_ptr(name)) as *mut c_void }
}

extern "C" fn update_trampoline(ctx: *mut c_void) {
    // SAFETY: ctx is the boxed callback this context owns.
    unsafe { (*(ctx as *const Box<dyn Fn() + Send + Sync>))() }
}

impl RenderContext {
    /// `on_update` runs on an mpv thread when a new frame is due.
    pub fn new(
        mpv: std::sync::Arc<Mpv>,
        get_proc_address: ProcAddress,
        on_update: Box<dyn Fn() + Send + Sync>,
    ) -> Result<Self, String> {
        let mut proc = Box::new(get_proc_address);
        let mut update = Box::new(on_update);
        let api_type = c("opengl");
        let mut init = OpenGlInitParams { get_proc_address: proc_address, get_proc_address_ctx: (&raw mut *proc).cast() };
        let mut params = [
            RenderParam { kind: RENDER_PARAM_API_TYPE, data: api_type.as_ptr() as *mut c_void },
            RenderParam { kind: RENDER_PARAM_OPENGL_INIT_PARAMS, data: (&raw mut init).cast() },
            RenderParam { kind: RENDER_PARAM_INVALID, data: std::ptr::null_mut() },
        ];
        let mut handle = std::ptr::null_mut();
        // SAFETY: params follow render.h; the boxes stay alive with `Self`.
        unsafe {
            if (mpv.api.render_create)(&mut handle, mpv.handle, params.as_mut_ptr()) < 0 {
                return Err("mpv_render_context_create failed".into());
            }
            (mpv.api.render_set_update_callback)(handle, update_trampoline, (&raw mut *update).cast());
        }
        Ok(Self { mpv, handle, _proc_address: proc, _on_update: update })
    }

    /// Draws the current frame into framebuffer `fbo`, `w` by `h` pixels.
    pub fn render(&self, fbo: u32, w: i32, h: i32) {
        let mut target = OpenGlFbo { fbo: fbo as c_int, w, h, internal_format: 0 };
        let mut flip: c_int = 1;
        let mut params = [
            RenderParam { kind: RENDER_PARAM_OPENGL_FBO, data: (&raw mut target).cast() },
            RenderParam { kind: RENDER_PARAM_FLIP_Y, data: (&raw mut flip).cast() },
            RenderParam { kind: RENDER_PARAM_INVALID, data: std::ptr::null_mut() },
        ];
        // SAFETY: called on the GL thread, with the context current.
        unsafe {
            (self.mpv.api.render_update)(self.handle);
            (self.mpv.api.render_render)(self.handle, params.as_mut_ptr());
        }
    }
}

impl Drop for RenderContext {
    fn drop(&mut self) {
        // SAFETY: freed before the Mpv it holds, on the GL thread.
        unsafe { (self.mpv.api.render_free)(self.handle) }
    }
}
