//! Bindings and safe wrappers for the Hachimi Plugin API v3.

use std::ffi::{c_char, c_void, CStr, CString};
use std::path::PathBuf;
use once_cell::sync::OnceCell;

#[repr(i32)]
#[derive(Debug, Clone, Copy, Eq, PartialEq, Hash)]
pub enum InitResult {
    Error = 0,
    Ok = 1,
}

#[repr(C)]
pub struct Il2CppImage {
    _private: [u8; 0],
}

#[repr(C)]
pub struct Il2CppClass {
    _private: [u8; 0],
}

#[repr(C)]
pub struct Il2CppObject {
    _private: [u8; 0],
}

#[repr(C)]
pub struct Il2CppString {
    _private: [u8; 0],
}

#[repr(C)]
pub struct Il2CppArray {
    _private: [u8; 0],
}

#[repr(C)]
pub struct Il2CppThread {
    _private: [u8; 0],
}

#[repr(C)]
pub struct MethodInfo {
    _private: [u8; 0],
}

#[repr(C)]
pub struct FieldInfo {
    _private: [u8; 0],
}

pub type HachimiGetApiFn = extern "C" fn(name: *const c_char) -> *mut c_void;
pub type GuiMenuCallback = extern "C" fn(userdata: *mut c_void);
pub type GuiMenuSectionCallback = extern "C" fn(ui: *mut c_void, userdata: *mut c_void);
pub type GuiWindowCallback = extern "C" fn(ui: *mut c_void, userdata: *mut c_void);
pub type GuiUiCallback = extern "C" fn(ui: *mut c_void, userdata: *mut c_void);
pub type GameInitializedCallback = unsafe extern "C" fn(userdata: *mut c_void);

#[derive(Clone, Copy)]
pub struct Api {
    pub hachimi_instance: unsafe extern "C" fn() -> *const c_void,
    pub hachimi_get_interceptor: unsafe extern "C" fn(this: *const c_void) -> *const c_void,
    pub interceptor_hook: unsafe extern "C" fn(
        this: *const c_void,
        orig_addr: *mut c_void,
        hook_addr: *mut c_void,
    ) -> *mut c_void,
    pub interceptor_unhook: unsafe extern "C" fn(
        this: *const c_void,
        hook_addr: *mut c_void,
    ) -> *mut c_void,

    pub hachimi_get_base_dir: unsafe extern "C" fn() -> *const c_char,
    pub hachimi_get_data_path: unsafe extern "C" fn() -> *const c_char,
    pub hachimi_register_on_game_initialized: Option<
        unsafe extern "C" fn(
            callback: Option<GameInitializedCallback>,
            userdata: *mut c_void,
        ) -> bool,
    >,

    pub log: unsafe extern "C" fn(level: i32, target: *const c_char, message: *const c_char),

    pub il2cpp_resolve_symbol: unsafe extern "C" fn(name: *const c_char) -> *mut c_void,
    pub il2cpp_get_assembly_image:
        unsafe extern "C" fn(assembly_name: *const c_char) -> *const Il2CppImage,
    pub il2cpp_get_class: unsafe extern "C" fn(
        image: *const Il2CppImage,
        namespace: *const c_char,
        class_name: *const c_char,
    ) -> *mut Il2CppClass,
    pub il2cpp_get_method: Option<
        unsafe extern "C" fn(
            class: *mut Il2CppClass,
            name: *const c_char,
            args_count: i32,
        ) -> *const MethodInfo,
    >,
    pub il2cpp_get_method_addr: unsafe extern "C" fn(
        class: *mut Il2CppClass,
        name: *const c_char,
        args_count: i32,
    ) -> *mut c_void,
    pub il2cpp_get_main_thread: Option<unsafe extern "C" fn() -> *mut Il2CppThread>,
    pub il2cpp_schedule_on_thread: Option<
        unsafe extern "C" fn(thread: *mut Il2CppThread, callback: unsafe extern "C" fn()),
    >,
    pub il2cpp_object_new: unsafe extern "C" fn(klass: *const Il2CppClass) -> *mut Il2CppObject,
    pub il2cpp_unbox: Option<unsafe extern "C" fn(obj: *mut Il2CppObject) -> *mut c_void>,
    pub il2cpp_runtime_object_init: unsafe extern "C" fn(object: *mut Il2CppObject),
    pub il2cpp_string_new: unsafe extern "C" fn(text: *const c_char) -> *mut Il2CppString,
    pub il2cpp_string_chars: unsafe extern "C" fn(s: *mut Il2CppString) -> *mut u16,
    pub il2cpp_string_length: unsafe extern "C" fn(s: *mut Il2CppString) -> i32,
    pub il2cpp_create_array:
        unsafe extern "C" fn(element_type: *mut Il2CppClass, length: usize) -> *mut Il2CppArray,

