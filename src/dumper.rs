//! Game music track & loop timestamp dumper (`meta` + `master.mdb` -> `music/dumped_tracks.json`).

use std::collections::{BTreeMap, HashMap};
use std::ffi::{c_char, c_int, c_void, CStr};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use once_cell::sync::Lazy;
use serde::Serialize;

use crate::config::{self, DUMPED_TRACKS_FILE_NAME, OBSERVED_CUES_FILE_NAME};
use crate::criware::hooks as cri_hooks;
use crate::criware::parser::{parse_acb_cues_with_awb_path, DumpedCue};
use crate::hachimi_api::{
    self, hook_addr, sanitize_cstring, show_notification, Il2CppArray, Il2CppObject, Il2CppString,
    Il2CppThread,
};
use crate::{log_error, log_info, log_warn};

const SQLITE_OK: c_int = 0;
const SQLITE_ROW: c_int = 100;
const SQLITE_DONE: c_int = 101;
const SQLITE_OPEN_READONLY: c_int = 1;
const DEFAULT_CIPHER_CHACHA20: i32 = 3; // LibNative.Sqlite3.Cipher.TYPE.CODEC_TYPE_CHACHA20
const MAX_ACB_DUMP_BYTES: u64 = 64 * 1024 * 1024;

static DUMPING: AtomicBool = AtomicBool::new(false);
static DUMP_STATUS: Lazy<Mutex<String>> = Lazy::new(|| Mutex::new("Idle".to_owned()));
static CACHED_DATA_PATH: Lazy<Mutex<Option<PathBuf>>> = Lazy::new(|| Mutex::new(None));
static CAPTURED_KEY: Lazy<Mutex<Option<(Vec<u8>, i32)>>> = Lazy::new(|| Mutex::new(None));
static ORIG_CONN_OPEN: AtomicUsize = AtomicUsize::new(0);
static ORIG_CONN_OPEN_WRITABLE: AtomicUsize = AtomicUsize::new(0);

static MAIN_FETCH_SYNC: Lazy<(Mutex<u64>, Condvar)> = Lazy::new(|| (Mutex::new(0), Condvar::new()));

fn set_status(msg: impl Into<String>) {
    *DUMP_STATUS.lock().unwrap_or_else(|e| e.into_inner()) = msg.into();
}

pub fn is_dumping() -> bool {
    DUMPING.load(Ordering::Acquire)
}

