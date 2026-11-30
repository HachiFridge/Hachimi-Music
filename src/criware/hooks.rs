//! Native `cri_ware_unity.dll` C API hooks & runtime cue/playback tracker.

use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::{c_char, c_void, CStr};
use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;

use once_cell::sync::Lazy;
use serde::Serialize;

use crate::audio::engine::{
    AudioEngine, GAME_CAT_BGM, GAME_CAT_COUNT, GAME_CAT_LIVE, GAME_CAT_SE, GAME_CAT_VOICE,
};
use crate::config;
use crate::criware::parser::{extract_acb_runtime_info, AcbRuntimeInfo};
use crate::hachimi_api::{self, hook_addr, sanitize_cstring, Il2CppObject};
use crate::{log_debug, log_info, log_warn};

#[derive(Debug, Clone, Serialize)]
pub struct ObservedCue {
    pub cue_sheet: String,
    pub cue_name: String,
    pub cue_id: Option<i32>,
    pub replaced: bool,
    pub play_count: u64,
}

#[derive(Debug, Clone)]
pub struct NowPlayingInfo {
    pub cue_sheet: String,
    pub cue_name: String,
    pub replaced: bool,
    pub replacement_file: Option<String>,
}

#[derive(Debug, Default, Clone)]
struct PlayerState {
    acb_hn: usize,
    cue_sheet: Option<String>,
    cue_name: Option<String>,
    cue_id: Option<i32>,
    logical_volume: f32,
    start_time_ms: i64,
    fade_in_ms: u32,
    fade_out_ms: u32,
    loop_hint: Option<bool>,
    category_name: Option<String>,
    category_id: Option<i32>,
    paused: bool,
    is_replaced: bool,
}

impl PlayerState {
    fn new() -> Self {
        Self {
            logical_volume: 1.0,
            ..Default::default()
        }
    }
}

static ACB_INFO: Lazy<Mutex<HashMap<usize, AcbRuntimeInfo>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));
static PLAYERS: Lazy<Mutex<HashMap<usize, PlayerState>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));
static OBSERVED_CATEGORY_NAMES: Lazy<Mutex<HashSet<String>>> =
    Lazy::new(|| Mutex::new(HashSet::new()));
static OBSERVED_MAP: Lazy<Mutex<HashMap<(String, String), ObservedCue>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));
static RECENT_OBSERVED: Lazy<Mutex<VecDeque<ObservedCue>>> =
    Lazy::new(|| Mutex::new(VecDeque::with_capacity(64)));
static NOW_PLAYING: Lazy<Mutex<Option<NowPlayingInfo>>> =
    Lazy::new(|| Mutex::new(None));
static SYNC_THREAD_STARTED: AtomicBool = AtomicBool::new(false);

// Helper functions inside cri_ware_unity.dll (not hooked)
static FN_ACB_GET_CUE_NAME_BY_ID: AtomicUsize = AtomicUsize::new(0);
static FN_ACB_GET_CUE_NAME_BY_INDEX: AtomicUsize = AtomicUsize::new(0);
static FN_PB_IS_PAUSED: AtomicUsize = AtomicUsize::new(0);
static FN_CAT_GET_VOL_ID: AtomicUsize = AtomicUsize::new(0);
static FN_CAT_GET_VOL_NAME: AtomicUsize = AtomicUsize::new(0);
static FN_CAT_IS_MUTED_ID: AtomicUsize = AtomicUsize::new(0);
static FN_CAT_IS_MUTED_NAME: AtomicUsize = AtomicUsize::new(0);
static FN_CAT_IS_PAUSED_ID: AtomicUsize = AtomicUsize::new(0);
static FN_CAT_IS_PAUSED_NAME: AtomicUsize = AtomicUsize::new(0);

// Original trampolines from Hachimi Interceptor
static ORIG_LOAD_ACB_FILE: AtomicUsize = AtomicUsize::new(0);
static ORIG_LOAD_ACB_DATA: AtomicUsize = AtomicUsize::new(0);
static ORIG_ACB_RELEASE: AtomicUsize = AtomicUsize::new(0);
static ORIG_SET_CUE_NAME: AtomicUsize = AtomicUsize::new(0);
static ORIG_SET_CUE_ID: AtomicUsize = AtomicUsize::new(0);
static ORIG_SET_CUE_INDEX: AtomicUsize = AtomicUsize::new(0);
static ORIG_SET_DATA: AtomicUsize = AtomicUsize::new(0);
static ORIG_SET_FILE: AtomicUsize = AtomicUsize::new(0);
static ORIG_SET_START_TIME: AtomicUsize = AtomicUsize::new(0);
static ORIG_SET_VOLUME: AtomicUsize = AtomicUsize::new(0);
static ORIG_SET_FADE_IN: AtomicUsize = AtomicUsize::new(0);
static ORIG_SET_FADE_OUT: AtomicUsize = AtomicUsize::new(0);
static ORIG_LOOP: AtomicUsize = AtomicUsize::new(0);
static ORIG_SET_CATEGORY_BY_NAME: AtomicUsize = AtomicUsize::new(0);
static ORIG_SET_CATEGORY_BY_ID: AtomicUsize = AtomicUsize::new(0);
static ORIG_START: AtomicUsize = AtomicUsize::new(0);
static ORIG_PREPARE: AtomicUsize = AtomicUsize::new(0);
static ORIG_STOP: AtomicUsize = AtomicUsize::new(0);
static ORIG_STOP_NO_REL: AtomicUsize = AtomicUsize::new(0);
static ORIG_STOP_ALL_PLAYERS: AtomicUsize = AtomicUsize::new(0);
static ORIG_PAUSE: AtomicUsize = AtomicUsize::new(0);
static ORIG_RESUME: AtomicUsize = AtomicUsize::new(0);
static ORIG_DESTROY: AtomicUsize = AtomicUsize::new(0);
static ORIG_PB_STOP: AtomicUsize = AtomicUsize::new(0);
static ORIG_PB_STOP_NO_REL: AtomicUsize = AtomicUsize::new(0);
static ORIG_PB_PAUSE: AtomicUsize = AtomicUsize::new(0);
static ORIG_PB_RESUME: AtomicUsize = AtomicUsize::new(0);
static ORIG_CAT_SET_VOL_NAME: AtomicUsize = AtomicUsize::new(0);
static ORIG_CAT_SET_VOL_ID: AtomicUsize = AtomicUsize::new(0);
static ORIG_CAT_MUTE_NAME: AtomicUsize = AtomicUsize::new(0);
static ORIG_CAT_MUTE_ID: AtomicUsize = AtomicUsize::new(0);
static ORIG_CAT_PAUSE_NAME: AtomicUsize = AtomicUsize::new(0);
static ORIG_CAT_PAUSE_ID: AtomicUsize = AtomicUsize::new(0);
static ORIG_CAT_STOP_NAME: AtomicUsize = AtomicUsize::new(0);
static ORIG_CAT_STOP_ID: AtomicUsize = AtomicUsize::new(0);
static ORIG_CAT_STOP_NO_REL_NAME: AtomicUsize = AtomicUsize::new(0);
static ORIG_CAT_STOP_NO_REL_ID: AtomicUsize = AtomicUsize::new(0);
static ORIG_CAT_SOLO_NAME: AtomicUsize = AtomicUsize::new(0);
static ORIG_CAT_SOLO_ID: AtomicUsize = AtomicUsize::new(0);
static ORIG_ASR_SET_BUS_VOL_NAME: AtomicUsize = AtomicUsize::new(0);
static ORIG_ASR_SET_BUS_VOL_ID: AtomicUsize = AtomicUsize::new(0);
static ORIG_ASR_PAUSE_OUTPUT: AtomicUsize = AtomicUsize::new(0);
static ORIG_LISTENER_SET_PAUSE: AtomicUsize = AtomicUsize::new(0);
static ORIG_LISTENER_SET_VOLUME: AtomicUsize = AtomicUsize::new(0);
static ORIG_AM_VOLUME_UPDATE_IMPL: AtomicUsize = AtomicUsize::new(0);
static ORIG_AM_APPLY_VOLUME_SETTINGS: AtomicUsize = AtomicUsize::new(0);

