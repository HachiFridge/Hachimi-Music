//! Hachimi-Edge Custom Music Replacement & Timestamp Dumper Plugin.

pub mod audio;
pub mod config;
pub mod criware;
pub mod dumper;
pub mod gui;
pub mod hachimi_api;

use std::ffi::c_void;

use crate::audio::engine::AudioEngine;
use crate::hachimi_api::{HachimiGetApiFn, InitResult};

unsafe extern "C" fn on_game_initialized_cb(_userdata: *mut c_void) {
    dumper::on_game_initialized();
    criware::hooks::sync_game_volumes_on_main_thread();
}

#[no_mangle]
pub extern "C" fn hachimi_init_v3(get_api: HachimiGetApiFn, version: i32) -> InitResult {
    if version < 3 {
        return InitResult::Error;
    }

    if hachimi_api::init(get_api).is_err() {
        return InitResult::Error;
    }

    let Some(base_dir) = hachimi_api::base_dir() else {
        log_error!("hachimi_get_base_dir returned null");
        return InitResult::Error;
    };

    let reg = config::init_music_dir(&base_dir);
    AudioEngine::global().sync_config(reg.config.enabled);
    AudioEngine::global().ensure_started();

    criware::hooks::install_hooks();
    dumper::init_on_main_thread();
    if let Some(api) = hachimi_api::get() {
        if let Some(reg_init) = api.hachimi_register_on_game_initialized {
            unsafe {
                reg_init(Some(on_game_initialized_cb), std::ptr::null_mut());
            }
        }
    }
    gui::register();

    log_info!("hachimi_music plugin initialized successfully");
    InitResult::Ok
}