pub fn dump_status() -> String {
    DUMP_STATUS.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

unsafe fn read_il2cpp_byte_array(arr: *mut Il2CppArray) -> Option<Vec<u8>> {
    if arr.is_null() {
        return None;
    }
    let len = *(arr as *const usize).add(3); // kIl2CppOffsetOfArrayLength = 24
    if len == 0 || len > 1024 {
        return None;
    }
    let payload_ptr = (arr as *const u8).add(32); // kIl2CppSizeOfArray = 32
    Some(std::slice::from_raw_parts(payload_ptr, len).to_vec())
}

fn store_captured_key(bytes: Vec<u8>, cipher_type: i32, source: &str) {
    if bytes.is_empty() {
        return;
    }
    let cipher = if cipher_type > 0 {
        cipher_type
    } else {
        DEFAULT_CIPHER_CHACHA20
    };
    let mut guard = CAPTURED_KEY.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_none() {
        log_info!(
            "Captured SQLite encryption key via {} ({} bytes, cipher={})",
            source,
            bytes.len(),
            cipher
        );
        *guard = Some((bytes, cipher));
    }
}

// Hidden trailing `MethodInfo*` matches IL2CPP's x64 C++ method calling convention.
type ConnOpenFn = unsafe extern "C" fn(
    this: *mut Il2CppObject,
    file_name: *mut Il2CppString,
    vfs_name: *mut Il2CppString,
    key: *mut Il2CppArray,
    cipher_type: i32,
    method: *const c_void,
) -> bool;

type ConnOpenWritableFn = unsafe extern "C" fn(
    this: *mut Il2CppObject,
    file_name: *mut Il2CppString,
    journal_mode: *mut Il2CppString,
    synchronous: *mut Il2CppString,
    locking_mode: *mut Il2CppString,
    enable_shared_cache: u8,
    key: *mut Il2CppArray,
    cipher_type: i32,
    method: *const c_void,
) -> bool;

unsafe extern "C" fn hook_conn_open(
    this: *mut Il2CppObject,
    file_name: *mut Il2CppString,
    vfs_name: *mut Il2CppString,
    key: *mut Il2CppArray,
    cipher_type: i32,
    method: *const c_void,
) -> bool {
    if let Some(bytes) = read_il2cpp_byte_array(key) {
        store_captured_key(bytes, cipher_type, "Connection::Open");
    }

    let orig: ConnOpenFn = std::mem::transmute(ORIG_CONN_OPEN.load(Ordering::Relaxed));
    orig(this, file_name, vfs_name, key, cipher_type, method)
}

unsafe extern "C" fn hook_conn_open_writable(
    this: *mut Il2CppObject,
    file_name: *mut Il2CppString,
    journal_mode: *mut Il2CppString,
    synchronous: *mut Il2CppString,
    locking_mode: *mut Il2CppString,
    enable_shared_cache: u8,
    key: *mut Il2CppArray,
    cipher_type: i32,
    method: *const c_void,
) -> bool {
    if let Some(bytes) = read_il2cpp_byte_array(key) {
        store_captured_key(bytes, cipher_type, "Connection::OpenWritable");
    }

    let orig: ConnOpenWritableFn =
        std::mem::transmute(ORIG_CONN_OPEN_WRITABLE.load(Ordering::Relaxed));
    orig(
        this,
        file_name,
        journal_mode,
        synchronous,
        locking_mode,
        enable_shared_cache,
        key,
        cipher_type,
        method,
    )
}

/// Hooks `LibNative.Sqlite3.Connection::Open` and `OpenWritable` (neither is
/// hooked by Hachimi) to capture the DB encryption key on JP clients.
pub fn install_sqlite_open_hooks() -> bool {
    let Some(api) = hachimi_api::get() else {
        return false;
    };
    unsafe {
        let image = (api.il2cpp_get_assembly_image)(c"LibNative.Runtime.dll".as_ptr());
        if image.is_null() {
            log_warn!("LibNative.Runtime.dll not found; SQLite Open hooks skipped");
            return false;
        }
        let conn_class = (api.il2cpp_get_class)(
            image,
            c"LibNative.Sqlite3".as_ptr(),
            c"Connection".as_ptr(),
        );
        if conn_class.is_null() {
            log_warn!("LibNative.Sqlite3.Connection not found; SQLite Open hooks skipped");
            return false;
        }

        let mut any = false;

        let open_addr = (api.il2cpp_get_method_addr)(conn_class, c"Open".as_ptr(), 4) as usize;
        if open_addr != 0 {
            if let Some(trampoline) = hook_addr(open_addr, hook_conn_open as *const () as usize) {
                ORIG_CONN_OPEN.store(trampoline, Ordering::Release);
                log_info!("Installed LibNative.Sqlite3.Connection::Open hook");
                any = true;
            } else {
                log_warn!("Failed to hook LibNative.Sqlite3.Connection::Open");
            }
        }

        let open_writable_addr =
            (api.il2cpp_get_method_addr)(conn_class, c"OpenWritable".as_ptr(), 7) as usize;
        if open_writable_addr != 0 {
            if let Some(trampoline) = hook_addr(
                open_writable_addr,
                hook_conn_open_writable as *const () as usize,
            ) {
                ORIG_CONN_OPEN_WRITABLE.store(trampoline, Ordering::Release);
                log_info!("Installed LibNative.Sqlite3.Connection::OpenWritable hook");
                any = true;
            } else {
                log_warn!("Failed to hook LibNative.Sqlite3.Connection::OpenWritable");
            }
        } else {
            log_warn!("LibNative.Sqlite3.Connection::OpenWritable(7) not found");
        }

        any
    }
}

fn refresh_cached_data_path_on_current_thread() {
    if let Some(p) = hachimi_api::data_path() {
        let mut guard = CACHED_DATA_PATH.lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some(p);
    }
}

unsafe fn try_fetch_manifest_key_current_thread() -> Option<(Vec<u8>, i32)> {
    if let Some(existing) = CAPTURED_KEY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
    {
        return Some(existing);
    }

    let api = hachimi_api::get()?;
    let get_method = api.il2cpp_get_method?;
    let cyan = (api.il2cpp_get_assembly_image)(c"_Cyan.dll".as_ptr());
    if cyan.is_null() {
        log_warn!("_Cyan.dll not found when fetching ManifestDB::GetKey");
        return None;
    }

    let manifest_db =
        (api.il2cpp_get_class)(cyan, c"Cyan.Manifest".as_ptr(), c"ManifestDB".as_ptr());
    if manifest_db.is_null() {
        log_warn!("Cyan.Manifest.ManifestDB class not found");
        return None;
    }

    let method = get_method(manifest_db, c"GetKey".as_ptr(), 0);
    if method.is_null() {
        log_warn!("ManifestDB::GetKey() method not found");
        return None;
    }

    match hachimi_api::runtime_invoke(method, std::ptr::null_mut(), std::ptr::null_mut()) {
        Ok(ret) => {
            if let Some(bytes) = read_il2cpp_byte_array(ret as *mut Il2CppArray) {
                store_captured_key(bytes.clone(), DEFAULT_CIPHER_CHACHA20, "ManifestDB::GetKey");
                return Some((bytes, DEFAULT_CIPHER_CHACHA20));
            }
        }
        Err(e) => {
            log_warn!("ManifestDB::GetKey() invocation failed: {}", e);
        }
    }
    None
}

/// Called from `hachimi_init_v3` on the Unity main thread.
pub fn init_on_main_thread() {
    refresh_cached_data_path_on_current_thread();
    install_sqlite_open_hooks();
}

/// Called from Hachimi's `on_game_initialized` callback on the Unity main thread.
pub fn on_game_initialized() {
    refresh_cached_data_path_on_current_thread();
    unsafe {
        let _ = try_fetch_manifest_key_current_thread();
    }
}

unsafe extern "C" fn main_thread_fetch_cb() {
    refresh_cached_data_path_on_current_thread();
    let _ = try_fetch_manifest_key_current_thread();

    let (lock, cvar) = &*MAIN_FETCH_SYNC;
    let mut seq = lock.lock().unwrap_or_else(|e| e.into_inner());
    *seq = seq.wrapping_add(1);
    cvar.notify_all();
}

struct Il2CppThreadGuard {
    thread: *mut Il2CppThread,
    detach_fn: unsafe extern "C" fn(*mut Il2CppThread),
}

impl Drop for Il2CppThreadGuard {
    fn drop(&mut self) {
        if !self.thread.is_null() {
            unsafe {
                (self.detach_fn)(self.thread);
            }
        }
    }
}

unsafe fn attach_il2cpp_thread() -> Result<Il2CppThreadGuard, String> {
    let api = hachimi_api::get().ok_or("Hachimi API unavailable")?;
    let domain_get_ptr = (api.il2cpp_resolve_symbol)(c"il2cpp_domain_get".as_ptr());
    let attach_ptr = (api.il2cpp_resolve_symbol)(c"il2cpp_thread_attach".as_ptr());
    let detach_ptr = (api.il2cpp_resolve_symbol)(c"il2cpp_thread_detach".as_ptr());
    if domain_get_ptr.is_null() || attach_ptr.is_null() || detach_ptr.is_null() {
        return Err("missing il2cpp thread symbols".to_owned());
    }

    let domain_get: unsafe extern "C" fn() -> *mut c_void = std::mem::transmute(domain_get_ptr);
    let attach: unsafe extern "C" fn(*mut c_void) -> *mut Il2CppThread =
        std::mem::transmute(attach_ptr);
    let detach: unsafe extern "C" fn(*mut Il2CppThread) = std::mem::transmute(detach_ptr);

    let domain = domain_get();
    if domain.is_null() {
        return Err("il2cpp_domain_get returned null".to_owned());
    }
    let thread = attach(domain);
    if thread.is_null() {
        return Err("il2cpp_thread_attach returned null".to_owned());
    }

    Ok(Il2CppThreadGuard {
        thread,
        detach_fn: detach,
    })
}

fn request_main_thread_metadata_if_needed(need_key: bool) {
    let need_path = CACHED_DATA_PATH
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .is_none();
    let missing_key = need_key
        && CAPTURED_KEY
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_none();

    if !need_path && !missing_key {
        return;
    }

    let Some(api) = hachimi_api::get() else {
        return;
    };
    let (Some(get_main_thread), Some(schedule_on_thread)) =
        (api.il2cpp_get_main_thread, api.il2cpp_schedule_on_thread)
    else {
        return;
    };

    let (lock, cvar) = &*MAIN_FETCH_SYNC;
    let start_seq = *lock.lock().unwrap_or_else(|e| e.into_inner());

    unsafe {
        // Worker thread must be attached briefly to interact with IL2CPP SynchronizationContext.
        let Ok(_guard) = attach_il2cpp_thread() else {
            return;
        };
        let main_thread = get_main_thread();
        if main_thread.is_null() {
            return;
        }
        schedule_on_thread(main_thread, main_thread_fetch_cb);
    }

    let mut seq = lock.lock().unwrap_or_else(|e| e.into_inner());
    let deadline = Duration::from_secs(3);
    while *seq == start_seq {
        let (next, wait_res) = cvar
            .wait_timeout(seq, deadline)
            .unwrap_or_else(|e| e.into_inner());
        seq = next;
        if wait_res.timed_out() {
            log_warn!("Timed out waiting for main-thread metadata callback");
            break;
        }
    }
}

struct NativeSqlite {
    open_v2: unsafe extern "C" fn(
        filename: *const c_char,
        pp_db: *mut *mut c_void,
        flags: c_int,
        z_vfs: *const c_char,
    ) -> c_int,
    close: unsafe extern "C" fn(db: *mut c_void) -> c_int,
    prepare_v2: unsafe extern "C" fn(
        db: *mut c_void,
        z_sql: *const c_char,
        n_byte: c_int,
        pp_stmt: *mut *mut c_void,
        pz_tail: *mut *const c_char,
    ) -> c_int,
    step: unsafe extern "C" fn(stmt: *mut c_void) -> c_int,
    column_int: unsafe extern "C" fn(stmt: *mut c_void, col: c_int) -> c_int,
    column_text: unsafe extern "C" fn(stmt: *mut c_void, col: c_int) -> *const u8,
    column_bytes: unsafe extern "C" fn(stmt: *mut c_void, col: c_int) -> c_int,
    finalize: unsafe extern "C" fn(stmt: *mut c_void) -> c_int,
    key: Option<unsafe extern "C" fn(db: *mut c_void, p_key: *const c_void, n_key: c_int) -> c_int>,
    mc_config: Option<
        unsafe extern "C" fn(db: *mut c_void, param_name: *const c_char, new_val: c_int) -> c_int,
    >,
    busy_timeout: Option<unsafe extern "C" fn(db: *mut c_void, ms: c_int) -> c_int>,
}

#[cfg(target_os = "windows")]
impl NativeSqlite {
    unsafe fn get_proc<T>(module: windows::Win32::Foundation::HMODULE, name: &CStr) -> Option<T> {
        use windows::core::PCSTR;
        use windows::Win32::System::LibraryLoader::GetProcAddress;

        GetProcAddress(module, PCSTR(name.as_ptr() as *const u8))
            .map(|f| std::mem::transmute_copy::<_, T>(&f))
    }

    fn resolve() -> Result<Self, String> {
        use windows::core::w;
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;

        unsafe {
            let module = GetModuleHandleW(w!("libnative.dll"))
                .map_err(|_| "libnative.dll is not loaded yet".to_owned())?;

            let open_v2 = Self::get_proc(module, c"sqlite3_open_v2")
                .ok_or("sqlite3_open_v2 export missing")?;
            let close = Self::get_proc(module, c"sqlite3_close_v2")
                .or_else(|| Self::get_proc(module, c"sqlite3_close"))
                .ok_or("sqlite3_close export missing")?;
            let prepare_v2 = Self::get_proc(module, c"sqlite3_prepare_v2")
                .ok_or("sqlite3_prepare_v2 export missing")?;
            let step =
                Self::get_proc(module, c"sqlite3_step").ok_or("sqlite3_step export missing")?;
            let column_int = Self::get_proc(module, c"sqlite3_column_int")
                .ok_or("sqlite3_column_int export missing")?;
            let column_text = Self::get_proc(module, c"sqlite3_column_text")
                .ok_or("sqlite3_column_text export missing")?;
            let column_bytes = Self::get_proc(module, c"sqlite3_column_bytes")
                .ok_or("sqlite3_column_bytes export missing")?;
            let finalize = Self::get_proc(module, c"sqlite3_finalize")
                .ok_or("sqlite3_finalize export missing")?;

            Ok(Self {
                open_v2,
                close,
                prepare_v2,
                step,
                column_int,
                column_text,
                column_bytes,
                finalize,
                key: Self::get_proc(module, c"sqlite3_key"),
                mc_config: Self::get_proc(module, c"sqlite3mc_config"),
                busy_timeout: Self::get_proc(module, c"sqlite3_busy_timeout"),
            })
        }
    }
}

#[cfg(not(target_os = "windows"))]
impl NativeSqlite {
    fn resolve() -> Result<Self, String> {
        Err("Native SQLite resolution is only implemented for Windows".to_owned())
    }
}

struct SqliteDbGuard<'a> {
    sqlite: &'a NativeSqlite,
    db: *mut c_void,
}