unsafe fn cstr_opt(ptr: *const c_char) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    CStr::from_ptr(ptr).to_str().ok().map(|s| s.to_owned())
}

const MAX_ACB_RUNTIME_READ: usize = 2 * 1024 * 1024;

fn read_acb_info_from_file(path_str: &str) -> Option<AcbRuntimeInfo> {
    let p = Path::new(path_str);
    if p.is_file() {
        if let Ok(mut f) = File::open(p) {
            let mut buf = Vec::new();
            if f.by_ref()
                .take(MAX_ACB_RUNTIME_READ as u64)
                .read_to_end(&mut buf)
                .is_ok()
            {
                if let Some(mut info) = extract_acb_runtime_info(&buf) {
                    if info.cue_sheet_name.is_empty() {
                        if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                            info.cue_sheet_name = stem.to_owned();
                        }
                    }
                    return Some(info);
                }
            }
        }
    }
    p.file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .map(|stem| AcbRuntimeInfo {
            cue_sheet_name: stem.to_owned(),
            ..Default::default()
        })
}

fn lookup_acb_name(acb_hn: *mut c_void) -> Option<String> {
    if acb_hn.is_null() {
        return None;
    }
    ACB_INFO
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&(acb_hn as usize))
        .map(|info| info.cue_sheet_name.clone())
        .filter(|s| !s.is_empty())
}

fn lookup_acb_categories(
    acb_hn: usize,
    cue_name: Option<&str>,
    cue_id: Option<i32>,
) -> Vec<i32> {
    if acb_hn == 0 {
        return Vec::new();
    }
    let map = ACB_INFO.lock().unwrap_or_else(|e| e.into_inner());
    let Some(info) = map.get(&acb_hn) else {
        return Vec::new();
    };
    if let Some(name) = cue_name {
        if let Some(cats) = info.cue_categories_by_name.get(name) {
            return cats.clone();
        }
    }
    if let Some(id) = cue_id {
        if let Some(cats) = info.cue_categories_by_id.get(&id) {
            return cats.clone();
        }
    }
    Vec::new()
}

fn record_observed_category_name(name: &str) {
    if !name.is_empty() {
        OBSERVED_CATEGORY_NAMES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(name.to_owned());
    }
}

unsafe fn query_and_sync_category_id(id: i32) {
    let eng = AudioEngine::global();
    let vol_fn_addr = FN_CAT_GET_VOL_ID.load(Ordering::Relaxed);
    if vol_fn_addr != 0 {
        let f: unsafe extern "C" fn(i32) -> f32 = std::mem::transmute(vol_fn_addr);
        let vol = f(id);
        if vol.is_finite() {
            eng.set_category_volume_by_id(id, vol);
        }
    }
    let mute_fn_addr = FN_CAT_IS_MUTED_ID.load(Ordering::Relaxed);
    if mute_fn_addr != 0 {
        let f: unsafe extern "C" fn(i32) -> i32 = std::mem::transmute(mute_fn_addr);
        eng.set_category_mute_by_id(id, (f(id) & 0xFF) != 0);
    }
    let pause_fn_addr = FN_CAT_IS_PAUSED_ID.load(Ordering::Relaxed);
    if pause_fn_addr != 0 {
        let f: unsafe extern "C" fn(i32) -> i32 = std::mem::transmute(pause_fn_addr);
        eng.set_category_pause_by_id(id, (f(id) & 0xFF) != 0);
    }
}

unsafe fn query_and_sync_category_name(name: &str) {
    if name.is_empty() {
        return;
    }
    let cname = sanitize_cstring(name);
    let eng = AudioEngine::global();
    let vol_fn_addr = FN_CAT_GET_VOL_NAME.load(Ordering::Relaxed);
    if vol_fn_addr != 0 {
        let f: unsafe extern "C" fn(*const c_char) -> f32 = std::mem::transmute(vol_fn_addr);
        let vol = f(cname.as_ptr());
        if vol.is_finite() {
            eng.set_category_volume_by_name(name, vol);
        }
    }
    let mute_fn_addr = FN_CAT_IS_MUTED_NAME.load(Ordering::Relaxed);
    if mute_fn_addr != 0 {
        let f: unsafe extern "C" fn(*const c_char) -> i32 = std::mem::transmute(mute_fn_addr);
        eng.set_category_mute_by_name(name, (f(cname.as_ptr()) & 0xFF) != 0);
    }
    let pause_fn_addr = FN_CAT_IS_PAUSED_NAME.load(Ordering::Relaxed);
    if pause_fn_addr != 0 {
        let f: unsafe extern "C" fn(*const c_char) -> i32 = std::mem::transmute(pause_fn_addr);
        eng.set_category_pause_by_name(name, (f(cname.as_ptr()) & 0xFF) != 0);
    }
}

fn record_observed_cue(
    cue_sheet: Option<&str>,
    cue_name: Option<&str>,
    cue_id: Option<i32>,
    replaced: bool,
    replacement_file: Option<String>,
) {
    let sheet = cue_sheet.unwrap_or("").to_owned();
    let name = cue_name.unwrap_or("").to_owned();
    if sheet.is_empty() && name.is_empty() {
        return;
    }

    {
        let mut np = NOW_PLAYING.lock().unwrap_or_else(|e| e.into_inner());
        *np = Some(NowPlayingInfo {
            cue_sheet: sheet.clone(),
            cue_name: name.clone(),
            replaced,
            replacement_file,
        });
    }

    let entry_copy = {
        let mut map = OBSERVED_MAP.lock().unwrap_or_else(|e| e.into_inner());
        let key = (sheet.clone(), name.clone());
        if map.len() < 2000 || map.contains_key(&key) {
            let entry = map.entry(key).or_insert_with(|| ObservedCue {
                cue_sheet: sheet.clone(),
                cue_name: name.clone(),
                cue_id,
                replaced,
                play_count: 0,
            });
            entry.play_count += 1;
            entry.replaced = replaced;
            if entry.cue_id.is_none() {
                entry.cue_id = cue_id;
            }
            Some(entry.clone())
        } else {
            None
        }
    };

    if let Some(entry) = entry_copy {
        let mut recent = RECENT_OBSERVED.lock().unwrap_or_else(|e| e.into_inner());
        recent.retain(|r| !(r.cue_sheet == entry.cue_sheet && r.cue_name == entry.cue_name));
        recent.push_front(entry);
        while recent.len() > 40 {
            recent.pop_back();
        }
    }
}

/// Returns `true` when the cue belongs to BGM/Live music rather than voices or SFX.
pub fn is_bgm_or_live_cue(
    cue_sheet: Option<&str>,
    cue_name: Option<&str>,
    category_name: Option<&str>,
) -> bool {
    let starts_music = |s: &str| {
        let lower = s.to_ascii_lowercase();
        lower.starts_with("snd_bgm") || lower.starts_with("bgm_")
    };
    let starts_non_music = |s: &str| {
        let lower = s.to_ascii_lowercase();
        lower.starts_with("snd_sfx")
            || lower.starts_with("snd_voi")
            || lower.starts_with("snd_se")
            || lower.starts_with("sfx_")
            || lower.starts_with("voi_")
    };

    if cue_sheet.is_some_and(starts_music) || cue_name.is_some_and(starts_music) {
        return true;
    }
    if cue_sheet.is_some_and(starts_non_music) || cue_name.is_some_and(starts_non_music) {
        return false;
    }
    if let Some(cat) = category_name {
        let lower = cat.to_ascii_lowercase();
        if lower.contains("bgm") || lower.contains("live") || lower.contains("music") {
            return true;
        }
    }
    false
}

