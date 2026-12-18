//! Minimal raw C-ABI SDL2 bindings (video, input, gamecontroller, audio queue).
//! - macOS: linked against `-lSDL2` via `build.rs`.
//! - Linux: loaded dynamically from `libSDL2-2.0.so.0` at runtime via `dlopen`
//!   so ARM64 cross-compilation requires zero Linux SDL2 sysroot files.

use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int, c_void};

pub const SDL_INIT_AUDIO: u32 = 0x0000_0010;
pub const SDL_INIT_VIDEO: u32 = 0x0000_0020;
pub const SDL_INIT_GAMECONTROLLER: u32 = 0x0000_2000;

pub const AUDIO_S16LSB: u16 = 0x8010;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct SdlAudioSpec {
    pub freq: c_int,
    pub format: u16,
    pub channels: u8,
    pub silence: u8,
    pub samples: u16,
    pub padding: u16,
    pub size: u32,
    pub callback: *const c_void,
    pub userdata: *mut c_void,
}

impl Default for SdlAudioSpec {
    fn default() -> Self {
        Self {
            freq: 44_100,
            format: AUDIO_S16LSB,
            channels: 2,
            silence: 0,
            samples: 1024,
            padding: 0,
            size: 0,
            callback: std::ptr::null(),
            userdata: std::ptr::null_mut(),
        }
    }
}

pub const SDL_WINDOWPOS_CENTERED: c_int = 0x2FFF_0000u32 as c_int;
pub const SDL_WINDOW_OPENGL: u32 = 0x0000_0002;
pub const SDL_WINDOW_SHOWN: u32 = 0x0000_0004;
pub const SDL_WINDOW_HIDDEN: u32 = 0x0000_0008;
pub const SDL_WINDOW_RESIZABLE: u32 = 0x0000_0020;

pub const SDL_GL_RED_SIZE: c_int = 0;
pub const SDL_GL_GREEN_SIZE: c_int = 1;
pub const SDL_GL_BLUE_SIZE: c_int = 2;
pub const SDL_GL_ALPHA_SIZE: c_int = 3;
pub const SDL_GL_DOUBLEBUFFER: c_int = 5;
pub const SDL_GL_DEPTH_SIZE: c_int = 6;
pub const SDL_GL_CONTEXT_MAJOR_VERSION: c_int = 17;
pub const SDL_GL_CONTEXT_MINOR_VERSION: c_int = 18;
pub const SDL_GL_CONTEXT_FLAGS: c_int = 20;
pub const SDL_GL_CONTEXT_PROFILE_MASK: c_int = 21;

pub const SDL_GL_CONTEXT_PROFILE_CORE: c_int = 0x0001;
pub const SDL_GL_CONTEXT_PROFILE_ES: c_int = 0x0004;
pub const SDL_GL_CONTEXT_FORWARD_COMPATIBLE_FLAG: c_int = 0x0002;

pub const SDL_QUIT: u32 = 0x0100;
pub const SDL_WINDOWEVENT: u32 = 0x0200;
pub const SDL_KEYDOWN: u32 = 0x0300;
pub const SDL_KEYUP: u32 = 0x0301;
pub const SDL_MOUSEMOTION: u32 = 0x0400;
pub const SDL_MOUSEBUTTONDOWN: u32 = 0x0401;
pub const SDL_MOUSEBUTTONUP: u32 = 0x0402;
pub const SDL_MOUSEWHEEL: u32 = 0x0403;
pub const SDL_CONTROLLERBUTTONDOWN: u32 = 0x0651;
pub const SDL_CONTROLLERDEVICEADDED: u32 = 0x0653;

pub const SDL_WINDOWEVENT_RESIZED: u8 = 5;
pub const SDL_WINDOWEVENT_SIZE_CHANGED: u8 = 6;

