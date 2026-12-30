//! Narrow Apple framework FFI declarations and RAII CoreFoundation / Objective-C
//! wrappers for [`super::macos`] (`#[cfg(target_os = "macos")]`).

use std::ffi::{c_char, c_int, c_void, CStr};
use std::ptr::null;
use std::time::Duration;

pub(super) type CfTypeRef = *const c_void;
pub(super) type CfMutRef = *mut c_void;
pub(super) type CfIndex = isize;
pub(super) type ObjcId = *mut c_void;
pub(super) type ObjcSel = *const c_void;

#[cfg(target_arch = "aarch64")]
pub(super) type ObjcBool = bool;
#[cfg(not(target_arch = "aarch64"))]
pub(super) type ObjcBool = i8;

#[cfg(target_arch = "aarch64")]
pub(super) const fn objc_bool(v: bool) -> ObjcBool {
    v
}
#[cfg(not(target_arch = "aarch64"))]
pub(super) const fn objc_bool(v: bool) -> ObjcBool {
    if v { 1 } else { 0 }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct CgPoint {
    pub x: f64,
    pub y: f64,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct CgSize {
    pub width: f64,
    pub height: f64,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct CgRect {
    pub origin: CgPoint,
    pub size: CgSize,
}

// CoreGraphics / IOLLEvent constants verified against macOS SDK headers.
pub(super) const CG_EV_LEFT_MOUSE_DOWN: u32 = 1;
pub(super) const CG_EV_LEFT_MOUSE_UP: u32 = 2;
pub(super) const CG_EV_RIGHT_MOUSE_DOWN: u32 = 3;
pub(super) const CG_EV_RIGHT_MOUSE_UP: u32 = 4;
pub(super) const CG_EV_MOUSE_MOVED: u32 = 5;
pub(super) const CG_EV_LEFT_MOUSE_DRAGGED: u32 = 6;
pub(super) const CG_EV_RIGHT_MOUSE_DRAGGED: u32 = 7;
pub(super) const CG_EV_KEY_DOWN: u32 = 10;
pub(super) const CG_EV_FLAGS_CHANGED: u32 = 12;
pub(super) const CG_EV_SCROLL_WHEEL: u32 = 22;
pub(super) const CG_EV_OTHER_MOUSE_DOWN: u32 = 25;
pub(super) const CG_EV_OTHER_MOUSE_UP: u32 = 26;
pub(super) const CG_EV_OTHER_MOUSE_DRAGGED: u32 = 27;
pub(super) const CG_EV_TAP_DISABLED_BY_TIMEOUT: u32 = 0xFFFF_FFFE;
pub(super) const CG_EV_TAP_DISABLED_BY_USER_INPUT: u32 = 0xFFFF_FFFF;

pub(super) const CG_BTN_LEFT: u32 = 0;
pub(super) const CG_BTN_RIGHT: u32 = 1;
pub(super) const CG_BTN_CENTER: u32 = 2;

pub(super) const CG_FLAG_SHIFT: u64 = 0x0002_0000;
pub(super) const CG_FLAG_CONTROL: u64 = 0x0004_0000;
pub(super) const CG_FLAG_ALTERNATE: u64 = 0x0008_0000;
pub(super) const CG_FLAG_COMMAND: u64 = 0x0010_0000;

pub(super) const CG_FIELD_MOUSE_CLICK_STATE: u32 = 1;
pub(super) const CG_FIELD_KEYBOARD_KEYCODE: u32 = 9;
pub(super) const CG_FIELD_SOURCE_USER_DATA: u32 = 42;

pub(super) const CG_HID_EVENT_TAP: u32 = 0;
pub(super) const CG_SESSION_EVENT_TAP: u32 = 1;
pub(super) const CG_HEAD_INSERT_EVENT_TAP: u32 = 0;
pub(super) const CG_SOURCE_STATE_PRIVATE: i32 = -1;
pub(super) const CG_SCROLL_UNIT_PIXEL: u32 = 0;

pub(super) const CG_WIN_ON_SCREEN_ONLY: u32 = 1 << 0;
pub(super) const CG_WIN_EXCLUDE_DESKTOP: u32 = 1 << 4;

pub(super) const CG_ALPHA_PREMULTIPLIED_LAST: u32 = 1;
pub(super) const CG_BYTE_ORDER_32_BIG: u32 = 4 << 12;

pub(super) const CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
pub(super) const CF_NUMBER_SINT64: CfIndex = 4;
pub(super) const CF_NUMBER_FLOAT64: CfIndex = 6;
pub(super) const AX_VALUE_CG_POINT: u32 = 1;
pub(super) const AX_VALUE_CG_SIZE: u32 = 2;
pub(super) const AX_ERROR_SUCCESS: i32 = 0;
pub(super) const AX_ERROR_ATTRIBUTE_UNSUPPORTED: i32 = -25205;
pub(super) const AX_ERROR_NO_VALUE: i32 = -25212;
pub(super) const AX_MESSAGING_TIMEOUT_SECS: f32 = 1.5;
pub(super) const AX_SENSITIVITY_BUDGET: Duration = Duration::from_secs(3);

pub(super) const BLOCK_HAS_COPY_DISPOSE: c_int = 1 << 25;
pub(super) const MAX_DISPLAYS: usize = 32;
pub(super) const MAX_WINDOWS: usize = 256;
pub(super) const MAX_UTF16_CHUNK: usize = 20;
pub(super) const MAX_CF_STRING_BYTES: usize = 4096;

pub(super) type CgEventTapCallback =
    unsafe extern "C" fn(CfMutRef, u32, CfMutRef, *mut c_void) -> CfMutRef;

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    pub(super) fn CFRetain(cf: CfTypeRef) -> CfTypeRef;
    pub(super) fn CFRelease(cf: CfTypeRef);
    pub(super) fn CFGetTypeID(cf: CfTypeRef) -> usize;
    pub(super) fn CFStringGetTypeID() -> usize;
    pub(super) fn CFBooleanGetTypeID() -> usize;
    pub(super) fn CFNumberGetTypeID() -> usize;
    pub(super) fn CFArrayGetTypeID() -> usize;
    pub(super) fn CFStringCreateWithBytes(
        alloc: CfTypeRef,
        bytes: *const u8,
        num_bytes: CfIndex,
        encoding: u32,
        is_external: u8,
    ) -> CfTypeRef;
    pub(super) fn CFStringGetLength(s: CfTypeRef) -> CfIndex;
    pub(super) fn CFStringGetCString(
        s: CfTypeRef,
        buf: *mut c_char,
        buf_size: CfIndex,
        encoding: u32,
    ) -> u8;
    pub(super) fn CFBooleanGetValue(b: CfTypeRef) -> u8;
    pub(super) fn CFNumberGetValue(num: CfTypeRef, the_type: CfIndex, value_ptr: *mut c_void)
        -> u8;
    pub(super) fn CFArrayGetCount(arr: CfTypeRef) -> CfIndex;
    pub(super) fn CFArrayGetValueAtIndex(arr: CfTypeRef, idx: CfIndex) -> CfTypeRef;
    pub(super) fn CFDictionaryGetValue(dict: CfTypeRef, key: CfTypeRef) -> CfTypeRef;
    pub(super) fn CFMachPortCreateRunLoopSource(
        alloc: CfTypeRef,
        port: CfMutRef,
        order: CfIndex,
    ) -> CfMutRef;
    pub(super) fn CFMachPortInvalidate(port: CfMutRef);
    pub(super) fn CFRunLoopGetCurrent() -> CfMutRef;
    pub(super) fn CFRunLoopAddSource(rl: CfMutRef, source: CfMutRef, mode: CfTypeRef);
    pub(super) fn CFRunLoopRemoveSource(rl: CfMutRef, source: CfMutRef, mode: CfTypeRef);
    pub(super) fn CFRunLoopRunInMode(
        mode: CfTypeRef,
        seconds: f64,
        return_after_handled: u8,
    ) -> i32;
    #[link_name = "kCFRunLoopDefaultMode"]
    pub(super) static K_CF_RUN_LOOP_DEFAULT_MODE: CfTypeRef;
    #[link_name = "kCFRunLoopCommonModes"]
    pub(super) static K_CF_RUN_LOOP_COMMON_MODES: CfTypeRef;
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    pub(super) fn CGPreflightScreenCaptureAccess() -> bool;
    pub(super) fn CGPreflightListenEventAccess() -> bool;
    pub(super) fn CGMainDisplayID() -> u32;
    pub(super) fn CGGetActiveDisplayList(
        max_displays: u32,
        active: *mut u32,
        count: *mut u32,
    ) -> i32;
    pub(super) fn CGDisplayBounds(display: u32) -> CgRect;
    pub(super) fn CGDisplayPixelsWide(display: u32) -> usize;
    pub(super) fn CGDisplayPixelsHigh(display: u32) -> usize;
    pub(super) fn CGDisplayCopyDisplayMode(display: u32) -> CfTypeRef;
    pub(super) fn CGDisplayModeGetPixelWidth(mode: CfTypeRef) -> usize;
    pub(super) fn CGDisplayModeGetPixelHeight(mode: CfTypeRef) -> usize;
    pub(super) fn CGWindowListCopyWindowInfo(option: u32, relative_to: u32) -> CfTypeRef;
    pub(super) fn CGRectMakeWithDictionaryRepresentation(
        dict: CfTypeRef,
        rect: *mut CgRect,
    ) -> bool;
    pub(super) fn CGEventSourceCreate(state_id: i32) -> CfMutRef;
    pub(super) fn CGEventSourceSetUserData(source: CfMutRef, user_data: i64);
    pub(super) fn CGEventCreate(source: CfMutRef) -> CfMutRef;
    pub(super) fn CGEventCreateMouseEvent(
        source: CfMutRef,
        mouse_type: u32,
        pos: CgPoint,
        button: u32,
    ) -> CfMutRef;
    pub(super) fn CGEventCreateKeyboardEvent(
        source: CfMutRef,
        keycode: u16,
        key_down: bool,
    ) -> CfMutRef;
    pub(super) fn CGEventCreateScrollWheelEvent2(
        source: CfMutRef,
        units: u32,
        wheel_count: u32,
        wheel1: i32,
        wheel2: i32,
        wheel3: i32,
    ) -> CfMutRef;
    pub(super) fn CGEventKeyboardSetUnicodeString(
        event: CfMutRef,
        len: usize,
        chars: *const u16,
    );
    pub(super) fn CGEventSetIntegerValueField(event: CfMutRef, field: u32, value: i64);
    pub(super) fn CGEventGetIntegerValueField(event: CfMutRef, field: u32) -> i64;
    pub(super) fn CGEventSetFlags(event: CfMutRef, flags: u64);
    pub(super) fn CGEventGetFlags(event: CfMutRef) -> u64;
    pub(super) fn CGEventGetLocation(event: CfMutRef) -> CgPoint;
    pub(super) fn CGEventPost(tap: u32, event: CfMutRef);
    pub(super) fn CGEventTapCreate(
        tap: u32,
        place: u32,
        options: u32,
        events_of_interest: u64,
        callback: CgEventTapCallback,
        user_info: *mut c_void,
    ) -> CfMutRef;
    pub(super) fn CGEventTapEnable(tap: CfMutRef, enable: bool);
    pub(super) fn CGEventTapIsEnabled(tap: CfMutRef) -> bool;
    pub(super) fn CGImageGetWidth(image: CfTypeRef) -> usize;
    pub(super) fn CGImageGetHeight(image: CfTypeRef) -> usize;
    pub(super) fn CGColorSpaceCreateDeviceRGB() -> CfTypeRef;
    pub(super) fn CGBitmapContextCreate(
        data: *mut c_void,
        width: usize,
        height: usize,
        bits_per_component: usize,
        bytes_per_row: usize,
        space: CfTypeRef,
        bitmap_info: u32,
    ) -> CfMutRef;
    pub(super) fn CGContextDrawImage(ctx: CfMutRef, rect: CgRect, image: CfTypeRef);
    #[link_name = "kCGWindowNumber"]
    pub(super) static K_CG_WINDOW_NUMBER: CfTypeRef;
    #[link_name = "kCGWindowLayer"]
    pub(super) static K_CG_WINDOW_LAYER: CfTypeRef;
    #[link_name = "kCGWindowBounds"]
    pub(super) static K_CG_WINDOW_BOUNDS: CfTypeRef;
    #[link_name = "kCGWindowOwnerPID"]
    pub(super) static K_CG_WINDOW_OWNER_PID: CfTypeRef;
    #[link_name = "kCGWindowOwnerName"]
    pub(super) static K_CG_WINDOW_OWNER_NAME: CfTypeRef;
    #[link_name = "kCGWindowName"]
    pub(super) static K_CG_WINDOW_NAME: CfTypeRef;
    #[link_name = "kCGWindowAlpha"]
    pub(super) static K_CG_WINDOW_ALPHA: CfTypeRef;
}

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    pub(super) fn AXIsProcessTrusted() -> u8;
    pub(super) fn AXUIElementCreateSystemWide() -> CfTypeRef;
    pub(super) fn AXUIElementCreateApplication(pid: i32) -> CfTypeRef;
    pub(super) fn AXUIElementGetPid(element: CfTypeRef, pid: *mut i32) -> i32;
    pub(super) fn AXUIElementSetMessagingTimeout(element: CfTypeRef, timeout_secs: f32) -> i32;
    pub(super) fn AXUIElementCopyAttributeValue(
        element: CfTypeRef,
        attribute: CfTypeRef,
        value: *mut CfTypeRef,
    ) -> i32;
    pub(super) fn AXUIElementCopyElementAtPosition(
        application: CfTypeRef,
        x: f32,
        y: f32,
        element: *mut CfTypeRef,
    ) -> i32;
    pub(super) fn AXUIElementPerformAction(element: CfTypeRef, action: CfTypeRef) -> i32;
    pub(super) fn AXValueGetTypeID() -> usize;
    pub(super) fn AXValueGetValue(
        value: CfTypeRef,
        the_type: u32,
        value_ptr: *mut c_void,
    ) -> u8;
}

#[link(name = "AppKit", kind = "framework")]
extern "C" {}
#[link(name = "Foundation", kind = "framework")]
extern "C" {}
#[link(name = "objc")]
extern "C" {
    pub(super) fn objc_getClass(name: *const c_char) -> ObjcId;
    pub(super) fn sel_registerName(name: *const c_char) -> ObjcSel;
    pub(super) fn objc_msgSend();
    pub(super) fn objc_autoreleasePoolPush() -> *mut c_void;
    pub(super) fn objc_autoreleasePoolPop(pool: *mut c_void);
    #[link_name = "_NSConcreteStackBlock"]
    pub(super) static NS_CONCRETE_STACK_BLOCK: *const c_void;
    #[link_name = "_Block_copy"]
    pub(super) fn block_copy(block: *const c_void) -> *mut c_void;
    #[link_name = "_Block_release"]
    pub(super) fn block_release(block: *const c_void);
}

/// RAII owner of a retained CoreFoundation / Objective-C reference.
pub(super) struct OwnedCf(CfTypeRef);

impl OwnedCf {
    /// Wraps an already-retained (`+1`) non-null reference.
    pub(super) fn from_owned(ptr: CfTypeRef) -> Option<Self> {
        (!ptr.is_null()).then_some(Self(ptr))
    }

    /// Retains a borrowed (`+0`) non-null reference.
    pub(super) fn from_borrowed(ptr: CfTypeRef) -> Option<Self> {
        if ptr.is_null() {
            return None;
        }
        // SAFETY: `ptr` is non-null and points to a live CF/ObjC object.
        Some(Self(unsafe { CFRetain(ptr) }))
    }

    pub(super) fn as_ptr(&self) -> CfTypeRef {
        self.0
    }

    pub(super) fn as_mut(&self) -> CfMutRef {
        self.0.cast_mut()
    }
}

impl Drop for OwnedCf {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `OwnedCf` holds a balanced `+1` retain count.
            unsafe { CFRelease(self.0) };
        }
    }
}