impl Drop for SqliteDbGuard<'_> {
    fn drop(&mut self) {
        if !self.db.is_null() {
            unsafe {
                (self.sqlite.close)(self.db);
            }
        }
    }
}

struct SqliteStmtGuard<'a> {
    sqlite: &'a NativeSqlite,
    stmt: *mut c_void,
}

impl Drop for SqliteStmtGuard<'_> {
    fn drop(&mut self) {
        if !self.stmt.is_null() {
            unsafe {
                (self.sqlite.finalize)(self.stmt);
            }
        }
    }
}

struct TempFileGuard(PathBuf);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn is_plaintext_sqlite(path: &Path) -> bool {
    let Ok(mut f) = fs::File::open(path) else {
        return false;
    };
    let mut hdr = [0u8; 16];
    if f.read_exact(&mut hdr).is_err() {
        return false;
    }
    &hdr == b"SQLite format 3\0"
}

fn sidecar_non_empty(path: &Path, suffix: &str) -> bool {
    let mut os = path.as_os_str().to_os_string();
    os.push(suffix);
    fs::metadata(PathBuf::from(os))
        .map(|m| m.is_file() && m.len() > 0)
        .unwrap_or(false)
}

fn prepare_readable_db_path(
    src: &Path,
    temp_dir: &Path,
    temp_name: &str,
) -> (PathBuf, Option<TempFileGuard>) {
    if !sidecar_non_empty(src, "-wal") && !sidecar_non_empty(src, "-journal") {
        if fs::create_dir_all(temp_dir).is_ok() {
            let tmp_path = temp_dir.join(temp_name);
            match fs::copy(src, &tmp_path) {
                Ok(_) => return (tmp_path.clone(), Some(TempFileGuard(tmp_path))),
                Err(e) => {
                    log_warn!(
                        "Could not snapshot {:?} to {:?} ({}); opening directly",
                        src,
                        tmp_path,
                        e
                    );
                }
            }
        }
    }
    (src.to_path_buf(), None)
}