pub const SCANCODE_A: usize = 4;
pub const SCANCODE_B: usize = 5;
pub const SCANCODE_C: usize = 6;
pub const SCANCODE_D: usize = 7;
pub const SCANCODE_E: usize = 8;
pub const SCANCODE_F: usize = 9;
pub const SCANCODE_G: usize = 10;
pub const SCANCODE_H: usize = 11;
pub const SCANCODE_L: usize = 15;
pub const SCANCODE_M: usize = 16;
pub const SCANCODE_N: usize = 17;
pub const SCANCODE_P: usize = 19;
pub const SCANCODE_Q: usize = 20;
pub const SCANCODE_R: usize = 21;
pub const SCANCODE_S: usize = 22;
pub const SCANCODE_T: usize = 23;
pub const SCANCODE_V: usize = 25;
pub const SCANCODE_W: usize = 26;
pub const SCANCODE_X: usize = 27;
pub const SCANCODE_Z: usize = 29;
pub const SCANCODE_1: usize = 30;
pub const SCANCODE_2: usize = 31;
pub const SCANCODE_3: usize = 32;
pub const SCANCODE_4: usize = 33;
pub const SCANCODE_RETURN: usize = 40;
pub const SCANCODE_ESCAPE: usize = 41;
pub const SCANCODE_BACKSPACE: usize = 42;
pub const SCANCODE_TAB: usize = 43;
pub const SCANCODE_SPACE: usize = 44;
pub const SCANCODE_LEFTBRACKET: usize = 47;
pub const SCANCODE_RIGHTBRACKET: usize = 48;
pub const SCANCODE_RIGHT: usize = 79;
pub const SCANCODE_LEFT: usize = 80;
pub const SCANCODE_DOWN: usize = 81;
pub const SCANCODE_UP: usize = 82;
pub const SCANCODE_LSHIFT: usize = 225;

pub const SDL_CONTROLLER_AXIS_LEFTX: c_int = 0;
pub const SDL_CONTROLLER_AXIS_LEFTY: c_int = 1;
pub const SDL_CONTROLLER_AXIS_RIGHTX: c_int = 2;
pub const SDL_CONTROLLER_AXIS_RIGHTY: c_int = 3;
pub const SDL_CONTROLLER_AXIS_TRIGGERLEFT: c_int = 4;
pub const SDL_CONTROLLER_AXIS_TRIGGERRIGHT: c_int = 5;

pub const SDL_CONTROLLER_BUTTON_A: c_int = 0;
pub const SDL_CONTROLLER_BUTTON_B: c_int = 1;
pub const SDL_CONTROLLER_BUTTON_X: c_int = 2;
pub const SDL_CONTROLLER_BUTTON_Y: c_int = 3;
pub const SDL_CONTROLLER_BUTTON_BACK: c_int = 4;
pub const SDL_CONTROLLER_BUTTON_START: c_int = 6;
pub const SDL_CONTROLLER_BUTTON_LEFTSHOULDER: c_int = 9;
pub const SDL_CONTROLLER_BUTTON_RIGHTSHOULDER: c_int = 10;
pub const SDL_CONTROLLER_BUTTON_DPAD_UP: c_int = 11;
pub const SDL_CONTROLLER_BUTTON_DPAD_DOWN: c_int = 12;
pub const SDL_CONTROLLER_BUTTON_DPAD_LEFT: c_int = 13;
pub const SDL_CONTROLLER_BUTTON_DPAD_RIGHT: c_int = 14;

#[repr(C)]
#[derive(Clone, Copy)]
pub union SdlEvent {
    pub kind: u32,
    pub padding: [u8; 56],
}

impl Default for SdlEvent {
    fn default() -> Self {
        Self { padding: [0u8; 56] }
    }
}

