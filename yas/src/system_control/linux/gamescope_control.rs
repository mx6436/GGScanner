//! Input injection for the gamescope controller through libei (EIS socket).
//!
//! Mirrors MaaFramework's `LinuxControlUnit` EiInput: connect to the EIS
//! socket exposed by gamescope (`$XDG_RUNTIME_DIR/gamescope-<n>-ei`), bind
//! pointer/keyboard/button/scroll capabilities, and emulate a virtual device
//! with absolute pointer coordinates in gamescope's output space.

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::path::PathBuf;

use anyhow::{anyhow, Result};
use enigo::Key;
use evdev::KeyCode;
use libloading::{Library, Symbol};

use crate::gamescope;
use crate::utils;

const EI_DEVICE_CAP_POINTER: c_int = 1 << 0;
const EI_DEVICE_CAP_POINTER_ABSOLUTE: c_int = 1 << 1;
const EI_DEVICE_CAP_KEYBOARD: c_int = 1 << 2;
const EI_DEVICE_CAP_SCROLL: c_int = 1 << 4;
const EI_DEVICE_CAP_BUTTON: c_int = 1 << 5;

const EI_EVENT_CONNECT: c_int = 1;
const EI_EVENT_DISCONNECT: c_int = 2;
const EI_EVENT_SEAT_ADDED: c_int = 3;
const EI_EVENT_DEVICE_ADDED: c_int = 5;
const EI_EVENT_DEVICE_REMOVED: c_int = 6;
const EI_EVENT_DEVICE_PAUSED: c_int = 7;
const EI_EVENT_DEVICE_RESUMED: c_int = 8;
const EI_EVENT_KEYBOARD_MODIFIERS: c_int = 9;
const EI_EVENT_SYNC: c_int = 91;

const BTN_LEFT: u32 = 0x110;

#[repr(C)]
struct Ei {
    _private: [u8; 0],
}
#[repr(C)]
struct EiSeat {
    _private: [u8; 0],
}
#[repr(C)]
struct EiDevice {
    _private: [u8; 0],
}
#[repr(C)]
struct EiEvent {
    _private: [u8; 0],
}

type FnNewSender = unsafe extern "C" fn(*mut c_void) -> *mut Ei;
type FnUnrefEi = unsafe extern "C" fn(*mut Ei) -> *mut Ei;
type FnConfigureName = unsafe extern "C" fn(*mut Ei, *const c_char);
type FnSetupBackendSocket = unsafe extern "C" fn(*mut Ei, *const c_char) -> c_int;
type FnGetFd = unsafe extern "C" fn(*mut Ei) -> c_int;
type FnDispatch = unsafe extern "C" fn(*mut Ei);
type FnGetEvent = unsafe extern "C" fn(*mut Ei) -> *mut EiEvent;
type FnEventUnref = unsafe extern "C" fn(*mut EiEvent) -> *mut EiEvent;
type FnEventGetType = unsafe extern "C" fn(*mut EiEvent) -> c_int;
type FnEventGetSeat = unsafe extern "C" fn(*mut EiEvent) -> *mut EiSeat;
type FnEventGetDevice = unsafe extern "C" fn(*mut EiEvent) -> *mut EiDevice;
type FnSeatBindCapabilities = unsafe extern "C" fn(*mut EiSeat, ...);
type FnDeviceHasCapability = unsafe extern "C" fn(*mut EiDevice, c_int) -> bool;
type FnDeviceRef = unsafe extern "C" fn(*mut EiDevice) -> *mut EiDevice;
type FnDeviceUnref = unsafe extern "C" fn(*mut EiDevice) -> *mut EiDevice;
type FnDeviceStartEmulating = unsafe extern "C" fn(*mut EiDevice, u32);
type FnDeviceStopEmulating = unsafe extern "C" fn(*mut EiDevice);
type FnNow = unsafe extern "C" fn(*mut Ei) -> u64;
type FnDeviceFrame = unsafe extern "C" fn(*mut EiDevice, u64);
type FnPointerMotionAbsolute = unsafe extern "C" fn(*mut EiDevice, f64, f64);
type FnButtonButton = unsafe extern "C" fn(*mut EiDevice, u32, bool);
type FnKeyboardKey = unsafe extern "C" fn(*mut EiDevice, u32, bool);
type FnScrollDiscrete = unsafe extern "C" fn(*mut EiDevice, i32, i32);

