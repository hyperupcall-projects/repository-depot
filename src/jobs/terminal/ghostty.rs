//! The subset of the stable libghostty-vt 1.1 C ABI used by the runner.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr::{self, NonNull};
use std::sync::OnceLock;

use anyhow::{Context, Result, bail, ensure};
use libloading::Library;

type Handle = *mut c_void;
type Allocate = unsafe extern "C" fn(*const c_void, *mut Handle) -> c_int;
type Free = unsafe extern "C" fn(Handle);
type Get = unsafe extern "C" fn(Handle, c_int, *mut c_void) -> c_int;
type Next = unsafe extern "C" fn(Handle) -> bool;

#[repr(C)]
struct Buffer {
    ptr: *mut u8,
    cap: usize,
    len: usize,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Rgb(u8, u8, u8);

#[repr(C)]
struct ViewportScroll {
    tag: c_int,
    value: ScrollValue,
}

#[repr(C)]
union ScrollValue {
    delta: isize,
    padding: [u64; 2],
}

#[repr(C)]
struct Mode {
    mode: u16,
    enabled: bool,
}

#[repr(C)]
#[derive(Default)]
struct Style {
    colors: [[u8; 4]; 3],
    flags: u16,
    reserved: u16,
}

const STYLE_INVERSE: u16 = 1 << 4;
const STYLE_INVISIBLE: u16 = 1 << 5;

macro_rules! ghostty_api {
    ($($name:ident: $signature:ty),+ $(,)?) => {
        struct Api {
            _library: Library,
            $($name: $signature),+
        }

        impl Api {
            fn load() -> Result<Self> {
                let library = installed_library()?;
                // SAFETY: the platform loads the installed native library. Each symbol below
                // uses its libghostty-vt 1.1 C declaration and the library stays loaded.
                unsafe {
                    let version: unsafe extern "C" fn() -> *const c_char =
                        *library.get(b"ghostty_version")?;
                    let version = CStr::from_ptr(version()).to_str()?;
                    let mut parts = version.split('.');
                    ensure!(parts.next() == Some("1") &&
                        parts.next().and_then(|part| part.parse::<u32>().ok()).is_some_and(|minor| minor >= 1),
                        "terminal mode requires libghostty-vt 1.1 or newer in the 1.x series (found {version})");
                    $(let $name = *library.get(concat!("ghostty_", stringify!($name)).as_bytes())?;)+
                    Ok(Self { _library: library, $($name),+ })
                }
            }
        }
    };
}

ghostty_api! {
    terminal_new: unsafe extern "C" fn(*const c_void, *mut Handle, u16, u16) -> c_int,
    terminal_free: Free,
    terminal_resize: unsafe extern "C" fn(Handle, u16, u16, u32, u32) -> c_int,
    terminal_set: unsafe extern "C" fn(Handle, c_int, *const c_void) -> c_int,
    terminal_get: Get,
    terminal_vt_write: unsafe extern "C" fn(Handle, *const u8, usize),
    terminal_scroll_viewport: unsafe extern "C" fn(Handle, ViewportScroll) -> c_int,
    render_state_new: Allocate,
    render_state_free: Free,
    render_state_update: unsafe extern "C" fn(Handle, Handle) -> c_int,
    render_state_get: Get,
    render_state_row_iterator_new: Allocate,
    render_state_row_iterator_free: Free,
    render_state_row_iterator_next: Next,
    render_state_row_get: Get,
    render_state_row_cells_new: Allocate,
    render_state_row_cells_free: Free,
    render_state_row_cells_next: Next,
    render_state_row_cells_get: Get,
    key_encoder_new: Allocate,
    key_encoder_free: Free,
    key_encoder_set_from_terminal: unsafe extern "C" fn(Handle, Handle) -> c_int,
    key_encoder_encode: unsafe extern "C" fn(Handle, Handle, *mut u8, usize, *mut usize) -> c_int,
    key_event_new: Allocate,
    key_event_free: Free,
    key_event_set_action: unsafe extern "C" fn(Handle, c_int) -> c_int,
    key_event_set_key: unsafe extern "C" fn(Handle, c_int) -> c_int,
    key_event_set_mods: unsafe extern "C" fn(Handle, u16) -> c_int,
    key_event_set_unshifted_codepoint: unsafe extern "C" fn(Handle, u32) -> c_int,
    paste_encode: unsafe extern "C" fn(*mut c_char, usize, bool, *mut u8, usize, *mut usize) -> c_int,
}

static API: OnceLock<Result<Api, String>> = OnceLock::new();

fn installed_library() -> Result<Library> {
    const NAME: &str = "libghostty-vt.so.1";
    // SAFETY: look only next to Depot's executable and on the native loader's search path.
    unsafe {
        if let Ok(executable) = std::env::current_exe() {
            let adjacent = executable.with_file_name(NAME);
            if adjacent.is_file() {
                return Library::new(adjacent).context("load libghostty-vt alongside Depot");
            }
        }
        Library::new(NAME)
    }
    .context("install libghostty-vt 1.1 or newer to run in a terminal")
}

struct Resource {
    handle: NonNull<c_void>,
    free: Free,
}

// SAFETY: these owned objects have no thread affinity. All access to a session's
// Ghostty objects is serialized by the same mutex, including synchronous callbacks.
unsafe impl Send for Resource {}

impl Resource {
    fn new(free: Free, init: impl FnOnce(*mut Handle) -> c_int) -> Result<Self> {
        let mut handle = ptr::null_mut();
        let result = init(&mut handle);
        match NonNull::new(handle) {
            Some(handle) if result == 0 => Ok(Self { handle, free }),
            _ => bail!("libghostty-vt allocation failed ({result})"),
        }
    }