impl SdlEvent {
    pub fn kind(&self) -> u32 { unsafe { self.kind } }
    pub fn scancode(&self) -> usize {
        unsafe { u32::from_ne_bytes(self.padding[16..20].try_into().unwrap()) as usize }
    }
    pub fn window_event(&self) -> u8 { unsafe { self.padding[12] } }
    pub fn window_data(&self) -> (i32, i32) {
        unsafe {
            (
                i32::from_ne_bytes(self.padding[16..20].try_into().unwrap()),
                i32::from_ne_bytes(self.padding[20..24].try_into().unwrap()),
            )
        }
    }
    pub fn mouse_rel(&self) -> (i32, i32) {
        unsafe {
            (
                i32::from_ne_bytes(self.padding[28..32].try_into().unwrap()),
                i32::from_ne_bytes(self.padding[32..36].try_into().unwrap()),
            )
        }
    }
    pub fn mouse_state(&self) -> u32 {
        unsafe { u32::from_ne_bytes(self.padding[16..20].try_into().unwrap()) }
    }
    pub fn mouse_button(&self) -> u8 { unsafe { self.padding[16] } }
    pub fn wheel_y(&self) -> i32 {
        unsafe { i32::from_ne_bytes(self.padding[20..24].try_into().unwrap()) }
    }
    pub fn controller_which(&self) -> c_int {
        unsafe { i32::from_ne_bytes(self.padding[8..12].try_into().unwrap()) }
    }
    pub fn controller_button(&self) -> c_int { unsafe { self.padding[12] as c_int } }
}

#[cfg(target_os = "macos")]
mod imp {
    use super::*;
    extern "C" {
        pub fn SDL_Init(flags: u32) -> c_int;
        pub fn SDL_InitSubSystem(flags: u32) -> c_int;
        pub fn SDL_Quit();
        pub fn SDL_GetError() -> *const c_char;
        pub fn SDL_GL_SetAttribute(attr: c_int, value: c_int) -> c_int;
        pub fn SDL_CreateWindow(t: *const c_char, x: c_int, y: c_int, w: c_int, h: c_int, f: u32) -> *mut c_void;
        pub fn SDL_DestroyWindow(win: *mut c_void);
        pub fn SDL_SetWindowTitle(win: *mut c_void, title: *const c_char);
        pub fn SDL_GL_CreateContext(win: *mut c_void) -> *mut c_void;
        pub fn SDL_GL_DeleteContext(ctx: *mut c_void);
        pub fn SDL_GL_SetSwapInterval(interval: c_int) -> c_int;
        pub fn SDL_GL_SwapWindow(win: *mut c_void);
        pub fn SDL_GL_GetProcAddress(proc: *const c_char) -> *const c_void;
        pub fn SDL_GL_GetDrawableSize(win: *mut c_void, w: *mut c_int, h: *mut c_int);
        pub fn SDL_PollEvent(event: *mut SdlEvent) -> c_int;
        pub fn SDL_GetPerformanceCounter() -> u64;
        pub fn SDL_GetPerformanceFrequency() -> u64;
        pub fn SDL_Delay(ms: u32);
        pub fn SDL_NumJoysticks() -> c_int;
        pub fn SDL_IsGameController(idx: c_int) -> c_int;
        pub fn SDL_GameControllerOpen(idx: c_int) -> *mut c_void;
        pub fn SDL_GameControllerClose(gc: *mut c_void);
        pub fn SDL_GameControllerGetAxis(gc: *mut c_void, axis: c_int) -> i16;
        pub fn SDL_GameControllerGetButton(gc: *mut c_void, button: c_int) -> u8;
        pub fn SDL_OpenAudioDevice(
            device: *const c_char,
            iscapture: c_int,
            desired: *const SdlAudioSpec,
            obtained: *mut SdlAudioSpec,
            allowed_changes: c_int,
        ) -> u32;
        pub fn SDL_PauseAudioDevice(dev: u32, pause_on: c_int);
        pub fn SDL_QueueAudio(dev: u32, data: *const c_void, len: u32) -> c_int;
        pub fn SDL_GetQueuedAudioSize(dev: u32) -> u32;
        pub fn SDL_CloseAudioDevice(dev: u32);
    }