    pub gui_register_menu_item: Option<
        unsafe extern "C" fn(
            label: *const c_char,
            callback: Option<GuiMenuCallback>,
            userdata: *mut c_void,
        ) -> bool,
    >,
    pub gui_register_menu_section: Option<
        unsafe extern "C" fn(
            callback: Option<GuiMenuSectionCallback>,
            userdata: *mut c_void,
        ) -> bool,
    >,
    pub gui_show_notification: Option<unsafe extern "C" fn(message: *const c_char) -> bool>,
    pub gui_new_window_id: Option<unsafe extern "C" fn() -> i32>,
    pub gui_show_window: Option<
        unsafe extern "C" fn(
            id: i32,
            title: *const c_char,
            contents_callback: Option<GuiWindowCallback>,
            bottom_callback: Option<GuiWindowCallback>,
            userdata: *mut c_void,
        ) -> bool,
    >,
    pub gui_close_window: Option<unsafe extern "C" fn(id: i32)>,
    pub gui_ui_heading: Option<unsafe extern "C" fn(ui: *mut c_void, text: *const c_char) -> bool>,
    pub gui_ui_label: Option<unsafe extern "C" fn(ui: *mut c_void, text: *const c_char) -> bool>,
    pub gui_ui_small: Option<unsafe extern "C" fn(ui: *mut c_void, text: *const c_char) -> bool>,
    pub gui_ui_separator: Option<unsafe extern "C" fn(ui: *mut c_void) -> bool>,
    pub gui_ui_button: Option<unsafe extern "C" fn(ui: *mut c_void, text: *const c_char) -> bool>,
    pub gui_ui_small_button:
        Option<unsafe extern "C" fn(ui: *mut c_void, text: *const c_char) -> bool>,
    pub gui_ui_checkbox: Option<
        unsafe extern "C" fn(ui: *mut c_void, text: *const c_char, value: *mut bool) -> bool,
    >,
    pub gui_ui_text_edit_singleline: Option<
        unsafe extern "C" fn(ui: *mut c_void, buffer: *mut c_char, buffer_len: usize) -> bool,
    >,
    pub gui_ui_horizontal: Option<
        unsafe extern "C" fn(
            ui: *mut c_void,
            callback: Option<GuiUiCallback>,
            userdata: *mut c_void,
        ) -> bool,
    >,
    pub gui_ui_colored_label: Option<
        unsafe extern "C" fn(
            ui: *mut c_void,
            r: u8,
            g: u8,
            b: u8,
            a: u8,
            text: *const c_char,
        ) -> bool,
    >,
}

static API: OnceCell<Api> = OnceCell::new();

unsafe fn resolve_required<T>(get_api: HachimiGetApiFn, name: &CStr) -> Result<T, &'static str> {
    let ptr = get_api(name.as_ptr());
    if ptr.is_null() {
        return Err("missing required Hachimi API symbol");
    }
    Ok(std::mem::transmute_copy::<*mut c_void, T>(&ptr))
}

unsafe fn resolve_optional<T>(get_api: HachimiGetApiFn, name: &CStr) -> Option<T> {
    let ptr = get_api(name.as_ptr());
    if ptr.is_null() {
        None
    } else {
        Some(std::mem::transmute_copy::<*mut c_void, T>(&ptr))
    }
}