pub fn now_playing_snapshot() -> Option<NowPlayingInfo> {
    NOW_PLAYING.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

pub fn recent_observed_snapshot(include_all: bool) -> Vec<ObservedCue> {
    RECENT_OBSERVED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .filter(|c| {
            include_all
                || c.replaced
                || is_bgm_or_live_cue(Some(&c.cue_sheet), Some(&c.cue_name), None)
        })
        .cloned()
        .collect()
}

pub fn all_observed_cues_snapshot(include_all: bool) -> Vec<ObservedCue> {
    let mut list: Vec<ObservedCue> = OBSERVED_MAP
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .values()
        .filter(|c| {
            include_all
                || c.replaced
                || is_bgm_or_live_cue(Some(&c.cue_sheet), Some(&c.cue_name), None)
        })
        .cloned()
        .collect();
    list.sort_by(|a, b| {
        a.cue_sheet
            .cmp(&b.cue_sheet)
            .then_with(|| a.cue_name.cmp(&b.cue_name))
    });
    list
}

// ── Hook Implementations ─────────────────────────────────────────────────────

type LoadAcbFileFn = unsafe extern "C" fn(
    *mut c_void,
    *const c_char,
    *mut c_void,
    *const c_char,
    *mut c_void,
    i32,
) -> *mut c_void;

unsafe extern "C" fn hook_load_acb_file(
    acb_binder: *mut c_void,
    acb_path: *const c_char,
    awb_binder: *mut c_void,
    awb_path: *const c_char,
    work: *mut c_void,
    work_size: i32,
) -> *mut c_void {
    let orig: LoadAcbFileFn = std::mem::transmute(ORIG_LOAD_ACB_FILE.load(Ordering::Relaxed));
    let acb_hn = orig(acb_binder, acb_path, awb_binder, awb_path, work, work_size);
    if !acb_hn.is_null() {
        if let Some(path_str) = cstr_opt(acb_path) {
            if let Some(info) = read_acb_info_from_file(&path_str) {
                ACB_INFO
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(acb_hn as usize, info);
            }
        }
    }
    acb_hn
}

type LoadAcbDataFn = unsafe extern "C" fn(
    *const u8,
    i32,
    *mut c_void,
    *const c_char,
    *mut c_void,
    i32,
) -> *mut c_void;

unsafe extern "C" fn hook_load_acb_data(
    acb_data: *const u8,
    acb_data_size: i32,
    awb_binder: *mut c_void,
    awb_path: *const c_char,
    work: *mut c_void,
    work_size: i32,
) -> *mut c_void {
    let orig: LoadAcbDataFn = std::mem::transmute(ORIG_LOAD_ACB_DATA.load(Ordering::Relaxed));
    let acb_hn = orig(
        acb_data,
        acb_data_size,
        awb_binder,
        awb_path,
        work,
        work_size,
    );
    if !acb_hn.is_null() && !acb_data.is_null() && acb_data_size >= 32 {
        let len = (acb_data_size as usize).min(MAX_ACB_RUNTIME_READ);
        let slice = std::slice::from_raw_parts(acb_data, len);
        if let Some(info) = extract_acb_runtime_info(slice) {
            ACB_INFO
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(acb_hn as usize, info);
        }
    }
    acb_hn
}

type AcbReleaseFn = unsafe extern "C" fn(*mut c_void);

unsafe extern "C" fn hook_acb_release(acb_hn: *mut c_void) {
    if !acb_hn.is_null() {
        ACB_INFO
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&(acb_hn as usize));
    }
    let orig: AcbReleaseFn = std::mem::transmute(ORIG_ACB_RELEASE.load(Ordering::Relaxed));
    orig(acb_hn);
}

type SetCueNameFn = unsafe extern "C" fn(*mut c_void, *mut c_void, *const c_char);

unsafe extern "C" fn hook_set_cue_name(
    player: *mut c_void,
    acb_hn: *mut c_void,
    cue_name: *const c_char,
) {
    let orig: SetCueNameFn = std::mem::transmute(ORIG_SET_CUE_NAME.load(Ordering::Relaxed));
    orig(player, acb_hn, cue_name);

    if !player.is_null() {
        let sheet = lookup_acb_name(acb_hn);
        let name = cstr_opt(cue_name);
        let mut players = PLAYERS.lock().unwrap_or_else(|e| e.into_inner());
        let st = players.entry(player as usize).or_insert_with(PlayerState::new);
        st.acb_hn = acb_hn as usize;
        st.cue_sheet = sheet;
        st.cue_name = name;
        st.cue_id = None;
    }
}

type SetCueIdFn = unsafe extern "C" fn(*mut c_void, *mut c_void, i32);

unsafe extern "C" fn hook_set_cue_id(player: *mut c_void, acb_hn: *mut c_void, id: i32) {
    let orig: SetCueIdFn = std::mem::transmute(ORIG_SET_CUE_ID.load(Ordering::Relaxed));
    orig(player, acb_hn, id);

    if !player.is_null() {
        let sheet = lookup_acb_name(acb_hn);
        let name = if !acb_hn.is_null() {
            let fn_addr = FN_ACB_GET_CUE_NAME_BY_ID.load(Ordering::Relaxed);
            if fn_addr != 0 {
                let get_name: unsafe extern "C" fn(*mut c_void, i32) -> *const c_char =
                    std::mem::transmute(fn_addr);
                cstr_opt(get_name(acb_hn, id))
            } else {
                None
            }
        } else {
            None
        };

        let mut players = PLAYERS.lock().unwrap_or_else(|e| e.into_inner());
        let st = players.entry(player as usize).or_insert_with(PlayerState::new);
        st.acb_hn = acb_hn as usize;
        st.cue_sheet = sheet;
        st.cue_name = name;
        st.cue_id = Some(id);
    }
}

type SetCueIndexFn = unsafe extern "C" fn(*mut c_void, *mut c_void, i32);

unsafe extern "C" fn hook_set_cue_index(player: *mut c_void, acb_hn: *mut c_void, index: i32) {
    let orig: SetCueIndexFn = std::mem::transmute(ORIG_SET_CUE_INDEX.load(Ordering::Relaxed));
    orig(player, acb_hn, index);

    if !player.is_null() {
        let sheet = lookup_acb_name(acb_hn);
        let name = if !acb_hn.is_null() {
            let fn_addr = FN_ACB_GET_CUE_NAME_BY_INDEX.load(Ordering::Relaxed);
            if fn_addr != 0 {
                let get_name: unsafe extern "C" fn(*mut c_void, i32) -> *const c_char =
                    std::mem::transmute(fn_addr);
                cstr_opt(get_name(acb_hn, index))
            } else {
                None
            }
        } else {
            None
        };

        let mut players = PLAYERS.lock().unwrap_or_else(|e| e.into_inner());
        let st = players.entry(player as usize).or_insert_with(PlayerState::new);
        st.acb_hn = acb_hn as usize;
        st.cue_sheet = sheet;
        st.cue_name = name;
        st.cue_id = Some(index);
    }
}

type SetDataFn = unsafe extern "C" fn(*mut c_void, *const c_void, i32);

unsafe extern "C" fn hook_set_data(player: *mut c_void, buffer: *const c_void, size: i32) {
    if !player.is_null() {
        let mut players = PLAYERS.lock().unwrap_or_else(|e| e.into_inner());
        let st = players.entry(player as usize).or_insert_with(PlayerState::new);
        st.acb_hn = 0;
        st.cue_sheet = None;
        st.cue_name = None;
        st.cue_id = None;
    }
    let orig: SetDataFn = std::mem::transmute(ORIG_SET_DATA.load(Ordering::Relaxed));
    orig(player, buffer, size);
}

type SetFileFn = unsafe extern "C" fn(*mut c_void, *mut c_void, *const c_char);

unsafe extern "C" fn hook_set_file(
    player: *mut c_void,
    binder: *mut c_void,
    path: *const c_char,
) {
    if !player.is_null() {
        let mut players = PLAYERS.lock().unwrap_or_else(|e| e.into_inner());
        let st = players.entry(player as usize).or_insert_with(PlayerState::new);
        st.acb_hn = 0;
        st.cue_sheet = None;
        st.cue_name = None;
        st.cue_id = None;
    }
    let orig: SetFileFn = std::mem::transmute(ORIG_SET_FILE.load(Ordering::Relaxed));
    orig(player, binder, path);
}

type SetStartTimeFn = unsafe extern "C" fn(*mut c_void, i64);