/// Thread-transfer wrapper for immutable retained `SCShareableContent` / `CGImageRef`
/// returned from a ScreenCaptureKit completion handler queue.
pub(super) struct SendOwnedCf(pub(super) OwnedCf);
// SAFETY: Used solely to transfer immutable `+1` retained `CGImageRef` and
// `SCShareableContent` snapshots once from the SCKit completion callback to the
// waiting worker thread; `CFRetain`/`CFRelease` are atomic on macOS.
unsafe impl Send for SendOwnedCf {}

pub(super) struct AutoreleasePool(*mut c_void);

impl AutoreleasePool {
    pub(super) fn push() -> Self {
        // SAFETY: Paired strictly with `objc_autoreleasePoolPop` on the same thread in `Drop`.
        Self(unsafe { objc_autoreleasePoolPush() })
    }
}

impl Drop for AutoreleasePool {
    fn drop(&mut self) {
        // SAFETY: Pops the pool pushed by `AutoreleasePool::push` on this thread.
        unsafe { objc_autoreleasePoolPop(self.0) };
    }
}

pub(super) fn sel(name: &CStr) -> ObjcSel {
    // SAFETY: `name` is a valid NUL-terminated C string literal.
    unsafe { sel_registerName(name.as_ptr()) }
}

pub(super) fn cls(name: &CStr) -> ObjcId {
    // SAFETY: `name` is a valid NUL-terminated C string literal.
    unsafe { objc_getClass(name.as_ptr()) }
}