unsafe fn open_native_readonly<'a>(
    sqlite: &'a NativeSqlite,
    path: &Path,
    busy_ms: c_int,
) -> Result<SqliteDbGuard<'a>, String> {
    let cpath = sanitize_cstring(&path.to_string_lossy());
    let mut db: *mut c_void = std::ptr::null_mut();
    let rc = (sqlite.open_v2)(
        cpath.as_ptr(),
        &mut db,
        SQLITE_OPEN_READONLY,
        std::ptr::null(),
    );
    let guard = SqliteDbGuard { sqlite, db };
    if rc != SQLITE_OK || db.is_null() {
        return Err(format!("sqlite3_open_v2 failed (rc={}) for {:?}", rc, path));
    }
    if let Some(busy_fn) = sqlite.busy_timeout {
        busy_fn(db, busy_ms);
    }
    Ok(guard)
}

unsafe fn prepare_native_stmt<'a>(
    sqlite: &'a NativeSqlite,
    db: *mut c_void,
    sql: &CStr,
) -> Result<SqliteStmtGuard<'a>, c_int> {
    let mut stmt: *mut c_void = std::ptr::null_mut();
    let rc = (sqlite.prepare_v2)(db, sql.as_ptr(), -1, &mut stmt, std::ptr::null_mut());
    if rc != SQLITE_OK || stmt.is_null() {
        if !stmt.is_null() {
            (sqlite.finalize)(stmt);
        }
        return Err(if rc == SQLITE_OK { -1 } else { rc });
    }
    Ok(SqliteStmtGuard { sqlite, stmt })
}

unsafe fn read_column_string(sqlite: &NativeSqlite, stmt: *mut c_void, col: c_int) -> Option<String> {
    let ptr = (sqlite.column_text)(stmt, col);
    if ptr.is_null() {
        return None;
    }
    let len = (sqlite.column_bytes)(stmt, col);
    if len < 0 {
        return None;
    }
    if len == 0 {
        return Some(String::new());
    }
    let bytes = std::slice::from_raw_parts(ptr, len as usize);
    Some(String::from_utf8_lossy(bytes).into_owned())
}