struct LibEi {
    _library: Library,
    new_sender: FnNewSender,
    unref_ei: FnUnrefEi,
    configure_name: FnConfigureName,
    setup_backend_socket: FnSetupBackendSocket,
    get_fd: FnGetFd,
    dispatch: FnDispatch,
    get_event: FnGetEvent,
    event_unref: FnEventUnref,
    event_get_type: FnEventGetType,
    event_get_seat: FnEventGetSeat,
    event_get_device: FnEventGetDevice,
    seat_bind_capabilities: FnSeatBindCapabilities,
    device_has_capability: FnDeviceHasCapability,
    device_ref: FnDeviceRef,
    device_unref: FnDeviceUnref,
    device_start_emulating: FnDeviceStartEmulating,
    device_stop_emulating: FnDeviceStopEmulating,
    now: FnNow,
    device_frame: FnDeviceFrame,
    pointer_motion_absolute: FnPointerMotionAbsolute,
    button_button: FnButtonButton,
    keyboard_key: FnKeyboardKey,
    scroll_discrete: FnScrollDiscrete,
}

unsafe fn load_symbol<T: Copy>(lib: &Library, name: &[u8]) -> Result<T> {
    let symbol: Symbol<T> = lib.get(name).map_err(|e| {
        anyhow!(
            "missing libei symbol {}: {e}",
            String::from_utf8_lossy(name)
        )
    })?;
    Ok(*symbol)
}

impl LibEi {
    fn load() -> Result<Self> {
        let library = if let Some(path) =
            std::env::var_os("GGSCANNER_LIBEI_PATH").filter(|v| !v.is_empty())
        {
            unsafe { Library::new(path) }
                .map_err(|e| anyhow!("failed to load libei from GGSCANNER_LIBEI_PATH: {e}"))?
        } else {
            unsafe { Library::new("libei.so.1") }
                .or_else(|_| unsafe { Library::new("libei.so") })
                .map_err(|e| {
                    anyhow!(
                        "failed to load libei (libei.so.1): {e}. Install libei to use the gamescope controller."
                    )
                })?
        };
        unsafe {
            Ok(Self {
                new_sender: load_symbol(&library, b"ei_new_sender\0")?,
                unref_ei: load_symbol(&library, b"ei_unref\0")?,
                configure_name: load_symbol(&library, b"ei_configure_name\0")?,
                setup_backend_socket: load_symbol(&library, b"ei_setup_backend_socket\0")?,
                get_fd: load_symbol(&library, b"ei_get_fd\0")?,
                dispatch: load_symbol(&library, b"ei_dispatch\0")?,
                get_event: load_symbol(&library, b"ei_get_event\0")?,
                event_unref: load_symbol(&library, b"ei_event_unref\0")?,
                event_get_type: load_symbol(&library, b"ei_event_get_type\0")?,
                event_get_seat: load_symbol(&library, b"ei_event_get_seat\0")?,
                event_get_device: load_symbol(&library, b"ei_event_get_device\0")?,
                seat_bind_capabilities: load_symbol(&library, b"ei_seat_bind_capabilities\0")?,
                device_has_capability: load_symbol(&library, b"ei_device_has_capability\0")?,
                device_ref: load_symbol(&library, b"ei_device_ref\0")?,
                device_unref: load_symbol(&library, b"ei_device_unref\0")?,
                device_start_emulating: load_symbol(&library, b"ei_device_start_emulating\0")?,
                device_stop_emulating: load_symbol(&library, b"ei_device_stop_emulating\0")?,
                now: load_symbol(&library, b"ei_now\0")?,
                device_frame: load_symbol(&library, b"ei_device_frame\0")?,
                pointer_motion_absolute: load_symbol(
                    &library,
                    b"ei_device_pointer_motion_absolute\0",
                )?,
                button_button: load_symbol(&library, b"ei_device_button_button\0")?,
                keyboard_key: load_symbol(&library, b"ei_device_keyboard_key\0")?,
                scroll_discrete: load_symbol(&library, b"ei_device_scroll_discrete\0")?,
                _library: library,
            })
        }
    }
}