pub(super) fn msg_send_ptr() -> *const () {
    objc_msgSend as *const ()
}

pub(super) fn cf_string(s: &str) -> Option<OwnedCf> {
    let len = CfIndex::try_from(s.len()).ok()?;
    // SAFETY: `s.as_ptr()` is valid for `len` UTF-8 bytes; returns `+1` CFStringRef or null.
    let ptr = unsafe {
        CFStringCreateWithBytes(null(), s.as_ptr(), len, CF_STRING_ENCODING_UTF8, 0)
    };
    OwnedCf::from_owned(ptr)
}

pub(super) fn cf_to_string(ptr: CfTypeRef) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: `ptr` is non-null; verify its CFTypeID before calling CFString APIs.
    unsafe {
        if CFGetTypeID(ptr) != CFStringGetTypeID() {
            return None;
        }
        let utf16_len = CFStringGetLength(ptr).max(0) as usize;
        let cap = utf16_len.saturating_mul(4).saturating_add(1).min(MAX_CF_STRING_BYTES);
        let mut buf = vec![0u8; cap];
        if CFStringGetCString(
            ptr,
            buf.as_mut_ptr().cast::<c_char>(),
            cap as CfIndex,
            CF_STRING_ENCODING_UTF8,
        ) == 0
        {
            return None;
        }
        let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        Some(String::from_utf8_lossy(&buf[..end]).into_owned())
    }
}