unsafe extern "C" fn hook_set_start_time(player: *mut c_void, start_time_ms: i64) {
    if !player.is_null() {
        let mut players = PLAYERS.lock().unwrap_or_else(|e| e.into_inner());
        let st = players.entry(player as usize).or_insert_with(PlayerState::new);
        st.start_time_ms = start_time_ms;
    }
    let orig: SetStartTimeFn = std::mem::transmute(ORIG_SET_START_TIME.load(Ordering::Relaxed));
    orig(player, start_time_ms);
}

type SetVolumeFn = unsafe extern "C" fn(*mut c_void, f32);

unsafe extern "C" fn hook_set_volume(player: *mut c_void, volume: f32) {
    let is_replaced = if !player.is_null() {
        let mut players = PLAYERS.lock().unwrap_or_else(|e| e.into_inner());
        let st = players.entry(player as usize).or_insert_with(PlayerState::new);
        st.logical_volume = volume;
        st.is_replaced
    } else {
        false
    };

    AudioEngine::global().set_player_volume(player as usize, volume);

    let orig: SetVolumeFn = std::mem::transmute(ORIG_SET_VOLUME.load(Ordering::Relaxed));
    if is_replaced {
        orig(player, 0.0);
    } else {
        orig(player, volume);
    }
}

type SetFadeTimeFn = unsafe extern "C" fn(*mut c_void, i32);

unsafe extern "C" fn hook_set_fade_in(player: *mut c_void, ms: i32) {
    if !player.is_null() {
        let mut players = PLAYERS.lock().unwrap_or_else(|e| e.into_inner());
        let st = players.entry(player as usize).or_insert_with(PlayerState::new);
        st.fade_in_ms = ms.max(0) as u32;
    }
    let orig: SetFadeTimeFn = std::mem::transmute(ORIG_SET_FADE_IN.load(Ordering::Relaxed));
    orig(player, ms);
}

unsafe extern "C" fn hook_set_fade_out(player: *mut c_void, ms: i32) {
    if !player.is_null() {
        let mut players = PLAYERS.lock().unwrap_or_else(|e| e.into_inner());
        let st = players.entry(player as usize).or_insert_with(PlayerState::new);
        st.fade_out_ms = ms.max(0) as u32;
    }
    let orig: SetFadeTimeFn = std::mem::transmute(ORIG_SET_FADE_OUT.load(Ordering::Relaxed));
    orig(player, ms);
}

type LoopFn = unsafe extern "C" fn(*mut c_void, i32);

unsafe extern "C" fn hook_loop(player: *mut c_void, sw: i32) {
    if !player.is_null() {
        let mut players = PLAYERS.lock().unwrap_or_else(|e| e.into_inner());
        let st = players.entry(player as usize).or_insert_with(PlayerState::new);
        st.loop_hint = Some((sw & 0xFF) != 0);
    }
    let orig: LoopFn = std::mem::transmute(ORIG_LOOP.load(Ordering::Relaxed));
    orig(player, sw);
}

type SetCatByNameFn = unsafe extern "C" fn(*mut c_void, *const c_char);

unsafe extern "C" fn hook_set_category_by_name(player: *mut c_void, name: *const c_char) {
    if !player.is_null() {
        let cat = cstr_opt(name);
        if let Some(ref s) = cat {
            record_observed_category_name(s);
        }
        let mut players = PLAYERS.lock().unwrap_or_else(|e| e.into_inner());
        let st = players.entry(player as usize).or_insert_with(PlayerState::new);
        st.category_name = cat;
    }
    let orig: SetCatByNameFn =
        std::mem::transmute(ORIG_SET_CATEGORY_BY_NAME.load(Ordering::Relaxed));
    orig(player, name);
}

type SetCatByIdFn = unsafe extern "C" fn(*mut c_void, i32);

unsafe extern "C" fn hook_set_category_by_id(player: *mut c_void, id: i32) {
    if !player.is_null() {
        let mut players = PLAYERS.lock().unwrap_or_else(|e| e.into_inner());
        let st = players.entry(player as usize).or_insert_with(PlayerState::new);
        st.category_id = Some(id);
    }
    let orig: SetCatByIdFn = std::mem::transmute(ORIG_SET_CATEGORY_BY_ID.load(Ordering::Relaxed));
    orig(player, id);
}

type StartOrPrepareFn = unsafe extern "C" fn(*mut c_void) -> u32;

unsafe fn handle_start_or_prepare(
    player: *mut c_void,
    orig_addr: usize,
    prepared: bool,
) -> u32 {
    let orig: StartOrPrepareFn = std::mem::transmute(orig_addr);

    if player.is_null() {
        return orig(player);
    }

    let snapshot = {
        let mut players = PLAYERS.lock().unwrap_or_else(|e| e.into_inner());
        let st = players.entry(player as usize).or_insert_with(PlayerState::new);
        let snap = st.clone();
        st.start_time_ms = 0;
        snap
    };

    let reg = config::current();
    let matched = if reg.config.enabled {
        reg.find_track(
            snapshot.cue_sheet.as_deref(),
            snapshot.cue_name.as_deref(),
            snapshot.cue_id,
        )
        .cloned()
    } else {
        None
    };

    let include_all = reg.config.dump_all_sound_categories;
    let is_music = is_bgm_or_live_cue(
        snapshot.cue_sheet.as_deref(),
        snapshot.cue_name.as_deref(),
        snapshot.category_name.as_deref(),
    );

    if include_all || is_music || matched.is_some() {
        if reg.config.log_cues {
            log_info!(
                "CRI {}: sheet={:?} cue={:?} id={:?} -> {}",
                if prepared { "Prepare" } else { "Start" },
                snapshot.cue_sheet.as_deref().unwrap_or(""),
                snapshot.cue_name.as_deref().unwrap_or(""),
                snapshot.cue_id,
                if matched.is_some() { "REPLACED" } else { "original" }
            );
        }

        record_observed_cue(
            snapshot.cue_sheet.as_deref(),
            snapshot.cue_name.as_deref(),
            snapshot.cue_id,
            matched.is_some(),
            matched.as_ref().map(|m| m.file_display.clone()),
        );
    }

    let set_vol_addr = ORIG_SET_VOLUME.load(Ordering::Relaxed);
    if let Some(entry) = matched {
        if set_vol_addr != 0 {
            let set_vol: SetVolumeFn = std::mem::transmute(set_vol_addr);
            set_vol(player, 0.0);
        }
        {
            let mut players = PLAYERS.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(st) = players.get_mut(&(player as usize)) {
                st.is_replaced = true;
            }
        }

        let playback_id = orig(player);
        let label = match (&snapshot.cue_sheet, &snapshot.cue_name) {
            (Some(s), Some(n)) if !s.is_empty() && !n.is_empty() => format!("{s}/{n}"),
            (_, Some(n)) if !n.is_empty() => n.clone(),
            (Some(s), _) => s.clone(),
            _ => entry.key.clone(),
        };

        let default_loop = snapshot.loop_hint.unwrap_or(true);

        let mut category_ids = Vec::new();
        if let Some(id) = snapshot.category_id {
            category_ids.push(id);
        }
        for baked_id in lookup_acb_categories(
            snapshot.acb_hn,
            snapshot.cue_name.as_deref(),
            snapshot.cue_id,
        ) {
            if !category_ids.contains(&baked_id) {
                category_ids.push(baked_id);
            }
        }
        for &cat_id in &category_ids {
            query_and_sync_category_id(cat_id);
        }

        let category_names = if let Some(name) = snapshot.category_name {
            if !name.is_empty() {
                vec![name]
            } else {
                vec![infer_category_name(
                    snapshot.cue_sheet.as_deref(),
                    snapshot.cue_name.as_deref(),
                )]
            }
        } else {
            vec![infer_category_name(
                snapshot.cue_sheet.as_deref(),
                snapshot.cue_name.as_deref(),
            )]
        };

        let game_option_category = infer_game_option_category(
            snapshot.cue_sheet.as_deref(),
            snapshot.cue_name.as_deref(),
        );

        AudioEngine::global().start_or_prepare_voice(
            player as usize,
            playback_id,
            label,
            entry.file_path,
            entry.loop_spec,
            default_loop,
            snapshot.start_time_ms,
            entry.volume,
            snapshot.logical_volume,
            category_names,
            category_ids,
            game_option_category,
            snapshot.paused,
            prepared,
            snapshot.fade_in_ms,
            reg.config.default_fade_ms,
        );
        playback_id
    } else {
        if snapshot.is_replaced {
            if set_vol_addr != 0 {
                let set_vol: SetVolumeFn = std::mem::transmute(set_vol_addr);
                set_vol(player, snapshot.logical_volume);
            }
            let mut players = PLAYERS.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(st) = players.get_mut(&(player as usize)) {
                st.is_replaced = false;
            }
            AudioEngine::global().stop_player(player as usize, 0);
        }
        orig(player)
    }
}