pub struct GamescopeControl {
    display_no: u32,
    width: i32,
    height: i32,
    lib: Option<LibEi>,
    ei: *mut Ei,
    device: *mut EiDevice,
    device_seq: u32,
    fd: c_int,
    connected: bool,
    backend_error: Option<String>,
}

impl GamescopeControl {
    pub fn new(display_no: u32) -> Self {
        Self {
            display_no,
            width: 0,
            height: 0,
            lib: None,
            ei: std::ptr::null_mut(),
            device: std::ptr::null_mut(),
            device_seq: 0,
            fd: -1,
            connected: false,
            backend_error: None,
        }
    }

    fn ensure_backend(&mut self) -> Result<()> {
        if self.lib.is_some() && self.connected && !self.device.is_null() {
            return Ok(());
        }
        if let Some(error) = &self.backend_error {
            return Err(anyhow!(error.clone()));
        }
        if self.lib.is_some() || !self.ei.is_null() || !self.device.is_null() {
            self.shutdown();
        }
        match self.connect_eis() {
            Ok(()) => Ok(()),
            Err(e) => {
                let message = format!("{e:#}");
                self.backend_error = Some(message.clone());
                self.shutdown();
                Err(anyhow!(message))
            },
        }
    }

    pub fn prepare(&mut self) -> Result<()> {
        self.ensure_backend()
    }

    fn connect_eis(&mut self) -> Result<()> {
        let instance = gamescope::probe(self.display_no)?;
        self.width = instance.width;
        self.height = instance.height;
        let eis_path: PathBuf = instance.eis_socket_path.ok_or_else(|| {
            anyhow!(
                "gamescope display {} has no EIS socket (gamescope-{}-ei); \
                 gamescope was built without libei input support",
                self.display_no,
                self.display_no
            )
        })?;
        let path_cstr = CString::new(eis_path.as_os_str().to_string_lossy().as_bytes())
            .map_err(|_| anyhow!("EIS socket path contains a NUL byte"))?;
        let name = CString::new("GGScanner").expect("static name has no NUL");

        let lib = LibEi::load()?;
        let ei = unsafe { (lib.new_sender)(std::ptr::null_mut()) };
        if ei.is_null() {
            return Err(anyhow!("ei_new_sender failed"));
        }
        self.lib = Some(lib);
        self.ei = ei;

        let lib = self.lib.as_ref().expect("loaded above");
        unsafe {
            (lib.configure_name)(self.ei, name.as_ptr());
            let rc = (lib.setup_backend_socket)(self.ei, path_cstr.as_ptr());
            if rc < 0 {
                return Err(anyhow!(
                    "ei_setup_backend_socket({}) failed with error {}",
                    eis_path.display(),
                    rc
                ));
            }
            let fd = (lib.get_fd)(self.ei);
            if fd < 0 {
                return Err(anyhow!("ei_get_fd failed"));
            }
            self.fd = fd;
        }

        let mut attempts = 0;
        while !self.connected && attempts < 30 {
            attempts += 1;
            let n = self.poll_and_dispatch(100)?;
            if n < 0 {
                return Err(anyhow!("poll failed while connecting to gamescope EIS"));
            }
        }
        if !self.connected || self.device.is_null() {
            return Err(anyhow!(
                "timed out waiting for gamescope EIS device with keyboard and absolute pointer capabilities"
            ));
        }

        let lib = self.lib.as_ref().expect("loaded above");
        unsafe {
            self.device_seq = self.device_seq.wrapping_add(1).max(1);
            (lib.device_start_emulating)(self.device, self.device_seq);
            let now = (lib.now)(self.ei);
            (lib.device_frame)(self.device, now);
        }
        crate::log_info!(
            "输入后端: LibEI（gamescope EIS {}，{}x{}）",
            "Input backend: LibEI (gamescope EIS {}, {}x{})",
            eis_path.display(),
            self.width,
            self.height
        );
        Ok(())
    }