/// Initializes the global Hachimi API table from `hachimi_get_api`.
pub fn init(get_api: HachimiGetApiFn) -> Result<(), &'static str> {
    if API.get().is_some() {
        return Ok(());
    }

    let api = unsafe {
        Api {
            hachimi_instance: resolve_required(get_api, c"hachimi_instance")?,
            hachimi_get_interceptor: resolve_required(get_api, c"hachimi_get_interceptor")?,
            interceptor_hook: resolve_required(get_api, c"interceptor_hook")?,
            interceptor_unhook: resolve_required(get_api, c"interceptor_unhook")?,
            hachimi_get_base_dir: resolve_required(get_api, c"hachimi_get_base_dir")?,
            hachimi_get_data_path: resolve_required(get_api, c"hachimi_get_data_path")?,
            hachimi_register_on_game_initialized: resolve_optional(
                get_api,
                c"hachimi_register_on_game_initialized",
            ),
            log: resolve_required(get_api, c"log")?,
            il2cpp_resolve_symbol: resolve_required(get_api, c"il2cpp_resolve_symbol")?,
            il2cpp_get_assembly_image: resolve_required(get_api, c"il2cpp_get_assembly_image")?,
            il2cpp_get_class: resolve_required(get_api, c"il2cpp_get_class")?,
            il2cpp_get_method: resolve_optional(get_api, c"il2cpp_get_method"),
            il2cpp_get_method_addr: resolve_required(get_api, c"il2cpp_get_method_addr")?,
            il2cpp_get_main_thread: resolve_optional(get_api, c"il2cpp_get_main_thread"),
            il2cpp_schedule_on_thread: resolve_optional(get_api, c"il2cpp_schedule_on_thread"),
            il2cpp_object_new: resolve_required(get_api, c"il2cpp_object_new")?,
            il2cpp_unbox: resolve_optional(get_api, c"il2cpp_unbox"),
            il2cpp_runtime_object_init: resolve_required(get_api, c"il2cpp_runtime_object_init")?,
            il2cpp_string_new: resolve_required(get_api, c"il2cpp_string_new")?,
            il2cpp_string_chars: resolve_required(get_api, c"il2cpp_string_chars")?,
            il2cpp_string_length: resolve_required(get_api, c"il2cpp_string_length")?,
            il2cpp_create_array: resolve_required(get_api, c"il2cpp_create_array")?,
            gui_register_menu_item: resolve_optional(get_api, c"gui_register_menu_item"),
            gui_register_menu_section: resolve_optional(get_api, c"gui_register_menu_section"),
            gui_show_notification: resolve_optional(get_api, c"gui_show_notification"),
            gui_new_window_id: resolve_optional(get_api, c"gui_new_window_id"),
            gui_show_window: resolve_optional(get_api, c"gui_show_window"),
            gui_close_window: resolve_optional(get_api, c"gui_close_window"),
            gui_ui_heading: resolve_optional(get_api, c"gui_ui_heading"),
            gui_ui_label: resolve_optional(get_api, c"gui_ui_label"),
            gui_ui_small: resolve_optional(get_api, c"gui_ui_small"),
            gui_ui_separator: resolve_optional(get_api, c"gui_ui_separator"),
            gui_ui_button: resolve_optional(get_api, c"gui_ui_button"),
            gui_ui_small_button: resolve_optional(get_api, c"gui_ui_small_button"),
            gui_ui_checkbox: resolve_optional(get_api, c"gui_ui_checkbox"),
            gui_ui_text_edit_singleline: resolve_optional(get_api, c"gui_ui_text_edit_singleline"),
            gui_ui_horizontal: resolve_optional(get_api, c"gui_ui_horizontal"),
            gui_ui_colored_label: resolve_optional(get_api, c"gui_ui_colored_label"),
        }
    };

    let _ = API.set(api);
    Ok(())
}

pub fn get() -> Option<&'static Api> {
    API.get()
}

pub fn sanitize_cstring(s: &str) -> CString {
    if !s.as_bytes().contains(&0) {
        CString::new(s).unwrap_or_else(|_| CString::new("").unwrap())
    } else {
        let cleaned: Vec<u8> = s.bytes().filter(|&b| b != 0).collect();
        CString::new(cleaned).unwrap_or_else(|_| CString::new("").unwrap())
    }
}

pub fn log_msg(level: i32, msg: &str) {
    if let Some(api) = get() {
        let cmsg = sanitize_cstring(msg);
        unsafe {
            (api.log)(level, c"hachimi_music".as_ptr(), cmsg.as_ptr());
        }
    }
}

#[macro_export]
macro_rules! log_error {
    ($($arg:tt)*) => {
        $crate::hachimi_api::log_msg(1, &format!($($arg)*))
    };
}