fn infer_category_name(cue_sheet: Option<&str>, cue_name: Option<&str>) -> String {
    let sheet_lower = cue_sheet.unwrap_or("").to_ascii_lowercase();
    let name_lower = cue_name.unwrap_or("").to_ascii_lowercase();
    if sheet_lower.contains("live") || name_lower.contains("live") {
        "live".to_owned()
    } else {
        "bgm".to_owned()
    }
}

fn infer_game_option_category(cue_sheet: Option<&str>, cue_name: Option<&str>) -> usize {
    let sheet_lower = cue_sheet.unwrap_or("").to_ascii_lowercase();
    let name_lower = cue_name.unwrap_or("").to_ascii_lowercase();
    if sheet_lower.contains("_live_")
        || name_lower.contains("_live_")
        || sheet_lower.starts_with("live_")
        || name_lower.starts_with("live_")
    {
        GAME_CAT_LIVE
    } else if sheet_lower.starts_with("snd_sfx")
        || sheet_lower.starts_with("snd_se")
        || name_lower.starts_with("snd_sfx")
        || name_lower.starts_with("snd_se")
    {
        GAME_CAT_SE
    } else if sheet_lower.starts_with("snd_voi") || name_lower.starts_with("snd_voi") {
        GAME_CAT_VOICE
    } else {
        GAME_CAT_BGM
    }
}

unsafe extern "C" fn hook_start(player: *mut c_void) -> u32 {
    handle_start_or_prepare(player, ORIG_START.load(Ordering::Relaxed), false)
}

unsafe extern "C" fn hook_prepare(player: *mut c_void) -> u32 {
    handle_start_or_prepare(player, ORIG_PREPARE.load(Ordering::Relaxed), true)
}

type PlayerVoidFn = unsafe extern "C" fn(*mut c_void);

unsafe extern "C" fn hook_stop(player: *mut c_void) {
    if !player.is_null() {
        let fade_ms = {
            let players = PLAYERS.lock().unwrap_or_else(|e| e.into_inner());
            players
                .get(&(player as usize))
                .map(|st| st.fade_out_ms)
                .filter(|&ms| ms > 0)
                .unwrap_or_else(|| config::current().config.default_fade_ms)
        };
        AudioEngine::global().stop_player(player as usize, fade_ms);
    }
    let orig: PlayerVoidFn = std::mem::transmute(ORIG_STOP.load(Ordering::Relaxed));
    orig(player);
}

unsafe extern "C" fn hook_stop_without_release_time(player: *mut c_void) {
    if !player.is_null() {
        AudioEngine::global().stop_player(player as usize, 0);
    }
    let orig: PlayerVoidFn = std::mem::transmute(ORIG_STOP_NO_REL.load(Ordering::Relaxed));
    orig(player);
}

unsafe extern "C" fn hook_stop_all_players() {
    AudioEngine::global().stop_all(0);
    let orig: unsafe extern "C" fn() =
        std::mem::transmute(ORIG_STOP_ALL_PLAYERS.load(Ordering::Relaxed));
    orig();
}

type PlayerIntFn = unsafe extern "C" fn(*mut c_void, i32);

unsafe extern "C" fn hook_pause(player: *mut c_void, sw: i32) {
    let paused = (sw & 0xFF) != 0;
    if !player.is_null() {
        {
            let mut players = PLAYERS.lock().unwrap_or_else(|e| e.into_inner());
            let st = players.entry(player as usize).or_insert_with(PlayerState::new);
            st.paused = paused;
        }
        AudioEngine::global().pause_player(player as usize, paused);
    }
    let orig: PlayerIntFn = std::mem::transmute(ORIG_PAUSE.load(Ordering::Relaxed));
    orig(player, sw);
}

unsafe extern "C" fn hook_resume(player: *mut c_void, mode: i32) {
    if !player.is_null() {
        {
            let mut players = PLAYERS.lock().unwrap_or_else(|e| e.into_inner());
            let st = players.entry(player as usize).or_insert_with(PlayerState::new);
            st.paused = false;
        }
        AudioEngine::global().resume_player(player as usize);
    }
    let orig: PlayerIntFn = std::mem::transmute(ORIG_RESUME.load(Ordering::Relaxed));
    orig(player, mode);
}

unsafe extern "C" fn hook_destroy(player: *mut c_void) {
    if !player.is_null() {
        PLAYERS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&(player as usize));
        AudioEngine::global().destroy_player(player as usize);
    }
    let orig: PlayerVoidFn = std::mem::transmute(ORIG_DESTROY.load(Ordering::Relaxed));
    orig(player);
}

type PlaybackVoidFn = unsafe extern "C" fn(u32);

unsafe extern "C" fn hook_pb_stop(playback_id: u32) {
    let fade_ms = config::current().config.default_fade_ms;
    AudioEngine::global().stop_playback(playback_id, fade_ms);
    let orig: PlaybackVoidFn = std::mem::transmute(ORIG_PB_STOP.load(Ordering::Relaxed));
    orig(playback_id);
}

unsafe extern "C" fn hook_pb_stop_no_rel(playback_id: u32) {
    AudioEngine::global().stop_playback(playback_id, 0);
    let orig: PlaybackVoidFn = std::mem::transmute(ORIG_PB_STOP_NO_REL.load(Ordering::Relaxed));
    orig(playback_id);
}

type PlaybackIntFn = unsafe extern "C" fn(u32, i32);

unsafe extern "C" fn hook_pb_pause(playback_id: u32, sw: i32) {
    AudioEngine::global().pause_playback(playback_id, (sw & 0xFF) != 0);
    let orig: PlaybackIntFn = std::mem::transmute(ORIG_PB_PAUSE.load(Ordering::Relaxed));
    orig(playback_id, sw);
}

unsafe extern "C" fn hook_pb_resume(playback_id: u32, mode: i32) {
    AudioEngine::global().resume_playback(playback_id);
    let orig: PlaybackIntFn = std::mem::transmute(ORIG_PB_RESUME.load(Ordering::Relaxed));
    orig(playback_id, mode);
}

type CatVolNameFn = unsafe extern "C" fn(*const c_char, f32);

unsafe extern "C" fn hook_cat_set_vol_name(name: *const c_char, volume: f32) {
    if let Some(s) = cstr_opt(name) {
        record_observed_category_name(&s);
        AudioEngine::global().set_category_volume_by_name(&s, volume);
    }
    let orig: CatVolNameFn = std::mem::transmute(ORIG_CAT_SET_VOL_NAME.load(Ordering::Relaxed));
    orig(name, volume);
}

type CatVolIdFn = unsafe extern "C" fn(i32, f32);

unsafe extern "C" fn hook_cat_set_vol_id(id: i32, volume: f32) {
    AudioEngine::global().set_category_volume_by_id(id, volume);
    let orig: CatVolIdFn = std::mem::transmute(ORIG_CAT_SET_VOL_ID.load(Ordering::Relaxed));
    orig(id, volume);
}

type CatBoolNameFn = unsafe extern "C" fn(*const c_char, i32);

unsafe extern "C" fn hook_cat_mute_name(name: *const c_char, mute: i32) {
    if let Some(s) = cstr_opt(name) {
        record_observed_category_name(&s);
        AudioEngine::global().set_category_mute_by_name(&s, (mute & 0xFF) != 0);
    }
    let orig: CatBoolNameFn = std::mem::transmute(ORIG_CAT_MUTE_NAME.load(Ordering::Relaxed));
    orig(name, mute);
}

type CatBoolIdFn = unsafe extern "C" fn(i32, i32);