    fn poll_and_dispatch(&mut self, timeout_ms: c_int) -> Result<c_int> {
        if self.fd < 0 {
            return Ok(0);
        }
        let mut pfd = libc::pollfd {
            fd: self.fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let mut n = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
        while n < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
            n = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
        }
        if n < 0 {
            return Ok(n);
        }
        if n > 0 && (pfd.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL)) != 0 {
            self.dispatch_events();
            self.connected = false;
            return Ok(0);
        }
        if n > 0 && (pfd.revents & libc::POLLIN) != 0 {
            self.dispatch_events();
        }
        Ok(n)
    }

    fn dispatch_events(&mut self) {
        let Some(lib) = self.lib.take() else {
            return;
        };
        unsafe {
            (lib.dispatch)(self.ei);
            loop {
                let event = (lib.get_event)(self.ei);
                if event.is_null() {
                    break;
                }
                self.handle_event(&lib, event);
                (lib.event_unref)(event);
            }
        }
        self.lib = Some(lib);
    }

    unsafe fn handle_event(&mut self, lib: &LibEi, event: *mut EiEvent) {
        let event_type = (lib.event_get_type)(event);
        match event_type {
            EI_EVENT_CONNECT => {
                log::debug!("EI_EVENT_CONNECT");
            },
            EI_EVENT_SEAT_ADDED => {
                let seat = (lib.event_get_seat)(event);
                if !seat.is_null() {
                    let null = std::ptr::null::<c_void>();
                    (lib.seat_bind_capabilities)(
                        seat,
                        EI_DEVICE_CAP_POINTER,
                        EI_DEVICE_CAP_POINTER_ABSOLUTE,
                        EI_DEVICE_CAP_KEYBOARD,
                        EI_DEVICE_CAP_BUTTON,
                        EI_DEVICE_CAP_SCROLL,
                        null,
                    );
                }
            },
            EI_EVENT_DEVICE_REMOVED => {
                let dev = (lib.event_get_device)(event);
                if !self.device.is_null() && dev == self.device {
                    (lib.device_unref)(self.device);
                    self.device = std::ptr::null_mut();
                    self.connected = false;
                }
            },
            EI_EVENT_DEVICE_RESUMED => {
                let dev = (lib.event_get_device)(event);
                if !self.device.is_null() && dev == self.device {
                    self.connected = true;
                }
                log::debug!("EI_EVENT_DEVICE_RESUMED");
            },
            EI_EVENT_DEVICE_PAUSED => {
                log::debug!("EI_EVENT_DEVICE_PAUSED");
            },
            EI_EVENT_DISCONNECT => {
                if !self.device.is_null() {
                    (lib.device_unref)(self.device);
                    self.device = std::ptr::null_mut();
                }
                self.connected = false;
                log::warn!("gamescope EIS disconnected");
            },
            EI_EVENT_KEYBOARD_MODIFIERS => {},
            EI_EVENT_SYNC => {
                if !self.device.is_null() {
                    let now = (lib.now)(self.ei);
                    (lib.device_frame)(self.device, now);
                }
            },
            _ => {},
        }
        // DEVICE_ADDED is handled after the match so we can inspect capabilities.
        if event_type == EI_EVENT_DEVICE_ADDED {
            let dev = (lib.event_get_device)(event);
            if !dev.is_null()
                && (lib.device_has_capability)(dev, EI_DEVICE_CAP_KEYBOARD)
                && (lib.device_has_capability)(dev, EI_DEVICE_CAP_POINTER_ABSOLUTE)
            {
                if !self.device.is_null() {
                    (lib.device_unref)(self.device);
                }
                self.device = (lib.device_ref)(dev);
            }
        }
    }

    fn shutdown(&mut self) {
        if let Some(lib) = self.lib.as_ref() {
            unsafe {
                if !self.device.is_null() {
                    (lib.device_stop_emulating)(self.device);
                    (lib.device_unref)(self.device);
                }
                if !self.ei.is_null() {
                    (lib.unref_ei)(self.ei);
                }
            }
        }
        self.device = std::ptr::null_mut();
        self.ei = std::ptr::null_mut();
        self.device_seq = 0;
        self.fd = -1;
        self.connected = false;
        self.lib = None;
    }

    fn send(
        &mut self,
        required_caps: &[c_int],
        emit: impl FnOnce(&LibEi, *mut EiDevice),
    ) -> Result<()> {
        self.ensure_backend()?;
        while self.poll_and_dispatch(0)? > 0 {}
        if !self.connected || self.device.is_null() {
            return Err(anyhow!("gamescope EIS device removed or disconnected"));
        }
        let lib = self.lib.as_ref().expect("backend connected");
        for cap in required_caps {
            if !unsafe { (lib.device_has_capability)(self.device, *cap) } {
                return Err(anyhow!(
                    "gamescope EIS device lacks required capability {cap}"
                ));
            }
        }
        emit(lib, self.device);
        unsafe {
            let now = (lib.now)(self.ei);
            (lib.device_frame)(self.device, now);
        }
        Ok(())
    }

    fn pointer_move_absolute(&mut self, x: i32, y: i32) -> Result<()> {
        let (x, y) = self.clamp_point(x, y);
        self.send(&[EI_DEVICE_CAP_POINTER_ABSOLUTE], |lib, dev| unsafe {
            (lib.pointer_motion_absolute)(dev, x as f64, y as f64);
        })
    }

    fn pointer_button(&mut self, pressed: bool, button: u32) -> Result<()> {
        self.send(&[EI_DEVICE_CAP_BUTTON], |lib, dev| unsafe {
            (lib.button_button)(dev, button, pressed);
        })
    }

    fn clamp_point(&self, x: i32, y: i32) -> (i32, i32) {
        let max_x = (self.width - 1).max(0);
        let max_y = (self.height - 1).max(0);
        (x.clamp(0, max_x), y.clamp(0, max_y))
    }

    pub fn mouse_drag(&mut self, x0: i32, y0: i32, x1: i32, y1: i32) -> Result<()> {
        crate::system_control::gesture::drag(
            self,
            crate::system_control::gesture::DragTiming {
                steps: 12,
                move_settle_ms: 0,
                press_settle_ms: 0,
            },
            x0,
            y0,
            x1,
            y1,
        )
    }

    pub fn mouse_move_to(&mut self, x: i32, y: i32) -> Result<()> {
        self.pointer_move_absolute(x, y)
    }

    pub fn mouse_click(&mut self) -> Result<()> {
        self.pointer_button(true, BTN_LEFT)?;
        utils::sleep(20);
        self.pointer_button(false, BTN_LEFT)
    }

    pub fn mouse_click_at(&mut self, x: i32, y: i32) -> Result<()> {
        let (x, y) = self.clamp_point(x, y);
        self.send(
            &[EI_DEVICE_CAP_POINTER_ABSOLUTE, EI_DEVICE_CAP_BUTTON],
            |lib, dev| unsafe {
                (lib.pointer_motion_absolute)(dev, x as f64, y as f64);
                (lib.button_button)(dev, BTN_LEFT, true);
            },
        )?;
        utils::sleep(20);
        self.pointer_button(false, BTN_LEFT)
    }

    /// Scroll `amount` wheel detents; positive scrolls down (matching the
    /// shared controller contract).
    pub fn mouse_scroll(&mut self, amount: i32, _try_find: bool) -> Result<()> {
        if amount == 0 {
            return Ok(());
        }
        let value = amount.saturating_mul(120);
        self.send(&[EI_DEVICE_CAP_SCROLL], |lib, dev| unsafe {
            (lib.scroll_discrete)(dev, 0, value);
        })
    }

    pub fn mouse_scroll_wheel_delta(&mut self, delta: i32) -> Result<()> {
        let notches = if delta.unsigned_abs() >= 120 {
            delta / 120
        } else if delta == 0 {
            0
        } else {
            delta.signum()
        };
        if notches != 0 {
            self.mouse_scroll(-notches, false)?;
        }
        Ok(())
    }

    pub fn key_press(&mut self, key: Key) -> Result<()> {
        let (code, shift) = resolve_key(&key).map_err(|e| anyhow!("{e}"))?;
        if shift {
            self.send(&[EI_DEVICE_CAP_KEYBOARD], |lib, dev| unsafe {
                (lib.keyboard_key)(dev, KeyCode::KEY_LEFTSHIFT.0 as u32, true);
            })?;
        }
        let result = (|| -> Result<()> {
            self.send(&[EI_DEVICE_CAP_KEYBOARD], |lib, dev| unsafe {
                (lib.keyboard_key)(dev, code, true);
            })?;
            utils::sleep(10);
            self.send(&[EI_DEVICE_CAP_KEYBOARD], |lib, dev| unsafe {
                (lib.keyboard_key)(dev, code, false);
            })
        })();
        let release = if shift {
            self.send(&[EI_DEVICE_CAP_KEYBOARD], |lib, dev| unsafe {
                (lib.keyboard_key)(dev, KeyCode::KEY_LEFTSHIFT.0 as u32, false);
            })
        } else {
            Ok(())
        };
        result.and(release)
    }
}