#[macro_export]
macro_rules! log_warn {
    ($($arg:tt)*) => {
        $crate::hachimi_api::log_msg(2, &format!($($arg)*))
    };
}

#[macro_export]
macro_rules! log_info {
    ($($arg:tt)*) => {
        $crate::hachimi_api::log_msg(3, &format!($($arg)*))
    };
}

#[macro_export]
macro_rules! log_debug {
    ($($arg:tt)*) => {
        $crate::hachimi_api::log_msg(4, &format!($($arg)*))
    };
}

pub fn base_dir() -> Option<PathBuf> {
    let api = get()?;
    unsafe {
        let ptr = (api.hachimi_get_base_dir)();
        if ptr.is_null() {
            return None;
        }
        CStr::from_ptr(ptr).to_str().ok().map(PathBuf::from)
    }
}

pub fn data_path() -> Option<PathBuf> {
    let api = get()?;
    unsafe {
        let ptr = (api.hachimi_get_data_path)();
        if ptr.is_null() {
            return None;
        }
        CStr::from_ptr(ptr).to_str().ok().map(PathBuf::from)
    }
}

pub fn show_notification(msg: &str) {
    if let Some(api) = get() {
        if let Some(func) = api.gui_show_notification {
            let cmsg = sanitize_cstring(msg);
            unsafe {
                func(cmsg.as_ptr());
            }
        }
    }
}

/// Hooks `orig_addr` via Hachimi's Interceptor and returns the trampoline address.
pub unsafe fn hook_addr(orig_addr: usize, hook_addr: usize) -> Option<usize> {
    if orig_addr == 0 || hook_addr == 0 {
        return None;
    }
    let api = get()?;
    let hachimi = (api.hachimi_instance)();
    if hachimi.is_null() {
        return None;
    }
    let interceptor = (api.hachimi_get_interceptor)(hachimi);
    if interceptor.is_null() {
        return None;
    }
    let trampoline = (api.interceptor_hook)(
        interceptor,
        orig_addr as *mut c_void,
        hook_addr as *mut c_void,
    ) as usize;
    if trampoline == 0 {
        None
    } else {
        Some(trampoline)
    }
}

pub unsafe fn il2cpp_string_to_rust(s: *mut Il2CppString) -> Option<String> {
    if s.is_null() {
        return None;
    }
    let api = get()?;
    let len = (api.il2cpp_string_length)(s);
    if len < 0 {
        return None;
    }
    if len == 0 {
        return Some(String::new());
    }
    let chars = (api.il2cpp_string_chars)(s);
    if chars.is_null() {
        return None;
    }
    let slice = std::slice::from_raw_parts(chars, len as usize);
    Some(String::from_utf16_lossy(slice))
}

pub unsafe fn rust_to_il2cpp_string(s: &str) -> *mut Il2CppString {
    let Some(api) = get() else {
        return std::ptr::null_mut();
    };
    let cs = sanitize_cstring(s);
    (api.il2cpp_string_new)(cs.as_ptr())
}

/// Invokes a managed IL2CPP method safely, catching any C# exception via `out exc`
/// so it cannot unwind across the Rust FFI boundary.
pub unsafe fn runtime_invoke(
    method: *const MethodInfo,
    obj: *mut Il2CppObject,
    params: *mut *mut c_void,
) -> Result<*mut Il2CppObject, String> {
    if method.is_null() {
        return Err("null MethodInfo".to_owned());
    }
    let api = get().ok_or("Hachimi API unavailable")?;
    let invoke_ptr = (api.il2cpp_resolve_symbol)(c"il2cpp_runtime_invoke".as_ptr());
    if invoke_ptr.is_null() {
        return Err("il2cpp_runtime_invoke symbol unavailable".to_owned());
    }
    let invoke: unsafe extern "C" fn(
        method: *const MethodInfo,
        obj: *mut Il2CppObject,
        params: *mut *mut c_void,
        exc: *mut *mut Il2CppObject,
    ) -> *mut Il2CppObject = std::mem::transmute(invoke_ptr);

    let mut exc: *mut Il2CppObject = std::ptr::null_mut();
    let ret = invoke(method, obj, params, &mut exc);
    if !exc.is_null() {
        return Err("managed exception thrown".to_owned());
    }
    Ok(ret)
}