fn query_meta_sound_assets_native(
    sqlite: &NativeSqlite,
    meta_path: &Path,
    temp_dir: &Path,
    key: Option<&(Vec<u8>, i32)>,
) -> Result<Vec<(String, String)>, String> {
    let (open_path, _tmp_guard) = prepare_readable_db_path(meta_path, temp_dir, ".tmp_meta_dump");
    let plaintext = is_plaintext_sqlite(&open_path);
    let sql = c"SELECT n, h FROM a WHERE n LIKE 'sound/%' AND (n LIKE '%.acb' OR n LIKE '%.awb')";

    if plaintext {
        unsafe {
            let db_guard = open_native_readonly(sqlite, &open_path, 1500)?;
            let stmt_guard = prepare_native_stmt(sqlite, db_guard.db, sql)
                .map_err(|rc| format!("sqlite3_prepare_v2 failed on plaintext meta (rc={})", rc))?;
            return collect_meta_rows(sqlite, stmt_guard.stmt);
        }
    }

    let Some((key_bytes, captured_cipher)) = key else {
        return Err(
            "meta database is encrypted and decryption key is not yet available (reach title screen or restart cleanly and retry)"
                .to_owned(),
        );
    };

    unsafe {
        let key_fn = sqlite
            .key
            .ok_or("meta database is encrypted, but libnative.dll lacks sqlite3_key")?;

        // First attempt: default / caller-supplied key setup without altering cipher.
        {
            let db_guard = open_native_readonly(sqlite, &open_path, 1500)?;
            let key_rc = key_fn(
                db_guard.db,
                key_bytes.as_ptr() as *const c_void,
                key_bytes.len() as c_int,
            );
            if key_rc == SQLITE_OK {
                if let Ok(stmt_guard) = prepare_native_stmt(sqlite, db_guard.db, sql) {
                    return collect_meta_rows(sqlite, stmt_guard.stmt);
                }
            }
        }

        // Second attempt: explicitly configure sqlite3mc cipher before calling sqlite3_key.
        if let Some(mc_config) = sqlite.mc_config {
            let mut candidates = Vec::new();
            for c in [captured_cipher, &3, &2, &1, &4] {
                if *c > 0 && !candidates.contains(c) {
                    candidates.push(*c);
                }
            }
            for cipher in candidates {
                let db_guard = open_native_readonly(sqlite, &open_path, 1500)?;
                let _ = mc_config(db_guard.db, c"cipher".as_ptr(), cipher);
                let key_rc = key_fn(
                    db_guard.db,
                    key_bytes.as_ptr() as *const c_void,
                    key_bytes.len() as c_int,
                );
                if key_rc == SQLITE_OK {
                    if let Ok(stmt_guard) = prepare_native_stmt(sqlite, db_guard.db, sql) {
                        log_info!("Opened encrypted meta DB using cipher={}", cipher);
                        return collect_meta_rows(sqlite, stmt_guard.stmt);
                    }
                }
            }
        }

        Err("failed to decrypt/query meta database with captured key".to_owned())
    }
}

unsafe fn collect_meta_rows(
    sqlite: &NativeSqlite,
    stmt: *mut c_void,
) -> Result<Vec<(String, String)>, String> {
    let mut rows = Vec::new();
    loop {
        let rc = (sqlite.step)(stmt);
        if rc == SQLITE_ROW {
            if let (Some(n), Some(h)) = (
                read_column_string(sqlite, stmt, 0),
                read_column_string(sqlite, stmt, 1),
            ) {
                rows.push((n, h));
            }
        } else if rc == SQLITE_DONE {
            break;
        } else {
            return Err(format!("sqlite3_step failed while reading meta (rc={})", rc));
        }
    }
    Ok(rows)
}

fn query_master_song_titles_native(sqlite: &NativeSqlite, master_path: &Path) -> HashMap<i32, String> {
    let mut titles = HashMap::new();
    if !master_path.is_file() {
        return titles;
    }

    unsafe {
        let Ok(db_guard) = open_native_readonly(sqlite, master_path, 1000) else {
            return titles;
        };

        let stmt_res = prepare_native_stmt(
            sqlite,
            db_guard.db,
            c"SELECT \"index\", text FROM text_data WHERE \"category\" = 16",
        )
        .or_else(|_| {
            prepare_native_stmt(
                sqlite,
                db_guard.db,
                c"SELECT \"index\", text FROM text_data WHERE id = 16",
            )
        });

        let Ok(stmt_guard) = stmt_res else {
            return titles;
        };

        loop {
            let rc = (sqlite.step)(stmt_guard.stmt);
            if rc == SQLITE_ROW {
                let id = (sqlite.column_int)(stmt_guard.stmt, 0);
                if let Some(name) = read_column_string(sqlite, stmt_guard.stmt, 1) {
                    titles.insert(id, name);
                }
            } else {
                break;
            }
        }
    }
    titles
}

fn find_meta_path(data_dir: &Path) -> Option<PathBuf> {
    let primary = data_dir.join("meta");
    if primary.is_file() {
        return Some(primary);
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(game_dir) = exe.parent() {
            let tw_meta = game_dir.join("meta");
            if tw_meta.is_file() {
                return Some(tw_meta);
            }
        }
    }
    None
}