    pub struct Api;
    impl Api {
        pub fn load() -> Result<Self, String> { Ok(Self) }
        pub unsafe fn init(&self, f: u32) -> c_int { SDL_Init(f) }
        pub unsafe fn init_sub(&self, f: u32) -> c_int { SDL_InitSubSystem(f) }
        pub unsafe fn quit(&self) { SDL_Quit() }
        pub unsafe fn get_error(&self) -> *const c_char { SDL_GetError() }
        pub unsafe fn gl_set_attr(&self, a: c_int, v: c_int) -> c_int { SDL_GL_SetAttribute(a, v) }
        pub unsafe fn create_window(&self, t: *const c_char, x: c_int, y: c_int, w: c_int, h: c_int, f: u32) -> *mut c_void {
            SDL_CreateWindow(t, x, y, w, h, f)
        }
        pub unsafe fn destroy_window(&self, w: *mut c_void) { SDL_DestroyWindow(w) }
        pub unsafe fn set_window_title(&self, w: *mut c_void, t: *const c_char) { SDL_SetWindowTitle(w, t) }
        pub unsafe fn gl_create_ctx(&self, w: *mut c_void) -> *mut c_void { SDL_GL_CreateContext(w) }
        pub unsafe fn gl_delete_ctx(&self, c: *mut c_void) { SDL_GL_DeleteContext(c) }
        pub unsafe fn gl_set_swap(&self, i: c_int) -> c_int { SDL_GL_SetSwapInterval(i) }
        pub unsafe fn gl_swap(&self, w: *mut c_void) { SDL_GL_SwapWindow(w) }
        pub unsafe fn gl_proc(&self, p: *const c_char) -> *const c_void { SDL_GL_GetProcAddress(p) }
        pub unsafe fn gl_drawable_size(&self, w: *mut c_void, pw: *mut c_int, ph: *mut c_int) {
            SDL_GL_GetDrawableSize(w, pw, ph)
        }
        pub unsafe fn poll_event(&self, e: *mut SdlEvent) -> c_int { SDL_PollEvent(e) }
        pub unsafe fn perf_counter(&self) -> u64 { SDL_GetPerformanceCounter() }
        pub unsafe fn perf_freq(&self) -> u64 { SDL_GetPerformanceFrequency() }
        pub unsafe fn delay(&self, ms: u32) { SDL_Delay(ms) }
        pub unsafe fn num_joysticks(&self) -> c_int { SDL_NumJoysticks() }
        pub unsafe fn is_gc(&self, i: c_int) -> c_int { SDL_IsGameController(i) }
        pub unsafe fn gc_open(&self, i: c_int) -> *mut c_void { SDL_GameControllerOpen(i) }
        pub unsafe fn gc_close(&self, g: *mut c_void) { SDL_GameControllerClose(g) }
        pub unsafe fn gc_axis(&self, g: *mut c_void, a: c_int) -> i16 { SDL_GameControllerGetAxis(g, a) }
        pub unsafe fn gc_btn(&self, g: *mut c_void, b: c_int) -> u8 { SDL_GameControllerGetButton(g, b) }
        pub unsafe fn audio_open(&self, d: *const SdlAudioSpec, o: *mut SdlAudioSpec) -> u32 {
            SDL_OpenAudioDevice(std::ptr::null(), 0, d, o, 0)
        }
        pub unsafe fn audio_pause(&self, dev: u32, p: c_int) { SDL_PauseAudioDevice(dev, p) }
        pub unsafe fn audio_queue(&self, dev: u32, data: *const c_void, len: u32) -> c_int {
            SDL_QueueAudio(dev, data, len)
        }
        pub unsafe fn audio_queued(&self, dev: u32) -> u32 { SDL_GetQueuedAudioSize(dev) }
        pub unsafe fn audio_close(&self, dev: u32) { SDL_CloseAudioDevice(dev) }
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use super::*;

    unsafe fn sym<T>(handle: *mut c_void, name: &[u8]) -> Result<T, String> {
        let ptr = libc::dlsym(handle, name.as_ptr() as *const c_char);
        if ptr.is_null() {
            return Err(format!(
                "missing SDL2 symbol: {}",
                String::from_utf8_lossy(&name[..name.len().saturating_sub(1)])
            ));
        }
        Ok(std::mem::transmute_copy(&ptr))
    }