unsafe extern "C" fn hook_cat_mute_id(id: i32, mute: i32) {
    AudioEngine::global().set_category_mute_by_id(id, (mute & 0xFF) != 0);
    let orig: CatBoolIdFn = std::mem::transmute(ORIG_CAT_MUTE_ID.load(Ordering::Relaxed));
    orig(id, mute);
}

unsafe extern "C" fn hook_cat_pause_name(name: *const c_char, sw: i32) {
    if let Some(s) = cstr_opt(name) {
        record_observed_category_name(&s);
        AudioEngine::global().set_category_pause_by_name(&s, (sw & 0xFF) != 0);
    }
    let orig: CatBoolNameFn = std::mem::transmute(ORIG_CAT_PAUSE_NAME.load(Ordering::Relaxed));
    orig(name, sw);
}

unsafe extern "C" fn hook_cat_pause_id(id: i32, sw: i32) {
    AudioEngine::global().set_category_pause_by_id(id, (sw & 0xFF) != 0);
    let orig: CatBoolIdFn = std::mem::transmute(ORIG_CAT_PAUSE_ID.load(Ordering::Relaxed));
    orig(id, sw);
}

type CatNameFn = unsafe extern "C" fn(*const c_char);
type CatIdFn = unsafe extern "C" fn(i32);

unsafe extern "C" fn hook_cat_stop_name(name: *const c_char) {
    if let Some(s) = cstr_opt(name) {
        record_observed_category_name(&s);
        let fade_ms = config::current().config.default_fade_ms;
        AudioEngine::global().stop_by_category_name(&s, fade_ms);
    }
    let orig: CatNameFn = std::mem::transmute(ORIG_CAT_STOP_NAME.load(Ordering::Relaxed));
    orig(name);
}

unsafe extern "C" fn hook_cat_stop_id(id: i32) {
    let fade_ms = config::current().config.default_fade_ms;
    AudioEngine::global().stop_by_category_id(id, fade_ms);
    let orig: CatIdFn = std::mem::transmute(ORIG_CAT_STOP_ID.load(Ordering::Relaxed));
    orig(id);
}

unsafe extern "C" fn hook_cat_stop_no_rel_name(name: *const c_char) {
    if let Some(s) = cstr_opt(name) {
        record_observed_category_name(&s);
        AudioEngine::global().stop_by_category_name(&s, 0);
    }
    let orig: CatNameFn =
        std::mem::transmute(ORIG_CAT_STOP_NO_REL_NAME.load(Ordering::Relaxed));
    orig(name);
}

unsafe extern "C" fn hook_cat_stop_no_rel_id(id: i32) {
    AudioEngine::global().stop_by_category_id(id, 0);
    let orig: CatIdFn = std::mem::transmute(ORIG_CAT_STOP_NO_REL_ID.load(Ordering::Relaxed));
    orig(id);
}

type CatSoloNameFn = unsafe extern "C" fn(*const c_char, i32, f32);
type CatSoloIdFn = unsafe extern "C" fn(i32, i32, f32);

unsafe extern "C" fn hook_cat_solo_name(name: *const c_char, sw: i32, mute_volume: f32) {
    if let Some(s) = cstr_opt(name) {
        record_observed_category_name(&s);
        AudioEngine::global().set_category_solo_by_name(&s, (sw & 0xFF) != 0, mute_volume);
    }
    let orig: CatSoloNameFn = std::mem::transmute(ORIG_CAT_SOLO_NAME.load(Ordering::Relaxed));
    orig(name, sw, mute_volume);
}

unsafe extern "C" fn hook_cat_solo_id(id: i32, sw: i32, mute_volume: f32) {
    AudioEngine::global().set_category_solo_by_id(id, (sw & 0xFF) != 0, mute_volume);
    let orig: CatSoloIdFn = std::mem::transmute(ORIG_CAT_SOLO_ID.load(Ordering::Relaxed));
    orig(id, sw, mute_volume);
}

unsafe extern "C" fn hook_asr_set_bus_vol_name(name: *const c_char, volume: f32) {
    if let Some(s) = cstr_opt(name) {
        let lower = s.to_ascii_lowercase();
        if lower == "masterout" || lower == "master" {
            AudioEngine::global().set_global_bus_volume(volume);
        }
    }
    let orig: CatVolNameFn =
        std::mem::transmute(ORIG_ASR_SET_BUS_VOL_NAME.load(Ordering::Relaxed));
    orig(name, volume);
}

unsafe extern "C" fn hook_asr_set_bus_vol_id(bus_no: i32, volume: f32) {
    if bus_no == 0 {
        AudioEngine::global().set_global_bus_volume(volume);
    }
    let orig: CatVolIdFn = std::mem::transmute(ORIG_ASR_SET_BUS_VOL_ID.load(Ordering::Relaxed));
    orig(bus_no, volume);
}

type ListenerSetPauseFn = unsafe extern "C" fn(bool);
type ListenerSetVolumeFn = unsafe extern "C" fn(f32);

unsafe extern "C" fn hook_listener_set_pause(paused: bool) {
    AudioEngine::global().set_global_listener_paused(paused);
    let orig: ListenerSetPauseFn =
        std::mem::transmute(ORIG_LISTENER_SET_PAUSE.load(Ordering::Relaxed));
    orig(paused);
}

unsafe extern "C" fn hook_listener_set_volume(volume: f32) {
    AudioEngine::global().set_global_listener_volume(volume);
    let orig: ListenerSetVolumeFn =
        std::mem::transmute(ORIG_LISTENER_SET_VOLUME.load(Ordering::Relaxed));
    orig(volume);
}

fn start_sync_thread() {
    if SYNC_THREAD_STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    std::thread::Builder::new()
        .name("hachimi_music_cri_sync".to_owned())
        .spawn(|| loop {
            std::thread::sleep(std::time::Duration::from_millis(50));
            let eng = AudioEngine::global();
            if !eng.has_active_voices() {
                continue;
            }

            let (playbacks, cat_ids) = eng.active_sync_targets();
            let pb_is_paused_addr = FN_PB_IS_PAUSED.load(Ordering::Relaxed);
            if pb_is_paused_addr != 0 {
                let pb_is_paused: unsafe extern "C" fn(u32) -> i32 =
                    unsafe { std::mem::transmute(pb_is_paused_addr) };
                for pb_id in playbacks {
                    let paused = unsafe { (pb_is_paused(pb_id) & 0xFF) != 0 };
                    eng.sync_cri_playback_paused(pb_id, paused);
                }
            }

            for cat_id in cat_ids {
                unsafe {
                    query_and_sync_category_id(cat_id);
                }
            }

            let observed_names: Vec<String> = OBSERVED_CATEGORY_NAMES
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .cloned()
                .collect();
            for name in observed_names {
                unsafe {
                    query_and_sync_category_name(&name);
                }
            }
        })
        .ok();
}

type AsrPauseFn = unsafe extern "C" fn(i32);

unsafe extern "C" fn hook_asr_pause_output(sw: i32) {
    AudioEngine::global().set_global_listener_paused((sw & 0xFF) != 0);
    let orig: AsrPauseFn = std::mem::transmute(ORIG_ASR_PAUSE_OUTPUT.load(Ordering::Relaxed));
    orig(sw);
}

type VolumeUpdateImplFn = unsafe extern "C" fn(
    this: *mut Il2CppObject,
    category_type: i32,
    volume: f32,
    is_mute: u8,
    bus_param_set_list: *mut Il2CppObject,
    method: *const c_void,
);

unsafe extern "C" fn hook_am_volume_update_impl(
    this: *mut Il2CppObject,
    category_type: i32,
    volume: f32,
    is_mute: u8,
    bus_param_set_list: *mut Il2CppObject,
    method: *const c_void,
) {
    if (0..GAME_CAT_COUNT as i32).contains(&category_type) && volume.is_finite() {
        let muted = is_mute != 0;
        AudioEngine::global().set_game_option_volume(category_type as usize, volume, muted);
        log_debug!(
            "AudioManager::VolumeUpdateImpl cat={} vol={:.3} mute={}",
            category_type,
            volume,
            muted
        );
    }
    let orig: VolumeUpdateImplFn =
        std::mem::transmute(ORIG_AM_VOLUME_UPDATE_IMPL.load(Ordering::Relaxed));
    orig(
        this,
        category_type,
        volume,
        is_mute,
        bus_param_set_list,
        method,
    );
}