fn dat_file_path(data_dir: &Path, hash: &str) -> Option<PathBuf> {
    if hash.len() < 2 {
        return None;
    }
    Some(data_dir.join("dat").join(&hash[..2]).join(hash))
}

fn normalize_asset_slashes(path: &str) -> String {
    path.replace('\\', "/").to_ascii_lowercase()
}

fn is_music_asset_path(path: &str, include_all: bool) -> bool {
    let lower = normalize_asset_slashes(path);
    if include_all {
        return lower.starts_with("sound/") || lower.contains("/sound/");
    }
    lower.starts_with("sound/b/")
        || lower.starts_with("sound/l/")
        || lower.contains("/sound/b/")
        || lower.contains("/sound/l/")
}

fn classify_category(path: &str) -> &'static str {
    let lower = normalize_asset_slashes(path);
    if lower.starts_with("sound/b/") || lower.contains("/sound/b/") {
        "bgm"
    } else if lower.starts_with("sound/l/") || lower.contains("/sound/l/") {
        "live"
    } else {
        "other"
    }
}

fn extract_live_music_id(asset_path: &str) -> Option<i32> {
    // e.g., sound/l/1001/snd_bgm_live_1001_01.acb or PreinResource/Sound/l/1001/...
    let lower = normalize_asset_slashes(asset_path);
    let rest = if let Some(r) = lower.strip_prefix("sound/l/") {
        r
    } else if let Some(idx) = lower.find("/sound/l/") {
        &lower[idx + "/sound/l/".len()..]
    } else {
        return None;
    };
    let seg = rest.split('/').next()?;
    seg.parse::<i32>().ok()
}

fn find_streaming_assets_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let Ok(exe) = std::env::current_exe() else {
        return dirs;
    };
    let Some(game_dir) = exe.parent() else {
        return dirs;
    };

    if let Some(stem) = exe.file_stem().and_then(|s| s.to_str()) {
        let candidate = game_dir.join(format!("{}_Data", stem)).join("StreamingAssets");
        if candidate.is_dir() {
            dirs.push(candidate);
        }
    }

    if let Ok(entries) = fs::read_dir(game_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .map(|n| n.ends_with("_Data"))
                    .unwrap_or(false)
            {
                let sa = p.join("StreamingAssets");
                if sa.is_dir() && !dirs.iter().any(|existing| existing == &sa) {
                    dirs.push(sa);
                }
            }
        }
    }

    dirs
}

fn walk_sound_files_recursive(
    root: &Path,
    dir: &Path,
    include_all: bool,
    pairs: &mut BTreeMap<String, SoundPair>,
    added_files: &mut usize,
) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            walk_sound_files_recursive(root, &path, include_all, pairs, added_files);
            continue;
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase());
        let Some(ext) = ext else {
            continue;
        };
        if ext != "acb" && ext != "awb" {
            continue;
        }

        let rel = path.strip_prefix(root).unwrap_or(&path);
        let asset_path = rel.to_string_lossy().replace('\\', "/");
        if !is_music_asset_path(&asset_path, include_all) {
            continue;
        }

        let lower = asset_path.to_ascii_lowercase();
        let Some(stem) = lower.strip_suffix(".acb").or_else(|| lower.strip_suffix(".awb")) else {
            continue;
        };
        let key = format!("prein/{}", stem);
        let entry = pairs.entry(key).or_default();
        if ext == "acb" {
            entry.acb_path = asset_path;
            entry.acb_file = Some(path);
        } else {
            if entry.acb_path.is_empty() {
                entry.acb_path = asset_path;
            }
            entry.awb_file = Some(path);
        }
        *added_files += 1;
    }
}

fn collect_preinstalled_sound_pairs(
    include_all: bool,
    pairs: &mut BTreeMap<String, SoundPair>,
) -> usize {
    let mut added_files = 0usize;
    for sa_dir in find_streaming_assets_dirs() {
        walk_sound_files_recursive(&sa_dir, &sa_dir, include_all, pairs, &mut added_files);
    }
    added_files
}

#[derive(Debug, Clone, Serialize)]
struct DumpedTrackRecord {
    category: String,
    cue_sheet: String,
    cue_name: String,
    cue_id: Option<i32>,
    cue_index: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    music_id: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    song_title: Option<String>,
    asset_path: String,
    downloaded: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    codec: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sample_rate: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    channels: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    total_samples: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    duration_sec: Option<f64>,
    loop_enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    loop_start_samples: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    loop_end_samples: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    loop_start_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    loop_end_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    loop_start: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    loop_end: Option<f64>,
    replacement_key: String,
}

#[derive(Debug, Serialize)]
struct DumpedTracksOutput {
    generated_at_unix: u64,
    total_cue_sheets: usize,
    total_tracks: usize,
    downloaded_tracks: usize,
    tracks_with_loops: usize,
    tracks: Vec<DumpedTrackRecord>,
}

#[derive(Default)]
struct SoundPair {
    acb_path: String,
    acb_hash: Option<String>,
    awb_hash: Option<String>,
    acb_file: Option<PathBuf>,
    awb_file: Option<PathBuf>,
}