    pub struct Api {
        _handle: *mut c_void,
        f_init: unsafe extern "C" fn(u32) -> c_int,
        f_init_sub: unsafe extern "C" fn(u32) -> c_int,
        f_quit: unsafe extern "C" fn(),
        f_get_error: unsafe extern "C" fn() -> *const c_char,
        f_gl_set_attr: unsafe extern "C" fn(c_int, c_int) -> c_int,
        f_create_window: unsafe extern "C" fn(*const c_char, c_int, c_int, c_int, c_int, u32) -> *mut c_void,
        f_destroy_window: unsafe extern "C" fn(*mut c_void),
        f_set_title: unsafe extern "C" fn(*mut c_void, *const c_char),
        f_gl_create_ctx: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
        f_gl_delete_ctx: unsafe extern "C" fn(*mut c_void),
        f_gl_set_swap: unsafe extern "C" fn(c_int) -> c_int,
        f_gl_swap: unsafe extern "C" fn(*mut c_void),
        f_gl_proc: unsafe extern "C" fn(*const c_char) -> *const c_void,
        f_gl_size: unsafe extern "C" fn(*mut c_void, *mut c_int, *mut c_int),
        f_poll: unsafe extern "C" fn(*mut SdlEvent) -> c_int,
        f_pc: unsafe extern "C" fn() -> u64,
        f_pf: unsafe extern "C" fn() -> u64,
        f_delay: unsafe extern "C" fn(u32),
        f_njoy: unsafe extern "C" fn() -> c_int,
        f_is_gc: unsafe extern "C" fn(c_int) -> c_int,
        f_gc_open: unsafe extern "C" fn(c_int) -> *mut c_void,
        f_gc_close: unsafe extern "C" fn(*mut c_void),
        f_gc_axis: unsafe extern "C" fn(*mut c_void, c_int) -> i16,
        f_gc_btn: unsafe extern "C" fn(*mut c_void, c_int) -> u8,
        f_aopen: unsafe extern "C" fn(*const c_char, c_int, *const SdlAudioSpec, *mut SdlAudioSpec, c_int) -> u32,
        f_apause: unsafe extern "C" fn(u32, c_int),
        f_aqueue: unsafe extern "C" fn(u32, *const c_void, u32) -> c_int,
        f_aqueued: unsafe extern "C" fn(u32) -> u32,
        f_aclose: unsafe extern "C" fn(u32),
    }