    fn allocate(new: Allocate, free: Free) -> Result<Self> {
        // SAFETY: null selects the default allocator and the output slot is writable.
        Self::new(free, |out| unsafe { new(ptr::null(), out) })
    }

    fn ptr(&self) -> Handle {
        self.handle.as_ptr()
    }
}

impl Drop for Resource {
    fn drop(&mut self) {
        // SAFETY: the resource is owned and freed exactly once by its matching function.
        unsafe { (self.free)(self.ptr()) }
    }
}

#[derive(Default)]
pub struct Frame {
    pub rows: Vec<Vec<Cell>>,
    pub cursor: Option<(u16, u16)>,
    pub fg: [u8; 3],
    pub bg: [u8; 3],
}

pub struct Cell {
    pub text: String,
    pub fg: Option<[u8; 3]>,
    pub bg: Option<[u8; 3]>,
}

#[derive(Default)]
struct Replies {
    bytes: Vec<u8>,
}

pub(super) struct Emulator {
    api: &'static Api,
    terminal: Resource,
    render: Resource,
    rows: Resource,
    cells: Resource,
    encoder: Resource,
    key_event: Resource,
    replies: Box<Replies>,
}

impl Emulator {
    pub(super) fn new(size: super::Size) -> Result<Self> {
        let api = API
            .get_or_init(|| Api::load().map_err(|error| format!("{error:#}")))
            .as_ref()
            .map_err(|error| anyhow::anyhow!("{error}"))?;
        // SAFETY: the default allocator and the output pointer are valid, and size is positive.
        let terminal = Resource::new(api.terminal_free, |out| unsafe {
            (api.terminal_new)(ptr::null(), out, size.cols, size.rows)
        })?;
        let mut emulator = Self {
            api,
            terminal,
            render: Resource::allocate(api.render_state_new, api.render_state_free)?,
            rows: Resource::allocate(
                api.render_state_row_iterator_new,
                api.render_state_row_iterator_free,
            )?,
            cells: Resource::allocate(
                api.render_state_row_cells_new,
                api.render_state_row_cells_free,
            )?,
            encoder: Resource::allocate(api.key_encoder_new, api.key_encoder_free)?,
            key_event: Resource::allocate(api.key_event_new, api.key_event_free)?,
            replies: Box::default(),
        };
        // SAFETY: the callback and its stable heap allocation outlive the terminal.
        // Ghostty calls it synchronously while the session holds the emulator lock.
        unsafe {
            (api.terminal_set)(
                emulator.terminal.ptr(),
                1,
                ptr::from_mut(emulator.replies.as_mut()).cast(),
            );
            (api.terminal_set)(emulator.terminal.ptr(), 2, write_reply as *const c_void);
        }
        Ok(emulator)
    }

    pub(super) fn resize(&mut self, size: super::Size) -> Vec<u8> {
        // SAFETY: the handle is live and the size is positive.
        unsafe {
            (self.api.terminal_resize)(
                self.terminal.ptr(),
                size.cols,
                size.rows,
                size.cell_width.into(),
                size.cell_height.into(),
            );
        }
        std::mem::take(&mut self.replies.bytes)
    }

    pub(super) fn feed(&mut self, bytes: &[u8]) -> Vec<u8> {
        // SAFETY: the buffer is valid for the duration of the call.
        unsafe { (self.api.terminal_vt_write)(self.terminal.ptr(), bytes.as_ptr(), bytes.len()) }
        std::mem::take(&mut self.replies.bytes)
    }

    pub(super) fn scroll(&mut self, lines: isize) {
        let behavior = ViewportScroll {
            tag: 2, // GHOSTTY_TERMINAL_SCROLL_VIEWPORT_DELTA
            value: ScrollValue { delta: lines },
        };
        // SAFETY: the tag matches the initialized member of the C union.
        unsafe { (self.api.terminal_scroll_viewport)(self.terminal.ptr(), behavior) };
    }

    pub(super) fn key(&mut self, key: i32, codepoint: u32, mods: u16, repeat: bool) -> Vec<u8> {
        let api = self.api;
        let event = self.key_event.ptr();
        let encoder = self.encoder.ptr();
        let mut output = [0; 128];
        let mut size = 0;
        // SAFETY: the handles belong to this emulator and size/output have writable storage.
        let result = unsafe {
            (api.key_event_set_key)(event, key);
            (api.key_event_set_unshifted_codepoint)(event, codepoint);
            (api.key_event_set_mods)(event, mods);
            (api.key_event_set_action)(event, if repeat { 2 } else { 1 });
            (api.key_encoder_set_from_terminal)(encoder, self.terminal.ptr());
            (api.key_encoder_encode)(encoder, event, output.as_mut_ptr(), output.len(), &mut size)
        };
        if result == 0 {
            output[..size].to_vec()
        } else {
            Vec::new()
        }
    }