pub fn start_dump_all_tracks() {
    if DUMPING
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }

    set_status("Starting track dump...");
    let spawn_res = std::thread::Builder::new()
        .name("hachimi_music_dump".to_owned())
        .spawn(|| {
            let res = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(run_dump_worker))
            {
                Ok(inner) => inner,
                Err(_) => Err("internal panic during track dump".to_owned()),
            };
            match res {
                Ok(summary) => {
                    set_status(&summary);
                    log_info!("{}", summary);
                    show_notification(&summary);
                }
                Err(e) => {
                    let msg = format!("Music dump failed: {}", e);
                    set_status(&msg);
                    log_error!("{}", msg);
                    show_notification(&msg);
                }
            }
            DUMPING.store(false, Ordering::Release);
        });

    if let Err(e) = spawn_res {
        let msg = format!("Failed to start dump thread: {}", e);
        set_status(&msg);
        log_error!("{}", msg);
        DUMPING.store(false, Ordering::Release);
    }
}

fn run_dump_worker() -> Result<String, String> {
    let reg = config::current();
    let music_dir = reg.music_dir.clone();
    let include_all = reg.config.dump_all_sound_categories;

    log_info!("Music dumper: resolving data path...");
    if CACHED_DATA_PATH
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .is_none()
    {
        request_main_thread_metadata_if_needed(false);
    }

    let data_dir = CACHED_DATA_PATH
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .ok_or("Hachimi data path unavailable yet")?;

    let meta_path = find_meta_path(&data_dir).ok_or_else(|| {
        format!(
            "meta database not found in {:?} or game directory",
            data_dir
        )
    })?;
    let master_path = data_dir.join("master").join("master.mdb");

    let encrypted = !is_plaintext_sqlite(&meta_path);
    if encrypted
        && CAPTURED_KEY
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_none()
    {
        set_status("Fetching DB key from main thread...");
        log_info!("Music dumper: meta DB is encrypted, requesting key on main thread...");
        request_main_thread_metadata_if_needed(true);
    }

    set_status("Querying meta & master.mdb...");
    log_info!("Music dumper: querying {:?} natively...", meta_path);

    let sqlite = NativeSqlite::resolve()?;
    let key_opt = CAPTURED_KEY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();

    let asset_rows =
        query_meta_sound_assets_native(&sqlite, &meta_path, &music_dir, key_opt.as_ref())?;
    if asset_rows.is_empty() {
        return Err("No sound entries returned from meta database".to_owned());
    }
    log_info!("Music dumper: fetched {} sound rows from meta", asset_rows.len());

    let song_titles = query_master_song_titles_native(&sqlite, &master_path);
    log_info!(
        "Music dumper: loaded {} song titles from master.mdb",
        song_titles.len()
    );

    let mut pairs: BTreeMap<String, SoundPair> = BTreeMap::new();
    for (asset_path, hash) in asset_rows {
        if !is_music_asset_path(&asset_path, include_all) {
            continue;
        }
        let lower = asset_path.to_ascii_lowercase();
        if let Some(stem) = lower.strip_suffix(".acb") {
            let entry = pairs.entry(stem.to_owned()).or_default();
            entry.acb_path = asset_path;
            entry.acb_hash = Some(hash);
        } else if let Some(stem) = lower.strip_suffix(".awb") {
            let entry = pairs.entry(stem.to_owned()).or_default();
            if entry.acb_path.is_empty() {
                entry.acb_path = asset_path;
            }
            entry.awb_hash = Some(hash);
        }
    }

    let prein_files = collect_preinstalled_sound_pairs(include_all, &mut pairs);
    let total_sheets = pairs.len();
    log_info!(
        "Music dumper: parsing {} cue sheets (including {} preinstalled files)...",
        total_sheets,
        prein_files
    );

    let mut records: Vec<DumpedTrackRecord> = Vec::new();
    let mut downloaded_tracks = 0usize;
    let mut tracks_with_loops = 0usize;

    for (idx, (_stem, pair)) in pairs.iter().enumerate() {
        if idx % 10 == 0 || idx + 1 == total_sheets {
            set_status(format!("Parsing {}/{} sound sheets...", idx + 1, total_sheets));
        }

        let category = classify_category(&pair.acb_path).to_owned();
        let music_id = extract_live_music_id(&pair.acb_path);
        let song_title = music_id.and_then(|id| song_titles.get(&id).cloned());
        let fallback_sheet = Path::new(&pair.acb_path)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_owned();

        let acb_bytes = pair
            .acb_file
            .clone()
            .or_else(|| pair.acb_hash.as_deref().and_then(|h| dat_file_path(&data_dir, h)))
            .filter(|p| {
                fs::metadata(p)
                    .map(|m| m.is_file() && m.len() <= MAX_ACB_DUMP_BYTES)
                    .unwrap_or(false)
            })
            .and_then(|p| fs::read(p).ok());

        let awb_path = pair
            .awb_file
            .clone()
            .or_else(|| pair.awb_hash.as_deref().and_then(|h| dat_file_path(&data_dir, h)))
            .filter(|p| p.is_file());

        match acb_bytes {
            Some(acb) => match parse_acb_cues_with_awb_path(&acb, awb_path.as_deref()) {
                Ok(dump) => {
                    let sheet_name = if dump.cue_sheet_name.is_empty() {
                        fallback_sheet
                    } else {
                        dump.cue_sheet_name
                    };
                    if dump.cues.is_empty() {
                        downloaded_tracks += 1;
                        records.push(DumpedTrackRecord {
                            category,
                            cue_sheet: sheet_name.clone(),
                            cue_name: String::new(),
                            cue_id: None,
                            cue_index: None,
                            music_id,
                            song_title,
                            asset_path: pair.acb_path.clone(),
                            downloaded: true,
                            codec: None,
                            sample_rate: None,
                            channels: None,
                            total_samples: None,
                            duration_sec: None,
                            loop_enabled: false,
                            loop_start_samples: None,
                            loop_end_samples: None,
                            loop_start_ms: None,
                            loop_end_ms: None,
                            loop_start: None,
                            loop_end: None,
                            replacement_key: sheet_name,
                        });
                    } else {
                        for cue in dump.cues {
                            downloaded_tracks += 1;
                            if cue.loop_enabled {
                                tracks_with_loops += 1;
                            }
                            records.push(cue_to_record(
                                category.clone(),
                                &sheet_name,
                                cue,
                                music_id,
                                song_title.clone(),
                                pair.acb_path.clone(),
                            ));
                        }
                    }
                }
                Err(e) => {
                    log_warn!("Failed parsing ACB {}: {}", pair.acb_path, e);
                    records.push(stub_record(
                        category,
                        fallback_sheet,
                        music_id,
                        song_title,
                        pair.acb_path.clone(),
                        true,
                    ));
                }
            },
            None => {
                records.push(stub_record(
                    category,
                    fallback_sheet,
                    music_id,
                    song_title,
                    pair.acb_path.clone(),
                    false,
                ));
            }
        }
    }

    records.sort_by(|a, b| {
        a.category
            .cmp(&b.category)
            .then_with(|| a.cue_sheet.cmp(&b.cue_sheet))
            .then_with(|| a.cue_id.cmp(&b.cue_id))
            .then_with(|| a.cue_name.cmp(&b.cue_name))
    });

    let now_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    let output = DumpedTracksOutput {
        generated_at_unix: now_unix,
        total_cue_sheets: total_sheets,
        total_tracks: records.len(),
        downloaded_tracks,
        tracks_with_loops,
        tracks: records,
    };

    fs::create_dir_all(&music_dir).map_err(|e| e.to_string())?;
    let out_path = music_dir.join(DUMPED_TRACKS_FILE_NAME);
    let json = serde_json::to_string_pretty(&output).map_err(|e| e.to_string())?;
    fs::write(&out_path, json).map_err(|e| e.to_string())?;

    Ok(format!(
        "Dumped {} tracks ({} downloaded, {} with loops) to music/{}",
        output.total_tracks, downloaded_tracks, tracks_with_loops, DUMPED_TRACKS_FILE_NAME
    ))
}

