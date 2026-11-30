//! Hachimi Material3/egui integration for Custom Music sidebar & Music Manager window.

use std::ffi::c_void;
use std::sync::atomic::{AtomicI32, Ordering};

use crate::audio::engine::AudioEngine;
use crate::config::{self, LoopSpec};
use crate::criware::hooks as cri_hooks;
use crate::dumper;
use crate::hachimi_api::{self, sanitize_cstring, show_notification};

static WINDOW_ID: AtomicI32 = AtomicI32::new(-1);

fn ui_heading(ui: *mut c_void, text: &str) {
    if let Some(api) = hachimi_api::get() {
        if let Some(f) = api.gui_ui_heading {
            let cs = sanitize_cstring(text);
            unsafe {
                f(ui, cs.as_ptr());
            }
        }
    }
}

fn ui_small(ui: *mut c_void, text: &str) {
    if let Some(api) = hachimi_api::get() {
        if let Some(f) = api.gui_ui_small {
            let cs = sanitize_cstring(text);
            unsafe {
                f(ui, cs.as_ptr());
            }
        }
    }
}

fn ui_colored_label(ui: *mut c_void, r: u8, g: u8, b: u8, text: &str) {
    if let Some(api) = hachimi_api::get() {
        if let Some(f) = api.gui_ui_colored_label {
            let cs = sanitize_cstring(text);
            unsafe {
                f(ui, r, g, b, 255, cs.as_ptr());
            }
        }
    }
}

struct ColoredText<'a> {
    r: u8,
    g: u8,
    b: u8,
    text: &'a str,
}

extern "C" fn left_small_cb(ui: *mut c_void, userdata: *mut c_void) {
    let text = unsafe { &*(userdata as *const &str) };
    ui_small(ui, text);
}