    impl Api {
        pub fn load() -> Result<Self, String> {
            unsafe {
                let mut handle = std::ptr::null_mut();
                for c in [b"libSDL2-2.0.so.0\0".as_slice(), b"libSDL2.so\0".as_slice()] {
                    handle = libc::dlopen(c.as_ptr() as *const c_char, libc::RTLD_NOW | libc::RTLD_LOCAL);
                    if !handle.is_null() {
                        break;
                    }
                }
                if handle.is_null() {
                    return Err("failed to dlopen libSDL2-2.0.so.0".to_string());
                }
                Ok(Self {
                    _handle: handle,
                    f_init: sym(handle, b"SDL_Init\0")?,
                    f_init_sub: sym(handle, b"SDL_InitSubSystem\0")?,
                    f_quit: sym(handle, b"SDL_Quit\0")?,
                    f_get_error: sym(handle, b"SDL_GetError\0")?,
                    f_gl_set_attr: sym(handle, b"SDL_GL_SetAttribute\0")?,
                    f_create_window: sym(handle, b"SDL_CreateWindow\0")?,
                    f_destroy_window: sym(handle, b"SDL_DestroyWindow\0")?,
                    f_set_title: sym(handle, b"SDL_SetWindowTitle\0")?,
                    f_gl_create_ctx: sym(handle, b"SDL_GL_CreateContext\0")?,
                    f_gl_delete_ctx: sym(handle, b"SDL_GL_DeleteContext\0")?,
                    f_gl_set_swap: sym(handle, b"SDL_GL_SetSwapInterval\0")?,
                    f_gl_swap: sym(handle, b"SDL_GL_SwapWindow\0")?,
                    f_gl_proc: sym(handle, b"SDL_GL_GetProcAddress\0")?,
                    f_gl_size: sym(handle, b"SDL_GL_GetDrawableSize\0")?,
                    f_poll: sym(handle, b"SDL_PollEvent\0")?,
                    f_pc: sym(handle, b"SDL_GetPerformanceCounter\0")?,
                    f_pf: sym(handle, b"SDL_GetPerformanceFrequency\0")?,
                    f_delay: sym(handle, b"SDL_Delay\0")?,
                    f_njoy: sym(handle, b"SDL_NumJoysticks\0")?,
                    f_is_gc: sym(handle, b"SDL_IsGameController\0")?,
                    f_gc_open: sym(handle, b"SDL_GameControllerOpen\0")?,
                    f_gc_close: sym(handle, b"SDL_GameControllerClose\0")?,
                    f_gc_axis: sym(handle, b"SDL_GameControllerGetAxis\0")?,
                    f_gc_btn: sym(handle, b"SDL_GameControllerGetButton\0")?,
                    f_aopen: sym(handle, b"SDL_OpenAudioDevice\0")?,
                    f_apause: sym(handle, b"SDL_PauseAudioDevice\0")?,
                    f_aqueue: sym(handle, b"SDL_QueueAudio\0")?,
                    f_aqueued: sym(handle, b"SDL_GetQueuedAudioSize\0")?,
                    f_aclose: sym(handle, b"SDL_CloseAudioDevice\0")?,
                })
            }
        }
        pub unsafe fn init(&self, f: u32) -> c_int { (self.f_init)(f) }
        pub unsafe fn init_sub(&self, f: u32) -> c_int { (self.f_init_sub)(f) }
        pub unsafe fn quit(&self) { (self.f_quit)() }
        pub unsafe fn get_error(&self) -> *const c_char { (self.f_get_error)() }
        pub unsafe fn gl_set_attr(&self, a: c_int, v: c_int) -> c_int { (self.f_gl_set_attr)(a, v) }
        pub unsafe fn create_window(&self, t: *const c_char, x: c_int, y: c_int, w: c_int, h: c_int, f: u32) -> *mut c_void {
            (self.f_create_window)(t, x, y, w, h, f)
        }
        pub unsafe fn destroy_window(&self, w: *mut c_void) { (self.f_destroy_window)(w) }
        pub unsafe fn set_window_title(&self, w: *mut c_void, t: *const c_char) { (self.f_set_title)(w, t) }
        pub unsafe fn gl_create_ctx(&self, w: *mut c_void) -> *mut c_void { (self.f_gl_create_ctx)(w) }
        pub unsafe fn gl_delete_ctx(&self, c: *mut c_void) { (self.f_gl_delete_ctx)(c) }
        pub unsafe fn gl_set_swap(&self, i: c_int) -> c_int { (self.f_gl_set_swap)(i) }
        pub unsafe fn gl_swap(&self, w: *mut c_void) { (self.f_gl_swap)(w) }
        pub unsafe fn gl_proc(&self, p: *const c_char) -> *const c_void { (self.f_gl_proc)(p) }
        pub unsafe fn gl_drawable_size(&self, w: *mut c_void, pw: *mut c_int, ph: *mut c_int) {
            (self.f_gl_size)(w, pw, ph)
        }
        pub unsafe fn poll_event(&self, e: *mut SdlEvent) -> c_int { (self.f_poll)(e) }
        pub unsafe fn perf_counter(&self) -> u64 { (self.f_pc)() }
        pub unsafe fn perf_freq(&self) -> u64 { (self.f_pf)() }
        pub unsafe fn delay(&self, ms: u32) { (self.f_delay)(ms) }
        pub unsafe fn num_joysticks(&self) -> c_int { (self.f_njoy)() }
        pub unsafe fn is_gc(&self, i: c_int) -> c_int { (self.f_is_gc)(i) }
        pub unsafe fn gc_open(&self, i: c_int) -> *mut c_void { (self.f_gc_open)(i) }
        pub unsafe fn gc_close(&self, g: *mut c_void) { (self.f_gc_close)(g) }
        pub unsafe fn gc_axis(&self, g: *mut c_void, a: c_int) -> i16 { (self.f_gc_axis)(g, a) }
        pub unsafe fn gc_btn(&self, g: *mut c_void, b: c_int) -> u8 { (self.f_gc_btn)(g, b) }
        pub unsafe fn audio_open(&self, d: *const SdlAudioSpec, o: *mut SdlAudioSpec) -> u32 {
            (self.f_aopen)(std::ptr::null(), 0, d, o, 0)
        }
        pub unsafe fn audio_pause(&self, dev: u32, p: c_int) { (self.f_apause)(dev, p) }
        pub unsafe fn audio_queue(&self, dev: u32, data: *const c_void, len: u32) -> c_int {
            (self.f_aqueue)(dev, data, len)
        }
        pub unsafe fn audio_queued(&self, dev: u32) -> u32 { (self.f_aqueued)(dev) }
        pub unsafe fn audio_close(&self, dev: u32) { (self.f_aclose)(dev) }
    }
}

pub struct SdlWindow {
    api: imp::Api,
    win: *mut c_void,
    ctx: *mut c_void,
    controller: *mut c_void,
    audio_dev: u32,
    pub is_gles: bool,
}

impl SdlWindow {
    pub fn new(title: &str, width: i32, height: i32, hidden: bool) -> Result<Self, String> {
        let api = imp::Api::load()?;
        unsafe {
            if api.init(SDL_INIT_VIDEO | SDL_INIT_GAMECONTROLLER) != 0 {
                return Err(format!("SDL_Init failed: {}", err_str(&api)));
            }
            api.gl_set_attr(SDL_GL_RED_SIZE, 8);
            api.gl_set_attr(SDL_GL_GREEN_SIZE, 8);
            api.gl_set_attr(SDL_GL_BLUE_SIZE, 8);
            api.gl_set_attr(SDL_GL_ALPHA_SIZE, 8);
            api.gl_set_attr(SDL_GL_DEPTH_SIZE, 24);
            api.gl_set_attr(SDL_GL_DOUBLEBUFFER, 1);

            let is_gles = cfg!(not(target_os = "macos"));
            if is_gles {
                api.gl_set_attr(SDL_GL_CONTEXT_PROFILE_MASK, SDL_GL_CONTEXT_PROFILE_ES);
                api.gl_set_attr(SDL_GL_CONTEXT_MAJOR_VERSION, 3);
                api.gl_set_attr(SDL_GL_CONTEXT_MINOR_VERSION, 0);
            } else {
                api.gl_set_attr(SDL_GL_CONTEXT_PROFILE_MASK, SDL_GL_CONTEXT_PROFILE_CORE);
                api.gl_set_attr(SDL_GL_CONTEXT_MAJOR_VERSION, 3);
                api.gl_set_attr(SDL_GL_CONTEXT_MINOR_VERSION, 3);
                api.gl_set_attr(SDL_GL_CONTEXT_FLAGS, SDL_GL_CONTEXT_FORWARD_COMPATIBLE_FLAG);
            }

            let ctitle = CString::new(title).unwrap_or_else(|_| CString::new("opengt4").unwrap());
            let mut flags = SDL_WINDOW_OPENGL;
            if hidden {
                flags |= SDL_WINDOW_HIDDEN;
            } else {
                flags |= SDL_WINDOW_SHOWN | SDL_WINDOW_RESIZABLE;
            }
            let win = api.create_window(
                ctitle.as_ptr(),
                SDL_WINDOWPOS_CENTERED,
                SDL_WINDOWPOS_CENTERED,
                width,
                height,
                flags,
            );
            if win.is_null() {
                api.quit();
                return Err(format!("SDL_CreateWindow failed: {}", err_str(&api)));
            }
            let ctx = api.gl_create_ctx(win);
            if ctx.is_null() {
                api.destroy_window(win);
                api.quit();
                return Err(format!("SDL_GL_CreateContext failed: {}", err_str(&api)));
            }
            api.gl_set_swap(if hidden { 0 } else { 1 });

            let mut controller = std::ptr::null_mut();
            for i in 0..api.num_joysticks() {
                if api.is_gc(i) != 0 {
                    controller = api.gc_open(i);
                    if !controller.is_null() {
                        break;
                    }
                }
            }

            Ok(Self {
                api,
                win,
                ctx,
                controller,
                audio_dev: 0,
                is_gles,
            })
        }
    }