fn cue_to_record(
    category: String,
    cue_sheet: &str,
    cue: DumpedCue,
    music_id: Option<i32>,
    song_title: Option<String>,
    asset_path: String,
) -> DumpedTrackRecord {
    let replacement_key = if cue.cue_name.is_empty() {
        cue_sheet.to_owned()
    } else {
        format!("{}/{}", cue_sheet, cue.cue_name)
    };
    DumpedTrackRecord {
        category,
        cue_sheet: cue_sheet.to_owned(),
        cue_name: cue.cue_name,
        cue_id: Some(cue.cue_id),
        cue_index: Some(cue.cue_index),
        music_id,
        song_title,
        asset_path,
        downloaded: true,
        codec: cue.codec,
        sample_rate: cue.sample_rate,
        channels: cue.channels,
        total_samples: cue.total_samples,
        duration_sec: cue.duration_sec,
        loop_enabled: cue.loop_enabled,
        loop_start_samples: cue.loop_start_samples,
        loop_end_samples: cue.loop_end_samples,
        loop_start_ms: cue.loop_start_ms,
        loop_end_ms: cue.loop_end_ms,
        loop_start: cue.loop_start,
        loop_end: cue.loop_end,
        replacement_key,
    }
}

fn stub_record(
    category: String,
    cue_sheet: String,
    music_id: Option<i32>,
    song_title: Option<String>,
    asset_path: String,
    downloaded: bool,
) -> DumpedTrackRecord {
    DumpedTrackRecord {
        category,
        cue_sheet: cue_sheet.clone(),
        cue_name: String::new(),
        cue_id: None,
        cue_index: None,
        music_id,
        song_title,
        asset_path,
        downloaded,
        codec: None,
        sample_rate: None,
        channels: None,
        total_samples: None,
        duration_sec: None,
        loop_enabled: false,
        loop_start_samples: None,
        loop_end_samples: None,
        loop_start_ms: None,
        loop_end_ms: None,
        loop_start: None,
        loop_end: None,
        replacement_key: cue_sheet,
    }
}

pub fn dump_observed_cues() {
    let reg = config::current();
    let music_dir = reg.music_dir.clone();
    if music_dir.as_os_str().is_empty() {
        return;
    }

    let cues = cri_hooks::all_observed_cues_snapshot(reg.config.dump_all_sound_categories);
    let out_path = music_dir.join(OBSERVED_CUES_FILE_NAME);
    match serde_json::to_string_pretty(&cues) {
        Ok(json) => {
            if let Err(e) = fs::write(&out_path, json) {
                let msg = format!("Failed to write {}: {}", OBSERVED_CUES_FILE_NAME, e);
                log_error!("{}", msg);
                show_notification(&msg);
            } else {
                let msg = format!(
                    "Saved {} observed cues to music/{}",
                    cues.len(),
                    OBSERVED_CUES_FILE_NAME
                );
                log_info!("{}", msg);
                show_notification(&msg);
            }
        }
        Err(e) => {
            log_error!("Failed to serialize observed cues: {}", e);
        }
    }
}