    pub(super) fn paste(&mut self, text: &str) -> Vec<u8> {
        let mut mode = Mode {
            mode: 2004,
            enabled: false,
        }; // DEC bracketed paste
        let mut input = text.as_bytes().to_vec();
        let mut output = vec![0; input.len() + 16];
        let mut length = 0;
        // SAFETY: the data key accepts a GhosttyTerminalModeQuery. The encoder may
        // modify input, and output has space for the encoded text and delimiters.
        let result = unsafe {
            (self.api.terminal_get)(self.terminal.ptr(), 37, ptr::from_mut(&mut mode).cast());
            (self.api.paste_encode)(
                input.as_mut_ptr().cast(),
                input.len(),
                mode.enabled,
                output.as_mut_ptr(),
                output.len(),
                &mut length,
            )
        };
        output.truncate(if result == 0 { length } else { 0 });
        output
    }

    pub(super) fn frame(&mut self) -> Option<Frame> {
        let api = self.api;
        let render = self.render.ptr();
        let mut rows = self.rows.ptr();
        let mut cells = self.cells.ptr();
        // SAFETY: the handles are live and all render queries use the output type documented
        // in render.h. The iterators are used only after initialization, until the next update.
        unsafe {
            if (api.render_state_update)(render, self.terminal.ptr()) != 0 {
                return None;
            }
            let fg = get::<Rgb>(api.render_state_get, render, 6).unwrap_or(Rgb(220, 220, 220));
            let bg = get::<Rgb>(api.render_state_get, render, 5).unwrap_or(Rgb(16, 16, 16));
            let cursor = get::<bool>(api.render_state_get, render, 11)
                .filter(|visible| *visible)
                .and_then(|_| {
                    Some((
                        get(api.render_state_get, render, 15)?,
                        get(api.render_state_get, render, 16)?,
                    ))
                });
            if (api.render_state_get)(render, 4, ptr::from_mut(&mut rows).cast()) != 0 {
                return None;
            }
            let mut frame = Frame {
                rows: Vec::new(),
                cursor,
                fg: rgb(fg),
                bg: rgb(bg),
            };
            let mut utf8 = vec![0; 32];
            while (api.render_state_row_iterator_next)(rows) {
                if (api.render_state_row_get)(rows, 3, ptr::from_mut(&mut cells).cast()) != 0 {
                    return None;
                }
                let mut row = Vec::new();
                while (api.render_state_row_cells_next)(cells) {
                    let mut data = Buffer {
                        ptr: utf8.as_mut_ptr(),
                        cap: utf8.len(),
                        len: 0,
                    };
                    let mut result =
                        (api.render_state_row_cells_get)(cells, 9, ptr::from_mut(&mut data).cast());
                    if data.len > utf8.len() {
                        utf8.resize(data.len, 0);
                        data = Buffer {
                            ptr: utf8.as_mut_ptr(),
                            cap: utf8.len(),
                            len: 0,
                        };
                        result = (api.render_state_row_cells_get)(
                            cells,
                            9,
                            ptr::from_mut(&mut data).cast(),
                        );
                    }
                    let style =
                        get::<Style>(api.render_state_row_cells_get, cells, 2).unwrap_or_default();
                    let text = if result == 0 && style.flags & STYLE_INVISIBLE == 0 {
                        String::from_utf8_lossy(&utf8[..data.len]).into_owned()
                    } else {
                        String::new()
                    };
                    let foreground = get(api.render_state_row_cells_get, cells, 6).map(rgb);
                    let background = get(api.render_state_row_cells_get, cells, 5).map(rgb);
                    let (fg, bg) = if style.flags & STYLE_INVERSE != 0 {
                        (
                            Some(background.unwrap_or(frame.bg)),
                            Some(foreground.unwrap_or(frame.fg)),
                        )
                    } else {
                        (foreground, background)
                    };
                    row.push(Cell { text, fg, bg });
                }
                frame.rows.push(row);
            }
            Some(frame)
        }
    }
}

fn rgb(value: Rgb) -> [u8; 3] {
    [value.0, value.1, value.2]
}

unsafe fn get<T: Default>(get: Get, handle: Handle, field: c_int) -> Option<T> {
    let mut value = T::default();
    // SAFETY: the caller ensures this field returns T and the handle is live.
    (unsafe { get(handle, field, ptr::from_mut(&mut value).cast()) } == 0).then_some(value)
}

unsafe extern "C" fn write_reply(_: Handle, user: *mut c_void, bytes: *const u8, length: usize) {
    if length != 0 {
        // SAFETY: user is the emulator's reply buffer and bytes are borrowed for this call.
        let replies = unsafe { &mut *user.cast::<Replies>() };
        replies
            .bytes
            .extend_from_slice(unsafe { std::slice::from_raw_parts(bytes, length) });
    }
}