    pub fn open_audio(&mut self, sample_rate: i32) -> bool {
        if self.audio_dev != 0 {
            return true;
        }
        unsafe {
            if self.api.init_sub(SDL_INIT_AUDIO) != 0 {
                return false;
            }
            let desired = SdlAudioSpec {
                freq: sample_rate,
                ..Default::default()
            };
            let mut obtained = SdlAudioSpec::default();
            let dev = self.api.audio_open(&desired, &mut obtained);
            if dev == 0 {
                return false;
            }
            self.api.audio_pause(dev, 0);
            self.audio_dev = dev;
            true
        }
    }

    pub fn queued_audio_bytes(&self) -> u32 {
        if self.audio_dev == 0 {
            return 0;
        }
        unsafe { self.api.audio_queued(self.audio_dev) }
    }

    pub fn queue_audio_i16(&self, samples: &[i16]) {
        if self.audio_dev == 0 || samples.is_empty() {
            return;
        }
        unsafe {
            let _ = self.api.audio_queue(
                self.audio_dev,
                samples.as_ptr() as *const c_void,
                (samples.len() * 2) as u32,
            );
        }
    }

    pub fn proc_address(&self, name: &str) -> *const c_void {
        let cname = CString::new(name).unwrap();
        unsafe { self.api.gl_proc(cname.as_ptr()) }
    }