extern "C" fn left_colored_cb(ui: *mut c_void, userdata: *mut c_void) {
    let payload = unsafe { &*(userdata as *const ColoredText<'_>) };
    ui_colored_label(ui, payload.r, payload.g, payload.b, payload.text);
}

/// Renders left-aligned small text without parent `cross_justify` stretching.
fn ui_left_small(ui: *mut c_void, text: &str) {
    if let Some(api) = hachimi_api::get() {
        if let Some(horiz) = api.gui_ui_horizontal {
            let mut ptr_text = text;
            unsafe {
                horiz(
                    ui,
                    Some(left_small_cb),
                    &mut ptr_text as *mut &str as *mut c_void,
                );
            }
            return;
        }
    }
    ui_small(ui, text);
}

/// Renders left-aligned colored text without parent `cross_justify` stretching.
fn ui_left_colored_label(ui: *mut c_void, r: u8, g: u8, b: u8, text: &str) {
    if let Some(api) = hachimi_api::get() {
        if let Some(horiz) = api.gui_ui_horizontal {
            let mut payload = ColoredText { r, g, b, text };
            unsafe {
                horiz(
                    ui,
                    Some(left_colored_cb),
                    &mut payload as *mut ColoredText<'_> as *mut c_void,
                );
            }
            return;
        }
    }
    ui_colored_label(ui, r, g, b, text);
}

fn ui_separator(ui: *mut c_void) {
    if let Some(api) = hachimi_api::get() {
        if let Some(f) = api.gui_ui_separator {
            unsafe {
                f(ui);
            }
        }
    }
}

fn ui_button(ui: *mut c_void, text: &str) -> bool {
    let Some(api) = hachimi_api::get() else {
        return false;
    };
    let Some(f) = api.gui_ui_button else {
        return false;
    };
    let cs = sanitize_cstring(text);
    unsafe { f(ui, cs.as_ptr()) }
}

fn ui_checkbox(ui: *mut c_void, text: &str, value: &mut bool) -> bool {
    let Some(api) = hachimi_api::get() else {
        return false;
    };
    let Some(f) = api.gui_ui_checkbox else {
        return false;
    };
    let cs = sanitize_cstring(text);
    unsafe { f(ui, cs.as_ptr(), value as *mut bool) }
}

fn ui_horizontal(ui: *mut c_void, cb: extern "C" fn(*mut c_void, *mut c_void)) {
    if let Some(api) = hachimi_api::get() {
        if let Some(f) = api.gui_ui_horizontal {
            unsafe {
                f(ui, Some(cb), std::ptr::null_mut());
            }
        }
    }
}

fn format_cue_display(cue_sheet: &str, cue_name: &str) -> String {
    if cue_name.is_empty() || cue_sheet.eq_ignore_ascii_case(cue_name) {
        cue_sheet.to_owned()
    } else if cue_sheet.is_empty() {
        cue_name.to_owned()
    } else {
        format!("{}/{}", cue_sheet, cue_name)
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars || max_chars <= 3 {
        return s.to_owned();
    }
    let mut out: String = s.chars().take(max_chars - 3).collect();
    out.push_str("...");
    out
}

fn reload_music() {
    AudioEngine::global().clear_cache();
    let reg = config::reload();
    AudioEngine::global().sync_config(reg.config.enabled);
    show_notification(&format!(
        "Reloaded music/: {} track(s)",
        reg.track_count()
    ));
}

fn open_manager_window() {
    let Some(api) = hachimi_api::get() else {
        return;
    };
    let (Some(new_id), Some(show_win)) = (api.gui_new_window_id, api.gui_show_window) else {
        return;
    };

    let mut id = WINDOW_ID.load(Ordering::Relaxed);
    if id < 0 {
        id = unsafe { new_id() };
        WINDOW_ID.store(id, Ordering::Relaxed);
    }

    unsafe {
        show_win(
            id,
            c"Music Manager".as_ptr(),
            Some(window_contents_cb),
            Some(window_bottom_cb),
            std::ptr::null_mut(),
        );
    }
}

extern "C" fn sidebar_actions_row(ui: *mut c_void, _userdata: *mut c_void) {
    if ui_button(ui, "Reload") {
        reload_music();
    }
    if ui_button(ui, "Dump") {
        dumper::start_dump_all_tracks();
    }
}

extern "C" fn sidebar_section_cb(ui: *mut c_void, _userdata: *mut c_void) {
    let reg = config::current();

    ui_heading(ui, "Custom Music");

    let mut enabled = reg.config.enabled;
    if ui_checkbox(ui, "Enable Custom Music", &mut enabled) {
        if let Ok(updated) = config::update_and_save_config(|c| c.enabled = enabled) {
            AudioEngine::global().sync_config(updated.config.enabled);
        }
    }

    if let Some(np) = cri_hooks::now_playing_snapshot() {
        let cue_display = format_cue_display(&np.cue_sheet, &np.cue_name);
        let short_cue = truncate_chars(&cue_display, 34);

        if np.replaced {
            ui_left_colored_label(ui, 120, 230, 130, &format!("Now: {}", short_cue));
            let short_file = truncate_chars(np.replacement_file.as_deref().unwrap_or(""), 34);
            ui_left_colored_label(ui, 120, 230, 130, &format!("File: {}", short_file));
        } else {
            ui_left_small(ui, &format!("Now: {} [ORIG]", short_cue));
        }
    } else {
        ui_left_small(ui, "Now: (waiting for music cue)");
    }

    ui_left_small(ui, &format!("Loaded custom tracks: {}", reg.track_count()));

    if dumper::is_dumping() {
        ui_left_small(
            ui,
            &format!("Dump: {}", truncate_chars(&dumper::dump_status(), 32)),
        );
    }

    ui_horizontal(ui, sidebar_actions_row);
    if ui_button(ui, "Music Manager") {
        open_manager_window();
    }
}

extern "C" fn window_actions_row1_cb(ui: *mut c_void, _userdata: *mut c_void) {
    if ui_button(ui, "Reload Music") {
        reload_music();
    }
    if ui_button(ui, "Dump All Tracks") {
        dumper::start_dump_all_tracks();
    }
}

extern "C" fn window_actions_row2_cb(ui: *mut c_void, _userdata: *mut c_void) {
    if ui_button(ui, "Dump Observed Cues") {
        dumper::dump_observed_cues();
    }
}

fn format_loop_summary(spec: &LoopSpec) -> String {
    if spec.loop_enabled == Some(false) {
        return "no-loop".to_owned();
    }
    if let (Some(s), Some(e)) = (spec.loop_start_samples, spec.loop_end_samples) {
        return format!("samples {}..{}", s, e);
    }
    if let (Some(s), Some(e)) = (spec.loop_start_ms, spec.loop_end_ms) {
        return format!("{:.0}ms..{:.0}ms", s, e);
    }
    if let (Some(s), Some(e)) = (spec.loop_start, spec.loop_end) {
        return format!("{:.3}s..{:.3}s", s, e);
    }
    if spec.has_explicit_bounds() {
        return "custom loop".to_owned();
    }
    "full loop".to_owned()
}

extern "C" fn window_contents_cb(ui: *mut c_void, _userdata: *mut c_void) {
    let reg = config::current();

    ui_heading(ui, "Settings");
    ui_left_small(ui, &format!("Folder: {}", reg.music_dir.display()));

    let mut enabled = reg.config.enabled;
    if ui_checkbox(ui, "Enable Custom Music", &mut enabled) {
        if let Ok(updated) = config::update_and_save_config(|c| c.enabled = enabled) {
            AudioEngine::global().sync_config(updated.config.enabled);
        }
    }

    let mut log_cues = reg.config.log_cues;
    if ui_checkbox(ui, "Log Played Cues to Hachimi Log", &mut log_cues) {
        let _ = config::update_and_save_config(|c| c.log_cues = log_cues);
    }

    let mut dump_all = reg.config.dump_all_sound_categories;
    if ui_checkbox(
        ui,
        "Include All Sound Categories (Dump & Observed)",
        &mut dump_all,
    ) {
        if let Ok(updated) = config::update_and_save_config(|c| c.dump_all_sound_categories = dump_all) {
            dump_all = updated.config.dump_all_sound_categories;
        }
    }

    ui_horizontal(ui, window_actions_row1_cb);
    ui_horizontal(ui, window_actions_row2_cb);
    ui_left_small(ui, &format!("Dumper Status: {}", dumper::dump_status()));

    ui_separator(ui);
    ui_heading(ui, "Active Custom Voices");
    let voices = AudioEngine::global().active_voices_snapshot();
    if voices.is_empty() {
        ui_left_small(ui, "(no custom track currently playing)");
    } else {
        for v in voices {
            let state = if v.paused {
                "PAUSED"
            } else if v.prepared {
                "PREPARED"
            } else {
                "PLAYING"
            };
            ui_left_colored_label(
                ui,
                120,
                230,
                130,
                &format!(
                    "[{}] {} ({:.1}s / {:.1}s){}",
                    state,
                    v.cue_label,
                    v.pos_sec,
                    v.total_sec,
                    if v.loop_enabled { " [LOOP]" } else { "" }
                ),
            );
        }
    }

    ui_separator(ui);
    ui_heading(
        ui,
        &format!("Loaded Custom Tracks ({})", reg.display_entries.len()),
    );
    if reg.display_entries.is_empty() {
        ui_left_small(
            ui,
            "Drop .wav/.ogg/.mp3/.flac files into hachimi/music/ or add entries in music/config.json.",
        );
    } else {
        for entry in reg.display_entries.iter().take(50) {
            let status = if entry.enabled { "ON" } else { "OFF" };
            let loop_txt = format_loop_summary(&entry.loop_spec);
            ui_left_small(
                ui,
                &format!(
                    "[{}] {} -> {} (vol {:.2}, {})",
                    status, entry.key, entry.file_display, entry.volume, loop_txt
                ),
            );
        }
        if reg.display_entries.len() > 50 {
            ui_left_small(
                ui,
                &format!("... and {} more", reg.display_entries.len() - 50),
            );
        }
    }

    ui_separator(ui);
    let observed_heading = if dump_all {
        "Recent Observed Cues (All)"
    } else {
        "Recent Observed Music Cues"
    };
    ui_heading(ui, observed_heading);
    let observed = cri_hooks::recent_observed_snapshot(dump_all);
    if observed.is_empty() {
        ui_left_small(ui, "(play BGM/Live tracks to capture cues here)");
    } else {
        for c in observed.iter().take(30) {
            let key = format_cue_display(&c.cue_sheet, &c.cue_name);
            let tag = if c.replaced { "REPLACED" } else { "ORIG" };
            if c.replaced {
                ui_left_colored_label(
                    ui,
                    120,
                    230,
                    130,
                    &format!("[{}] {} (x{})", tag, key, c.play_count),
                );
            } else {
                ui_left_small(ui, &format!("[{}] {} (x{})", tag, key, c.play_count));
            }
        }
    }
}

extern "C" fn window_bottom_cb(ui: *mut c_void, _userdata: *mut c_void) {
    if ui_button(ui, "Close") {
        let id = WINDOW_ID.load(Ordering::Relaxed);
        if id >= 0 {
            if let Some(api) = hachimi_api::get() {
                if let Some(close) = api.gui_close_window {
                    unsafe {
                        close(id);
                    }
                }
            }
        }
    }
}

pub fn register() {
    let Some(api) = hachimi_api::get() else {
        return;
    };
    unsafe {
        if let Some(reg_section) = api.gui_register_menu_section {
            reg_section(Some(sidebar_section_cb), std::ptr::null_mut());
        }
    }
}