type ApplyVolumeSettingsFn =
    unsafe extern "C" fn(this: *mut Il2CppObject, method: *const c_void);

unsafe extern "C" fn hook_am_apply_volume_settings(
    this: *mut Il2CppObject,
    method: *const c_void,
) {
    let orig: ApplyVolumeSettingsFn =
        std::mem::transmute(ORIG_AM_APPLY_VOLUME_SETTINGS.load(Ordering::Relaxed));
    orig(this, method);
    sync_game_volumes_on_main_thread();
}

/// Queries initial in-game option volumes from `Gallop.AudioManager::GetVolume(Category)`
/// on the Unity main thread.
pub fn sync_game_volumes_on_main_thread() {
    let Some(api) = hachimi_api::get() else {
        return;
    };
    let (Some(get_method), Some(unbox)) = (api.il2cpp_get_method, api.il2cpp_unbox) else {
        return;
    };

    unsafe {
        let image = (api.il2cpp_get_assembly_image)(c"umamusume.dll".as_ptr());
        if image.is_null() {
            return;
        }
        let klass = (api.il2cpp_get_class)(image, c"Gallop".as_ptr(), c"AudioManager".as_ptr());
        if klass.is_null() {
            return;
        }
        let method = get_method(klass, c"GetVolume".as_ptr(), 1);
        if method.is_null() {
            return;
        }

        let mut bgm_vol = 1.0f32;
        let mut live_vol = 1.0f32;
        for cat in 0..(GAME_CAT_COUNT as i32) {
            let mut cat_arg = cat;
            let mut params: [*mut c_void; 1] = [&mut cat_arg as *mut i32 as *mut c_void];
            if let Ok(ret) =
                hachimi_api::runtime_invoke(method, std::ptr::null_mut(), params.as_mut_ptr())
            {
                if !ret.is_null() {
                    let val_ptr = unbox(ret) as *const f32;
                    if !val_ptr.is_null() {
                        let vol = *val_ptr;
                        if vol.is_finite() && (0.0..=2.0).contains(&vol) {
                            AudioEngine::global().set_game_option_volume(
                                cat as usize,
                                vol,
                                vol <= 0.0001,
                            );
                            if cat as usize == GAME_CAT_BGM {
                                bgm_vol = vol;
                            } else if cat as usize == GAME_CAT_LIVE {
                                live_vol = vol;
                            }
                        }
                    }
                }
            }
        }
        log_info!(
            "Synced game audio volumes: BGM={:.2}, LIVE={:.2}",
            bgm_vol,
            live_vol
        );
    }
}

unsafe fn install_gallop_audio_hooks() -> u32 {
    let Some(api) = hachimi_api::get() else {
        return 0;
    };
    let image = (api.il2cpp_get_assembly_image)(c"umamusume.dll".as_ptr());
    if image.is_null() {
        return 0;
    }
    let klass = (api.il2cpp_get_class)(image, c"Gallop".as_ptr(), c"AudioManager".as_ptr());
    if klass.is_null() {
        return 0;
    }

    let mut installed = 0u32;
    let vol_update_addr =
        (api.il2cpp_get_method_addr)(klass, c"VolumeUpdateImpl".as_ptr(), 4) as usize;
    if vol_update_addr != 0 {
        if let Some(trampoline) = hook_addr(
            vol_update_addr,
            hook_am_volume_update_impl as *const () as usize,
        ) {
            ORIG_AM_VOLUME_UPDATE_IMPL.store(trampoline, Ordering::Release);
            installed += 1;
        }
    }
    let apply_addr =
        (api.il2cpp_get_method_addr)(klass, c"ApplyVolumeSettings".as_ptr(), 0) as usize;
    if apply_addr != 0 {
        if let Some(trampoline) = hook_addr(
            apply_addr,
            hook_am_apply_volume_settings as *const () as usize,
        ) {
            ORIG_AM_APPLY_VOLUME_SETTINGS.store(trampoline, Ordering::Release);
            installed += 1;
        }
    }
    installed
}

unsafe fn install_audio_listener_hooks() -> u32 {
    let Some(api) = hachimi_api::get() else {
        return 0;
    };
    let image = (api.il2cpp_get_assembly_image)(c"UnityEngine.AudioModule.dll".as_ptr());
    if image.is_null() {
        return 0;
    }
    let klass = (api.il2cpp_get_class)(
        image,
        c"UnityEngine".as_ptr(),
        c"AudioListener".as_ptr(),
    );
    if klass.is_null() {
        return 0;
    }

    let mut installed = 0u32;
    let set_pause_addr = (api.il2cpp_get_method_addr)(klass, c"set_pause".as_ptr(), 1) as usize;
    if set_pause_addr != 0 {
        if let Some(trampoline) = hook_addr(set_pause_addr, hook_listener_set_pause as *const () as usize) {
            ORIG_LISTENER_SET_PAUSE.store(trampoline, Ordering::Release);
            installed += 1;
        }
    }
    let set_vol_addr = (api.il2cpp_get_method_addr)(klass, c"set_volume".as_ptr(), 1) as usize;
    if set_vol_addr != 0 {
        if let Some(trampoline) = hook_addr(set_vol_addr, hook_listener_set_volume as *const () as usize) {
            ORIG_LISTENER_SET_VOLUME.store(trampoline, Ordering::Release);
            installed += 1;
        }
    }
    installed
}

// ── Installation ─────────────────────────────────────────────────────────────

#[cfg(target_os = "windows")]
unsafe fn get_cri_proc(
    module: windows::Win32::Foundation::HMODULE,
    name: &str,
) -> usize {
    use windows::core::PCSTR;
    use windows::Win32::System::LibraryLoader::GetProcAddress;
    let cname = sanitize_cstring(name);
    GetProcAddress(module, PCSTR(cname.as_ptr() as *const u8))
        .map(|f| f as usize)
        .unwrap_or(0)
}

#[cfg(target_os = "windows")]
unsafe fn try_hook_cri(
    module: windows::Win32::Foundation::HMODULE,
    symbol: &str,
    hook_fn: usize,
    trampoline_slot: &AtomicUsize,
) -> bool {
    let orig_addr = get_cri_proc(module, symbol);
    if orig_addr == 0 {
        log_debug!("CRIWARE export not found (skipping): {}", symbol);
        return false;
    }
    if let Some(trampoline) = hook_addr(orig_addr, hook_fn) {
        trampoline_slot.store(trampoline, Ordering::Release);
        true
    } else {
        log_warn!("Failed to hook CRIWARE export: {}", symbol);
        false
    }
}