    pub fn set_title(&self, title: &str) {
        if let Ok(ct) = CString::new(title) {
            unsafe { self.api.set_window_title(self.win, ct.as_ptr()) };
        }
    }

    pub fn drawable_size(&self) -> (i32, i32) {
        let (mut w, mut h) = (0, 0);
        unsafe { self.api.gl_drawable_size(self.win, &mut w, &mut h) };
        (w.max(1), h.max(1))
    }

    pub fn swap(&self) {
        unsafe { self.api.gl_swap(self.win) };
    }

    pub fn poll_event(&self) -> Option<SdlEvent> {
        let mut ev = SdlEvent::default();
        if unsafe { self.api.poll_event(&mut ev) } != 0 {
            Some(ev)
        } else {
            None
        }
    }

    pub fn try_open_controller(&mut self, idx: c_int) {
        if self.controller.is_null() {
            unsafe {
                if self.api.is_gc(idx) != 0 {
                    self.controller = self.api.gc_open(idx);
                }
            }
        }
    }

    pub fn axis(&self, axis: c_int) -> f32 {
        if self.controller.is_null() {
            return 0.0;
        }
        let v = unsafe { self.api.gc_axis(self.controller, axis) } as f32 / 32768.0;
        if axis == SDL_CONTROLLER_AXIS_TRIGGERLEFT || axis == SDL_CONTROLLER_AXIS_TRIGGERRIGHT {
            if v < 0.04 { 0.0 } else { v.clamp(0.0, 1.0) }
        } else if v.abs() < 0.12 {
            0.0
        } else {
            v.clamp(-1.0, 1.0)
        }
    }

    pub fn button(&self, btn: c_int) -> bool {
        if self.controller.is_null() {
            return false;
        }
        unsafe { self.api.gc_btn(self.controller, btn) != 0 }
    }

    pub fn now_sec(&self) -> f64 {
        unsafe { self.api.perf_counter() as f64 / self.api.perf_freq().max(1) as f64 }
    }

    pub fn delay_ms(&self, ms: u32) {
        unsafe { self.api.delay(ms) };
    }
}

impl Drop for SdlWindow {
    fn drop(&mut self) {
        unsafe {
            if self.audio_dev != 0 {
                self.api.audio_close(self.audio_dev);
            }
            if !self.controller.is_null() {
                self.api.gc_close(self.controller);
            }
            self.api.gl_delete_ctx(self.ctx);
            self.api.destroy_window(self.win);
            self.api.quit();
        }
    }
}

unsafe fn err_str(api: &imp::Api) -> String {
    let p = api.get_error();
    if p.is_null() {
        "unknown SDL error".to_string()
    } else {
        CStr::from_ptr(p).to_string_lossy().into_owned()
    }
}