impl Drop for GamescopeControl {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl crate::system_control::gesture::DragDriver for GamescopeControl {
    fn move_to(&mut self, x: i32, y: i32) -> Result<()> {
        self.mouse_move_to(x, y)
    }
    fn left_button(&mut self, pressed: bool) -> Result<()> {
        self.pointer_button(pressed, BTN_LEFT)
    }
}

fn ascii_to_evdev(c: char) -> Option<(KeyCode, bool)> {
    let letter = |lower: char| -> KeyCode {
        match lower {
            'a' => KeyCode::KEY_A,
            'b' => KeyCode::KEY_B,
            'c' => KeyCode::KEY_C,
            'd' => KeyCode::KEY_D,
            'e' => KeyCode::KEY_E,
            'f' => KeyCode::KEY_F,
            'g' => KeyCode::KEY_G,
            'h' => KeyCode::KEY_H,
            'i' => KeyCode::KEY_I,
            'j' => KeyCode::KEY_J,
            'k' => KeyCode::KEY_K,
            'l' => KeyCode::KEY_L,
            'm' => KeyCode::KEY_M,
            'n' => KeyCode::KEY_N,
            'o' => KeyCode::KEY_O,
            'p' => KeyCode::KEY_P,
            'q' => KeyCode::KEY_Q,
            'r' => KeyCode::KEY_R,
            's' => KeyCode::KEY_S,
            't' => KeyCode::KEY_T,
            'u' => KeyCode::KEY_U,
            'v' => KeyCode::KEY_V,
            'w' => KeyCode::KEY_W,
            'x' => KeyCode::KEY_X,
            'y' => KeyCode::KEY_Y,
            'z' => KeyCode::KEY_Z,
            _ => return KeyCode::KEY_RESERVED,
        }
    };
    let digit = |c: char| -> KeyCode {
        match c {
            '0' => KeyCode::KEY_0,
            '1' => KeyCode::KEY_1,
            '2' => KeyCode::KEY_2,
            '3' => KeyCode::KEY_3,
            '4' => KeyCode::KEY_4,
            '5' => KeyCode::KEY_5,
            '6' => KeyCode::KEY_6,
            '7' => KeyCode::KEY_7,
            '8' => KeyCode::KEY_8,
            '9' => KeyCode::KEY_9,
            _ => KeyCode::KEY_RESERVED,
        }
    };
    let pair = match c {
        'a'..='z' => (letter(c), false),
        'A'..='Z' => (letter(c.to_ascii_lowercase()), true),
        '0'..='9' => (digit(c), false),
        '\t' => (KeyCode::KEY_TAB, false),
        '\n' | '\r' => (KeyCode::KEY_ENTER, false),
        ' ' => (KeyCode::KEY_SPACE, false),
        '!' => (digit('1'), true),
        '"' => (KeyCode::KEY_APOSTROPHE, true),
        '#' => (digit('3'), true),
        '$' => (digit('4'), true),
        '%' => (digit('5'), true),
        '&' => (digit('7'), true),
        '\'' => (KeyCode::KEY_APOSTROPHE, false),
        '(' => (digit('9'), true),
        ')' => (digit('0'), true),
        '*' => (digit('8'), true),
        '+' => (KeyCode::KEY_EQUAL, true),
        ',' => (KeyCode::KEY_COMMA, false),
        '-' => (KeyCode::KEY_MINUS, false),
        '.' => (KeyCode::KEY_DOT, false),
        '/' => (KeyCode::KEY_SLASH, false),
        ':' => (KeyCode::KEY_SEMICOLON, true),
        ';' => (KeyCode::KEY_SEMICOLON, false),
        '<' => (KeyCode::KEY_COMMA, true),
        '=' => (KeyCode::KEY_EQUAL, false),
        '>' => (KeyCode::KEY_DOT, true),
        '?' => (KeyCode::KEY_SLASH, true),
        '@' => (digit('2'), true),
        '[' => (KeyCode::KEY_LEFTBRACE, false),
        '\\' => (KeyCode::KEY_BACKSLASH, false),
        ']' => (KeyCode::KEY_RIGHTBRACE, false),
        '^' => (digit('6'), true),
        '_' => (KeyCode::KEY_MINUS, true),
        '`' => (KeyCode::KEY_GRAVE, false),
        '{' => (KeyCode::KEY_LEFTBRACE, true),
        '|' => (KeyCode::KEY_BACKSLASH, true),
        '}' => (KeyCode::KEY_RIGHTBRACE, true),
        '~' => (KeyCode::KEY_GRAVE, true),
        _ => return None,
    };
    if pair.0 == KeyCode::KEY_RESERVED {
        return None;
    }
    Some(pair)
}

fn named_key(key: &Key) -> Option<KeyCode> {
    Some(match key {
        Key::Return => KeyCode::KEY_ENTER,
        Key::Escape => KeyCode::KEY_ESC,
        Key::Tab => KeyCode::KEY_TAB,
        Key::Space => KeyCode::KEY_SPACE,
        Key::Backspace => KeyCode::KEY_BACKSPACE,
        Key::Delete => KeyCode::KEY_DELETE,
        Key::Home => KeyCode::KEY_HOME,
        Key::End => KeyCode::KEY_END,
        Key::PageUp => KeyCode::KEY_PAGEUP,
        Key::PageDown => KeyCode::KEY_PAGEDOWN,
        Key::LeftArrow => KeyCode::KEY_LEFT,
        Key::UpArrow => KeyCode::KEY_UP,
        Key::RightArrow => KeyCode::KEY_RIGHT,
        Key::DownArrow => KeyCode::KEY_DOWN,
        Key::Shift => KeyCode::KEY_LEFTSHIFT,
        Key::Control => KeyCode::KEY_LEFTCTRL,
        Key::Alt | Key::Option => KeyCode::KEY_LEFTALT,
        Key::Meta => KeyCode::KEY_LEFTMETA,
        Key::CapsLock => KeyCode::KEY_CAPSLOCK,
        Key::F1 => KeyCode::KEY_F1,
        Key::F2 => KeyCode::KEY_F2,
        Key::F3 => KeyCode::KEY_F3,
        Key::F4 => KeyCode::KEY_F4,
        Key::F5 => KeyCode::KEY_F5,
        Key::F6 => KeyCode::KEY_F6,
        Key::F7 => KeyCode::KEY_F7,
        Key::F8 => KeyCode::KEY_F8,
        Key::F9 => KeyCode::KEY_F9,
        Key::F10 => KeyCode::KEY_F10,
        Key::F11 => KeyCode::KEY_F11,
        Key::F12 => KeyCode::KEY_F12,
        _ => return None,
    })
}

fn resolve_key(key: &Key) -> Result<(u32, bool), String> {
    if let Key::Layout(c) = key {
        let (code, shift) =
            ascii_to_evdev(*c).ok_or_else(|| format!("cannot type character {c:?} on Linux"))?;
        return Ok((code.0 as u32, shift));
    }
    let code = named_key(key).ok_or_else(|| format!("unsupported key {key:?} on Linux"))?;
    Ok((code.0 as u32, false))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_keys_map_to_evdev_with_shift() {
        assert_eq!(
            resolve_key(&Key::Layout('b')).unwrap(),
            (KeyCode::KEY_B.0 as u32, false)
        );
        assert_eq!(
            resolve_key(&Key::Layout('B')).unwrap(),
            (KeyCode::KEY_B.0 as u32, true)
        );
        assert_eq!(
            resolve_key(&Key::Layout('!')).unwrap(),
            (KeyCode::KEY_1.0 as u32, true)
        );
        assert_eq!(
            resolve_key(&Key::Escape).unwrap(),
            (KeyCode::KEY_ESC.0 as u32, false)
        );
        assert!(resolve_key(&Key::Layout('中')).is_err());
    }
}