pub(super) fn cf_to_i64(ptr: CfTypeRef) -> Option<i64> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: Verify CFNumber type ID before extracting `i64`.
    unsafe {
        if CFGetTypeID(ptr) != CFNumberGetTypeID() {
            return None;
        }
        let mut out: i64 = 0;
        if CFNumberGetValue(ptr, CF_NUMBER_SINT64, (&raw mut out).cast::<c_void>()) != 0 {
            Some(out)
        } else {
            None
        }
    }
}

pub(super) fn cf_to_f64(ptr: CfTypeRef) -> Option<f64> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: Verify CFNumber type ID before extracting `f64`.
    unsafe {
        if CFGetTypeID(ptr) != CFNumberGetTypeID() {
            return None;
        }
        let mut out: f64 = 0.0;
        (CFNumberGetValue(ptr, CF_NUMBER_FLOAT64, (&raw mut out).cast::<c_void>()) != 0)
            .then_some(out)
    }
}

pub(super) fn cf_to_bool(ptr: CfTypeRef) -> Option<bool> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: Verify CFBoolean type ID before reading value.
    unsafe {
        if CFGetTypeID(ptr) == CFBooleanGetTypeID() {
            return Some(CFBooleanGetValue(ptr) != 0);
        }
    }
    cf_to_i64(ptr).map(|v| v != 0)
}

pub(super) fn ns_string_to_rust(obj: ObjcId) -> Option<String> {
    cf_to_string(obj.cast_const())
}