#[cfg(target_os = "windows")]
pub fn install_hooks() -> bool {
    use windows::core::w;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;

    unsafe {
        let Ok(module) = GetModuleHandleW(w!("cri_ware_unity.dll")) else {
            log_warn!("cri_ware_unity.dll not loaded yet; CRIWARE hooks skipped");
            return false;
        };

        FN_ACB_GET_CUE_NAME_BY_ID.store(
            get_cri_proc(module, "criAtomExAcb_GetCueNameById"),
            Ordering::Release,
        );
        FN_ACB_GET_CUE_NAME_BY_INDEX.store(
            get_cri_proc(module, "criAtomExAcb_GetCueNameByIndex"),
            Ordering::Release,
        );
        FN_PB_IS_PAUSED.store(
            get_cri_proc(module, "criAtomExPlayback_IsPaused"),
            Ordering::Release,
        );
        FN_CAT_GET_VOL_ID.store(
            get_cri_proc(module, "criAtomExCategory_GetVolumeById"),
            Ordering::Release,
        );
        FN_CAT_GET_VOL_NAME.store(
            get_cri_proc(module, "criAtomExCategory_GetVolumeByName"),
            Ordering::Release,
        );
        FN_CAT_IS_MUTED_ID.store(
            get_cri_proc(module, "criAtomExCategory_IsMutedById"),
            Ordering::Release,
        );
        FN_CAT_IS_MUTED_NAME.store(
            get_cri_proc(module, "criAtomExCategory_IsMutedByName"),
            Ordering::Release,
        );
        FN_CAT_IS_PAUSED_ID.store(
            get_cri_proc(module, "criAtomExCategory_IsPausedById"),
            Ordering::Release,
        );
        FN_CAT_IS_PAUSED_NAME.store(
            get_cri_proc(module, "criAtomExCategory_IsPausedByName"),
            Ordering::Release,
        );

        let mut count = 0u32;
        let hooks: [(&str, usize, &AtomicUsize); 29] = [
            ("criAtomExAcb_LoadAcbFile", hook_load_acb_file as *const () as usize, &ORIG_LOAD_ACB_FILE),
            ("criAtomExAcb_LoadAcbData", hook_load_acb_data as *const () as usize, &ORIG_LOAD_ACB_DATA),
            ("criAtomExAcb_Release", hook_acb_release as *const () as usize, &ORIG_ACB_RELEASE),
            ("criAtomExPlayer_SetCueName", hook_set_cue_name as *const () as usize, &ORIG_SET_CUE_NAME),
            ("criAtomExPlayer_SetCueId", hook_set_cue_id as *const () as usize, &ORIG_SET_CUE_ID),
            ("criAtomExPlayer_SetCueIndex", hook_set_cue_index as *const () as usize, &ORIG_SET_CUE_INDEX),
            ("criAtomExPlayer_SetData", hook_set_data as *const () as usize, &ORIG_SET_DATA),
            ("criAtomExPlayer_SetFile", hook_set_file as *const () as usize, &ORIG_SET_FILE),
            ("criAtomExPlayer_SetStartTime", hook_set_start_time as *const () as usize, &ORIG_SET_START_TIME),
            ("criAtomExPlayer_SetVolume", hook_set_volume as *const () as usize, &ORIG_SET_VOLUME),
            ("criAtomExPlayer_SetFadeInTime", hook_set_fade_in as *const () as usize, &ORIG_SET_FADE_IN),
            ("criAtomExPlayer_SetFadeOutTime", hook_set_fade_out as *const () as usize, &ORIG_SET_FADE_OUT),
            ("criAtomExPlayer_Loop", hook_loop as *const () as usize, &ORIG_LOOP),
            ("criAtomExPlayer_SetCategoryByName", hook_set_category_by_name as *const () as usize, &ORIG_SET_CATEGORY_BY_NAME),
            ("criAtomExPlayer_SetCategoryById", hook_set_category_by_id as *const () as usize, &ORIG_SET_CATEGORY_BY_ID),
            ("criAtomExPlayer_Start", hook_start as *const () as usize, &ORIG_START),
            ("criAtomExPlayer_Prepare", hook_prepare as *const () as usize, &ORIG_PREPARE),
            ("criAtomExPlayer_Stop", hook_stop as *const () as usize, &ORIG_STOP),
            ("criAtomExPlayer_StopWithoutReleaseTime", hook_stop_without_release_time as *const () as usize, &ORIG_STOP_NO_REL),
            ("criAtomExPlayer_StopAllPlayers", hook_stop_all_players as *const () as usize, &ORIG_STOP_ALL_PLAYERS),
            ("criAtomExPlayer_Pause", hook_pause as *const () as usize, &ORIG_PAUSE),
            ("criAtomExPlayer_Resume", hook_resume as *const () as usize, &ORIG_RESUME),
            ("criAtomExPlayer_Destroy", hook_destroy as *const () as usize, &ORIG_DESTROY),
            ("criAtomExPlayback_Stop", hook_pb_stop as *const () as usize, &ORIG_PB_STOP),
            ("criAtomExPlayback_StopWithoutReleaseTime", hook_pb_stop_no_rel as *const () as usize, &ORIG_PB_STOP_NO_REL),
            ("criAtomExPlayback_Pause", hook_pb_pause as *const () as usize, &ORIG_PB_PAUSE),
            ("criAtomExPlayback_Resume", hook_pb_resume as *const () as usize, &ORIG_PB_RESUME),
            ("criAtomExCategory_SetVolumeByName", hook_cat_set_vol_name as *const () as usize, &ORIG_CAT_SET_VOL_NAME),
            ("criAtomExCategory_SetVolumeById", hook_cat_set_vol_id as *const () as usize, &ORIG_CAT_SET_VOL_ID),
        ];
        for (sym, hook_fn, slot) in hooks {
            if try_hook_cri(module, sym, hook_fn, slot) {
                count += 1;
            }
        }
        let extra: [(&str, usize, &AtomicUsize); 13] = [
            ("criAtomExCategory_MuteByName", hook_cat_mute_name as *const () as usize, &ORIG_CAT_MUTE_NAME),
            ("criAtomExCategory_MuteById", hook_cat_mute_id as *const () as usize, &ORIG_CAT_MUTE_ID),
            ("criAtomExCategory_PauseByName", hook_cat_pause_name as *const () as usize, &ORIG_CAT_PAUSE_NAME),
            ("criAtomExCategory_PauseById", hook_cat_pause_id as *const () as usize, &ORIG_CAT_PAUSE_ID),
            ("criAtomExCategory_StopByName", hook_cat_stop_name as *const () as usize, &ORIG_CAT_STOP_NAME),
            ("criAtomExCategory_StopById", hook_cat_stop_id as *const () as usize, &ORIG_CAT_STOP_ID),
            ("criAtomExCategory_StopWithoutReleaseTimeByName", hook_cat_stop_no_rel_name as *const () as usize, &ORIG_CAT_STOP_NO_REL_NAME),
            ("criAtomExCategory_StopWithoutReleaseTimeById", hook_cat_stop_no_rel_id as *const () as usize, &ORIG_CAT_STOP_NO_REL_ID),
            ("criAtomExCategory_SoloByName", hook_cat_solo_name as *const () as usize, &ORIG_CAT_SOLO_NAME),
            ("criAtomExCategory_SoloById", hook_cat_solo_id as *const () as usize, &ORIG_CAT_SOLO_ID),
            ("criAtomExAsr_SetBusVolumeByName", hook_asr_set_bus_vol_name as *const () as usize, &ORIG_ASR_SET_BUS_VOL_NAME),
            ("criAtomExAsr_SetBusVolume", hook_asr_set_bus_vol_id as *const () as usize, &ORIG_ASR_SET_BUS_VOL_ID),
            ("criAtomExAsr_PauseOutputVoice", hook_asr_pause_output as *const () as usize, &ORIG_ASR_PAUSE_OUTPUT),
        ];
        for (sym, hook_fn, slot) in extra {
            if try_hook_cri(module, sym, hook_fn, slot) {
                count += 1;
            }
        }

        let listener_hooks = install_audio_listener_hooks();
        let gallop_hooks = install_gallop_audio_hooks();
        start_sync_thread();

        log_info!(
            "Installed {} CRIWARE native hooks, {} AudioListener hooks, and {} Gallop.AudioManager hooks",
            count,
            listener_hooks,
            gallop_hooks
        );
        count > 0
    }
}

#[cfg(not(target_os = "windows"))]
pub fn install_hooks() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::is_bgm_or_live_cue;

    #[test]
    fn filters_music_vs_voice_and_sfx_cues() {
        assert!(is_bgm_or_live_cue(
            Some("snd_bgm_title_02_landscape"),
            Some("snd_bgm_title_02_landscape"),
            None
        ));
        assert!(is_bgm_or_live_cue(
            Some("snd_bgm_DM011"),
            Some("snd_bgm_DM011_sys"),
            None
        ));
        assert!(is_bgm_or_live_cue(
            Some("snd_bgm_live_1001_oke_01"),
            Some("snd_bgm_live_1001_oke_01"),
            None
        ));

        assert!(!is_bgm_or_live_cue(
            Some("snd_voi_home_101701"),
            Some("snd_voi_home_101701_0002"),
            None
        ));
        assert!(!is_bgm_or_live_cue(
            Some("snd_sfx_preinstall"),
            Some("snd_sfx_UI_window_01"),
            None
        ));
        assert!(!is_bgm_or_live_cue(
            Some("snd_voi_tc_1033"),
            Some("snd_voi_title_1033"),
            None
        ));
    }
}
