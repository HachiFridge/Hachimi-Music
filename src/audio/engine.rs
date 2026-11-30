//! Sample-accurate looping audio mixer & `cpal` output engine.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use once_cell::sync::Lazy;

use crate::config::{LoopSpec, ResolvedLoop};
use crate::{log_error, log_info, log_warn};

use super::decoder::{decode_file, DecodedTrack, GLOBAL_CACHE};

/// Matches `Gallop.AudioManager.Category`.
pub const GAME_CAT_BGM: usize = 0;
pub const GAME_CAT_SE: usize = 1;
pub const GAME_CAT_VOICE: usize = 2;
pub const GAME_CAT_JIKKYO: usize = 3;
pub const GAME_CAT_LIVE: usize = 4;
pub const GAME_CAT_COUNT: usize = 5;

#[derive(Debug, Clone)]
pub struct VoiceSnapshot {
    pub cue_label: String,
    pub player_handle: usize,
    pub playback_id: u32,
    pub pos_sec: f64,
    pub total_sec: f64,
    pub loop_enabled: bool,
    pub paused: bool,
    pub prepared: bool,
}

#[derive(Debug, Clone)]
pub struct Voice {
    pub id: u64,
    pub player_handle: usize,
    pub playback_id: u32,
    pub cue_label: String,
    pub track: Arc<DecodedTrack>,
    pub pos_frames: f64,
    pub loop_enabled: bool,
    pub loop_start_frame: u64,
    pub loop_end_frame: u64,
    pub track_volume: f32,
    pub player_volume: f32,
    pub category_names: Vec<String>,
    pub category_ids: Vec<i32>,
    pub game_option_category: usize,
    pub paused: bool,
    pub cri_playback_paused: bool,
    pub prepared: bool,
    pub current_gain: f32,
    pub fading_out: bool,
    pub fade_in_ms: u32,
    pub fade_out_ms: u32,
    pub fade_out_start_gain: f32,
    pub fade_out_elapsed_samples: u64,
    pub fade_out_total_samples: u64,
    pub fade_in_elapsed_samples: u64,
    pub fade_in_total_samples: u64,
    pub finished: bool,
}

impl Voice {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: u64,
        player_handle: usize,
        playback_id: u32,
        cue_label: String,
        track: Arc<DecodedTrack>,
        resolved_loop: ResolvedLoop,
        start_time_ms: i64,
        track_volume: f32,
        player_volume: f32,
        category_names: Vec<String>,
        category_ids: Vec<i32>,
        game_option_category: usize,
        initial_paused: bool,
        prepared: bool,
        fade_in_ms: u32,
        out_sample_rate: u32,
    ) -> Self {
        let mut pos_frames = if start_time_ms > 0 {
            (start_time_ms as f64 / 1000.0) * track.sample_rate as f64
        } else {
            0.0
        };

        let mut finished = false;
        if track.total_frames == 0 {
            finished = true;
        } else if resolved_loop.enabled {
            let loop_len = (resolved_loop.end_frame - resolved_loop.start_frame) as f64;
            if loop_len > 0.0 && pos_frames >= resolved_loop.end_frame as f64 {
                pos_frames = resolved_loop.start_frame as f64
                    + (pos_frames - resolved_loop.end_frame as f64) % loop_len;
            }
        } else if pos_frames >= track.total_frames as f64 {
            finished = true;
        }

        let fade_in_total_samples = if fade_in_ms > 0 {
            ((fade_in_ms as f64 / 1000.0) * out_sample_rate as f64).round() as u64
        } else {
            0
        };

        let norm_names: Vec<String> = category_names
            .into_iter()
            .map(|s| s.to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect();

        Self {
            id,
            player_handle,
            playback_id,
            cue_label,
            track,
            pos_frames,
            loop_enabled: resolved_loop.enabled,
            loop_start_frame: resolved_loop.start_frame,
            loop_end_frame: resolved_loop.end_frame,
            track_volume,
            player_volume,
            category_names: norm_names,
            category_ids,
            game_option_category,
            paused: initial_paused,
            cri_playback_paused: false,
            prepared,
            current_gain: 0.0,
            fading_out: false,
            fade_in_ms,
            fade_out_ms: 0,
            fade_out_start_gain: 0.0,
            fade_out_elapsed_samples: 0,
            fade_out_total_samples: 0,
            fade_in_elapsed_samples: 0,
            fade_in_total_samples,
            finished,
        }
    }

    pub fn begin_fade_out(&mut self, fade_ms: u32, out_sample_rate: u32) {
        if self.fading_out {
            return;
        }
        self.fading_out = true;
        self.fade_out_ms = fade_ms;
        self.fade_out_start_gain = self.current_gain;
        self.fade_out_elapsed_samples = 0;
        self.fade_out_total_samples = if fade_ms > 0 {
            ((fade_ms as f64 / 1000.0) * out_sample_rate as f64).round().max(1.0) as u64
        } else {
            1
        };
    }
}

#[derive(Debug)]
pub struct MixerState {
    pub out_sample_rate: u32,
    pub enabled: bool,
    pub voices: Vec<Voice>,
    pub category_volumes_by_name: HashMap<String, f32>,
    pub category_volumes_by_id: HashMap<i32, f32>,
    pub category_mutes_by_name: HashMap<String, bool>,
    pub category_mutes_by_id: HashMap<i32, bool>,
    pub category_paused_by_name: HashMap<String, bool>,
    pub category_paused_by_id: HashMap<i32, bool>,
    pub solo_categories_by_name: HashMap<String, f32>,
    pub solo_categories_by_id: HashMap<i32, f32>,
    pub global_bus_volume: f32,
    pub global_listener_volume: f32,
    pub global_listener_paused: bool,
    pub game_option_volumes: [f32; GAME_CAT_COUNT],
    pub game_option_mutes: [bool; GAME_CAT_COUNT],
    pub next_voice_id: u64,
    pub player_generations: HashMap<usize, u64>,
    pub canceled_playbacks: HashSet<u32>,
}

impl Default for MixerState {
    fn default() -> Self {
        Self {
            out_sample_rate: 48_000,
            enabled: true,
            voices: Vec::new(),
            category_volumes_by_name: HashMap::new(),
            category_volumes_by_id: HashMap::new(),
            category_mutes_by_name: HashMap::new(),
            category_mutes_by_id: HashMap::new(),
            category_paused_by_name: HashMap::new(),
            category_paused_by_id: HashMap::new(),
            solo_categories_by_name: HashMap::new(),
            solo_categories_by_id: HashMap::new(),
            global_bus_volume: 1.0,
            global_listener_volume: 1.0,
            global_listener_paused: false,
            game_option_volumes: [1.0; GAME_CAT_COUNT],
            game_option_mutes: [false; GAME_CAT_COUNT],
            next_voice_id: 1,
            player_generations: HashMap::new(),
            canceled_playbacks: HashSet::new(),
        }
    }
}

impl MixerState {
    fn voice_matches_master_or_name(voice: &Voice, name: &str) -> bool {
        voice.category_names.iter().any(|n| n == name)
    }

    fn effective_category_volume(&self, voice: &Voice) -> f32 {
        let mut vol = 1.0f32;
        if voice.game_option_category < GAME_CAT_COUNT {
            vol *= self.game_option_volumes[voice.game_option_category];
        }
        for name in &voice.category_names {
            if let Some(&v) = self.category_volumes_by_name.get(name) {
                vol *= v;
            }
        }
        for master_key in ["master", "masterout"] {
            if !Self::voice_matches_master_or_name(voice, master_key) {
                if let Some(&v) = self.category_volumes_by_name.get(master_key) {
                    vol *= v;
                }
            }
        }
        for id in &voice.category_ids {
            if let Some(&v) = self.category_volumes_by_id.get(id) {
                vol *= v;
            }
        }
        if !self.solo_categories_by_name.is_empty()
            && !voice
                .category_names
                .iter()
                .any(|n| self.solo_categories_by_name.contains_key(n))
        {
            let min_att = self
                .solo_categories_by_name
                .values()
                .copied()
                .fold(1.0f32, f32::min);
            vol *= min_att;
        }
        if !self.solo_categories_by_id.is_empty()
            && !voice
                .category_ids
                .iter()
                .any(|id| self.solo_categories_by_id.contains_key(id))
        {
            let min_att = self
                .solo_categories_by_id
                .values()
                .copied()
                .fold(1.0f32, f32::min);
            vol *= min_att;
        }
        vol.clamp(0.0, 2.0)
    }

    fn is_category_muted(&self, voice: &Voice) -> bool {
        if voice.game_option_category < GAME_CAT_COUNT
            && self.game_option_mutes[voice.game_option_category]
        {
            return true;
        }
        for name in &voice.category_names {
            if self.category_mutes_by_name.get(name).copied().unwrap_or(false) {
                return true;
            }
        }
        for master_key in ["master", "masterout"] {
            if self
                .category_mutes_by_name
                .get(master_key)
                .copied()
                .unwrap_or(false)
            {
                return true;
            }
        }
        for id in &voice.category_ids {
            if self.category_mutes_by_id.get(id).copied().unwrap_or(false) {
                return true;
            }
        }
        false
    }

    fn is_category_paused(&self, voice: &Voice) -> bool {
        for name in &voice.category_names {
            if self.category_paused_by_name.get(name).copied().unwrap_or(false) {
                return true;
            }
        }
        for master_key in ["master", "masterout"] {
            if self
                .category_paused_by_name
                .get(master_key)
                .copied()
                .unwrap_or(false)
            {
                return true;
            }
        }
        for id in &voice.category_ids {
            if self.category_paused_by_id.get(id).copied().unwrap_or(false) {
                return true;
            }
        }
        false
    }

    /// Mixes all active voices into `out` (interleaved `out_channels`).
    pub fn render(&mut self, out: &mut [f32], out_channels: usize) {
        out.fill(0.0);
        if out_channels == 0 || out.is_empty() {
            return;
        }

        let out_sr = self.out_sample_rate.max(8000);
        let num_frames = out.len() / out_channels;
        // ~8 ms anti-click slew limit for sudden volume changes
        let smooth_step = 1.0f32 / (0.008 * out_sr as f32).max(1.0);
        let global_bus_vol = self.global_bus_volume;
        let global_listener_vol = self.global_listener_volume;
        let global_listener_paused = self.global_listener_paused;

        for i in 0..self.voices.len() {
            let cat_vol = self.effective_category_volume(&self.voices[i]);
            let cat_muted = self.is_category_muted(&self.voices[i]);
            let cat_paused = self.is_category_paused(&self.voices[i]);

            let voice = &mut self.voices[i];
            if voice.finished
                || voice.paused
                || voice.prepared
                || voice.cri_playback_paused
                || cat_paused
                || global_listener_paused
            {
                continue;
            }

            let total_frames = voice.track.total_frames;
            if total_frames == 0 {
                voice.finished = true;
                continue;
            }

            let samples = &voice.track.samples;
            let src_sr = voice.track.sample_rate as f64;
            let step_frames = src_sr / out_sr as f64;

            let loop_enabled = voice.loop_enabled && voice.loop_end_frame > voice.loop_start_frame;
            let loop_start = voice.loop_start_frame;
            let loop_end = voice.loop_end_frame.min(total_frames);
            let loop_len = (loop_end.saturating_sub(loop_start)) as f64;

            let base_target_gain = if !self.enabled || cat_muted || voice.fading_out {
                0.0
            } else {
                (voice.player_volume
                    * cat_vol
                    * global_bus_vol
                    * global_listener_vol
                    * voice.track_volume)
                    .clamp(0.0, 2.0)
            };

            for f in 0..num_frames {
                if loop_enabled && loop_len > 0.0 {
                    if voice.pos_frames >= loop_end as f64 {
                        voice.pos_frames = loop_start as f64
                            + (voice.pos_frames - loop_end as f64) % loop_len;
                    }
                } else if voice.pos_frames >= total_frames as f64 {
                    voice.finished = true;
                    break;
                }

                let f0 = (voice.pos_frames.floor() as u64).min(total_frames - 1);
                let frac = (voice.pos_frames - f0 as f64) as f32;
                let f1 = if loop_enabled && f0 + 1 >= loop_end {
                    loop_start.min(total_frames - 1)
                } else {
                    (f0 + 1).min(total_frames - 1)
                };

                let idx0 = (f0 as usize) * 2;
                let idx1 = (f1 as usize) * 2;
                let l0 = samples[idx0];
                let r0 = samples[idx0 + 1];
                let l1 = samples[idx1];
                let r1 = samples[idx1 + 1];

                let l = l0 + (l1 - l0) * frac;
                let r = r0 + (r1 - r0) * frac;

                if voice.fading_out {
                    voice.fade_out_elapsed_samples += 1;
                    let total = voice.fade_out_total_samples.max(1);
                    if voice.fade_out_elapsed_samples >= total {
                        voice.current_gain = 0.0;
                        voice.finished = true;
                        break;
                    }
                    let t = voice.fade_out_elapsed_samples as f32 / total as f32;
                    voice.current_gain = voice.fade_out_start_gain * (1.0 - t);
                } else if voice.fade_in_total_samples > 0
                    && voice.fade_in_elapsed_samples < voice.fade_in_total_samples
                {
                    voice.fade_in_elapsed_samples += 1;
                    let t =
                        voice.fade_in_elapsed_samples as f32 / voice.fade_in_total_samples as f32;
                    voice.current_gain = base_target_gain * t;
                } else {
                    let diff = base_target_gain - voice.current_gain;
                    if diff.abs() <= smooth_step {
                        voice.current_gain = base_target_gain;
                    } else {
                        voice.current_gain += diff.signum() * smooth_step;
                    }
                }

                let gain = voice.current_gain;
                let out_idx = f * out_channels;
                match out_channels {
                    1 => {
                        out[out_idx] += ((l + r) * 0.5) * gain;
                    }
                    2 => {
                        out[out_idx] += l * gain;
                        out[out_idx + 1] += r * gain;
                    }
                    _ => {
                        out[out_idx] += l * gain;
                        out[out_idx + 1] += r * gain;
                    }
                }

                voice.pos_frames += step_frames;
            }
        }

        self.voices.retain(|v| !v.finished);

        for s in out.iter_mut() {
            *s = s.clamp(-1.0, 1.0);
        }
    }
}

pub struct AudioEngine {
    mixer: Arc<Mutex<MixerState>>,
    started: AtomicBool,
    next_generation: AtomicU64,
}

static ENGINE: Lazy<AudioEngine> = Lazy::new(AudioEngine::new);

impl AudioEngine {
    fn new() -> Self {
        Self {
            mixer: Arc::new(Mutex::new(MixerState::default())),
            started: AtomicBool::new(false),
            next_generation: AtomicU64::new(1),
        }
    }

    pub fn global() -> &'static Self {
        &ENGINE
    }

    /// Starts the `cpal` audio stream on a dedicated thread so COM/WASAPI never
    /// interferes with Unity's main thread or `DllMain`.
    pub fn ensure_started(&self) {
        if self.started.swap(true, Ordering::AcqRel) {
            return;
        }

        let mixer = self.mixer.clone();
        std::thread::Builder::new()
            .name("hachimi_music_audio".to_owned())
            .spawn(move || {
                run_audio_thread(mixer);
            })
            .ok();
    }

    pub fn sync_config(&self, enabled: bool) {
        if let Ok(mut guard) = self.mixer.lock() {
            guard.enabled = enabled;
        }
    }

    pub fn clear_cache(&self) {
        if let Ok(mut cache) = GLOBAL_CACHE.lock() {
            cache.clear();
        }
    }

    /// Starts or prepares a replacement track for `player_handle`.
    #[allow(clippy::too_many_arguments)]
    pub fn start_or_prepare_voice(
        &self,
        player_handle: usize,
        playback_id: u32,
        cue_label: String,
        file_path: PathBuf,
        loop_spec: LoopSpec,
        default_loop: bool,
        start_time_ms: i64,
        track_volume: f32,
        player_volume: f32,
        category_names: Vec<String>,
        category_ids: Vec<i32>,
        game_option_category: usize,
        initial_paused: bool,
        prepared: bool,
        fade_in_ms: u32,
        replace_fade_out_ms: u32,
    ) {
        self.ensure_started();

        let generation = self.next_generation.fetch_add(1, Ordering::Relaxed);
        let out_sr = {
            let mut m = self.mixer.lock().unwrap_or_else(|e| e.into_inner());
            m.player_generations.insert(player_handle, generation);
            m.canceled_playbacks.remove(&playback_id);
            let sr = m.out_sample_rate;
            // Fade out any previous voice owned by this player
            for v in &mut m.voices {
                if v.player_handle == player_handle && !v.fading_out {
                    v.begin_fade_out(replace_fade_out_ms, sr);
                }
            }
            sr
        };

        // Fast path: check decoded PCM cache
        let cached = GLOBAL_CACHE
            .lock()
            .ok()
            .and_then(|mut c| c.get_cached(&file_path));

        if let Some(track) = cached {
            self.insert_decoded_voice(
                generation,
                player_handle,
                playback_id,
                cue_label,
                track,
                loop_spec,
                default_loop,
                start_time_ms,
                track_volume,
                player_volume,
                category_names,
                category_ids,
                game_option_category,
                initial_paused,
                prepared,
                fade_in_ms,
                out_sr,
            );
            return;
        }

        // Decode off-thread so game audio hooks never hitch on disk/CPU decode
        let start_instant = Instant::now();
        std::thread::Builder::new()
            .name("hachimi_music_decode".to_owned())
            .spawn(move || {
                let decoded = match decode_file(&file_path) {
                    Ok(t) => Arc::new(t),
                    Err(e) => {
                        log_error!("Failed to decode {:?}: {}", file_path, e);
                        return;
                    }
                };

                if let Ok(mut cache) = GLOBAL_CACHE.lock() {
                    cache.insert(&file_path, decoded.clone());
                }

                let elapsed_ms = if prepared || initial_paused {
                    0
                } else {
                    start_instant.elapsed().as_millis() as i64
                };

                AudioEngine::global().insert_decoded_voice(
                    generation,
                    player_handle,
                    playback_id,
                    cue_label,
                    decoded,
                    loop_spec,
                    default_loop,
                    start_time_ms + elapsed_ms,
                    track_volume,
                    player_volume,
                    category_names,
                    category_ids,
                    game_option_category,
                    initial_paused,
                    prepared,
                    fade_in_ms,
                    out_sr,
                );
            })
            .ok();
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_decoded_voice(
        &self,
        generation: u64,
        player_handle: usize,
        playback_id: u32,
        cue_label: String,
        track: Arc<DecodedTrack>,
        loop_spec: LoopSpec,
        default_loop: bool,
        start_time_ms: i64,
        track_volume: f32,
        player_volume: f32,
        category_names: Vec<String>,
        category_ids: Vec<i32>,
        game_option_category: usize,
        initial_paused: bool,
        prepared: bool,
        fade_in_ms: u32,
        out_sr: u32,
    ) {
        let resolved_loop = loop_spec.resolve_loop(track.sample_rate, track.total_frames, default_loop);

        let mut m = self.mixer.lock().unwrap_or_else(|e| e.into_inner());
        let current_gen = m.player_generations.get(&player_handle).copied().unwrap_or(0);
        if current_gen != generation {
            return;
        }
        if playback_id != 0 && m.canceled_playbacks.contains(&playback_id) {
            return;
        }

        let voice_id = m.next_voice_id;
        m.next_voice_id += 1;

        let voice = Voice::new(
            voice_id,
            player_handle,
            playback_id,
            cue_label,
            track,
            resolved_loop,
            start_time_ms,
            track_volume,
            player_volume,
            category_names,
            category_ids,
            game_option_category,
            initial_paused,
            prepared,
            fade_in_ms,
            out_sr,
        );
        m.voices.push(voice);
    }

    pub fn set_player_volume(&self, player_handle: usize, volume: f32) {
        if let Ok(mut m) = self.mixer.lock() {
            for v in &mut m.voices {
                if v.player_handle == player_handle {
                    v.player_volume = volume.clamp(0.0, 2.0);
                }
            }
        }
    }

    pub fn stop_player(&self, player_handle: usize, fade_ms: u32) {
        if let Ok(mut m) = self.mixer.lock() {
            let next_gen = self.next_generation.fetch_add(1, Ordering::Relaxed);
            m.player_generations.insert(player_handle, next_gen);
            let sr = m.out_sample_rate;
            if fade_ms == 0 {
                m.voices.retain(|v| v.player_handle != player_handle);
            } else {
                for v in &mut m.voices {
                    if v.player_handle == player_handle {
                        v.begin_fade_out(fade_ms, sr);
                    }
                }
            }
        }
    }

    pub fn stop_playback(&self, playback_id: u32, fade_ms: u32) {
        if playback_id == 0 {
            return;
        }
        if let Ok(mut m) = self.mixer.lock() {
            m.canceled_playbacks.insert(playback_id);
            let sr = m.out_sample_rate;
            if fade_ms == 0 {
                m.voices.retain(|v| v.playback_id != playback_id);
            } else {
                for v in &mut m.voices {
                    if v.playback_id == playback_id {
                        v.begin_fade_out(fade_ms, sr);
                    }
                }
            }
        }
    }

    pub fn pause_player(&self, player_handle: usize, paused: bool) {
        if let Ok(mut m) = self.mixer.lock() {
            for v in &mut m.voices {
                if v.player_handle == player_handle {
                    v.paused = paused;
                }
            }
        }
    }

    pub fn resume_player(&self, player_handle: usize) {
        if let Ok(mut m) = self.mixer.lock() {
            for v in &mut m.voices {
                if v.player_handle == player_handle {
                    v.paused = false;
                    v.prepared = false;
                }
            }
        }
    }

    pub fn pause_playback(&self, playback_id: u32, paused: bool) {
        if playback_id == 0 {
            return;
        }
        if let Ok(mut m) = self.mixer.lock() {
            for v in &mut m.voices {
                if v.playback_id == playback_id {
                    v.paused = paused;
                }
            }
        }
    }

    pub fn resume_playback(&self, playback_id: u32) {
        if playback_id == 0 {
            return;
        }
        if let Ok(mut m) = self.mixer.lock() {
            for v in &mut m.voices {
                if v.playback_id == playback_id {
                    v.paused = false;
                    v.prepared = false;
                }
            }
        }
    }

    pub fn destroy_player(&self, player_handle: usize) {
        self.stop_player(player_handle, 0);
        if let Ok(mut m) = self.mixer.lock() {
            m.player_generations.remove(&player_handle);
        }
    }

    pub fn set_category_volume_by_name(&self, name: &str, volume: f32) {
        if let Ok(mut m) = self.mixer.lock() {
            m.category_volumes_by_name
                .insert(name.to_ascii_lowercase(), volume.clamp(0.0, 2.0));
        }
    }

    pub fn set_category_volume_by_id(&self, id: i32, volume: f32) {
        if let Ok(mut m) = self.mixer.lock() {
            m.category_volumes_by_id.insert(id, volume.clamp(0.0, 2.0));
        }
    }

    pub fn set_category_mute_by_name(&self, name: &str, muted: bool) {
        if let Ok(mut m) = self.mixer.lock() {
            m.category_mutes_by_name
                .insert(name.to_ascii_lowercase(), muted);
        }
    }

    pub fn set_category_mute_by_id(&self, id: i32, muted: bool) {
        if let Ok(mut m) = self.mixer.lock() {
            m.category_mutes_by_id.insert(id, muted);
        }
    }

    pub fn set_category_pause_by_name(&self, name: &str, paused: bool) {
        if let Ok(mut m) = self.mixer.lock() {
            m.category_paused_by_name
                .insert(name.to_ascii_lowercase(), paused);
        }
    }

    pub fn set_category_pause_by_id(&self, id: i32, paused: bool) {
        if let Ok(mut m) = self.mixer.lock() {
            m.category_paused_by_id.insert(id, paused);
        }
    }

    pub fn set_category_solo_by_name(&self, name: &str, solo: bool, mute_volume: f32) {
        if let Ok(mut m) = self.mixer.lock() {
            let key = name.to_ascii_lowercase();
            if solo {
                m.solo_categories_by_name
                    .insert(key, mute_volume.clamp(0.0, 1.0));
            } else {
                m.solo_categories_by_name.remove(&key);
            }
        }
    }

    pub fn set_category_solo_by_id(&self, id: i32, solo: bool, mute_volume: f32) {
        if let Ok(mut m) = self.mixer.lock() {
            if solo {
                m.solo_categories_by_id
                    .insert(id, mute_volume.clamp(0.0, 1.0));
            } else {
                m.solo_categories_by_id.remove(&id);
            }
        }
    }

    pub fn stop_by_category_name(&self, name: &str, fade_ms: u32) {
        let key = name.to_ascii_lowercase();
        if let Ok(mut m) = self.mixer.lock() {
            let sr = m.out_sample_rate;
            if fade_ms == 0 {
                m.voices
                    .retain(|v| !v.category_names.iter().any(|n| n == &key));
            } else {
                for v in &mut m.voices {
                    if v.category_names.iter().any(|n| n == &key) {
                        v.begin_fade_out(fade_ms, sr);
                    }
                }
            }
        }
    }

    pub fn stop_by_category_id(&self, id: i32, fade_ms: u32) {
        if let Ok(mut m) = self.mixer.lock() {
            let sr = m.out_sample_rate;
            if fade_ms == 0 {
                m.voices.retain(|v| !v.category_ids.contains(&id));
            } else {
                for v in &mut m.voices {
                    if v.category_ids.contains(&id) {
                        v.begin_fade_out(fade_ms, sr);
                    }
                }
            }
        }
    }

    pub fn stop_all(&self, fade_ms: u32) {
        if let Ok(mut m) = self.mixer.lock() {
            let sr = m.out_sample_rate;
            if fade_ms == 0 {
                m.voices.clear();
            } else {
                for v in &mut m.voices {
                    v.begin_fade_out(fade_ms, sr);
                }
            }
        }
    }

    pub fn set_global_bus_volume(&self, volume: f32) {
        if let Ok(mut m) = self.mixer.lock() {
            m.global_bus_volume = volume.clamp(0.0, 2.0);
        }
    }

    pub fn set_global_listener_volume(&self, volume: f32) {
        if let Ok(mut m) = self.mixer.lock() {
            m.global_listener_volume = volume.clamp(0.0, 2.0);
        }
    }

    pub fn set_global_listener_paused(&self, paused: bool) {
        if let Ok(mut m) = self.mixer.lock() {
            m.global_listener_paused = paused;
        }
    }

    pub fn set_game_option_volume(&self, category: usize, volume: f32, muted: bool) {
        if category < GAME_CAT_COUNT {
            if let Ok(mut m) = self.mixer.lock() {
                m.game_option_volumes[category] = volume.clamp(0.0, 2.0);
                m.game_option_mutes[category] = muted;
            }
        }
    }

    pub fn has_active_voices(&self) -> bool {
        self.mixer
            .lock()
            .map(|m| m.voices.iter().any(|v| !v.finished && !v.fading_out))
            .unwrap_or(false)
    }

    pub fn active_sync_targets(&self) -> (Vec<u32>, Vec<i32>) {
        let Ok(m) = self.mixer.lock() else {
            return (Vec::new(), Vec::new());
        };
        let mut playbacks = Vec::new();
        let mut cat_ids = Vec::new();
        for v in &m.voices {
            if v.finished || v.fading_out {
                continue;
            }
            if v.playback_id != 0 && !playbacks.contains(&v.playback_id) {
                playbacks.push(v.playback_id);
            }
            for &id in &v.category_ids {
                if !cat_ids.contains(&id) {
                    cat_ids.push(id);
                }
            }
        }
        (playbacks, cat_ids)
    }

    pub fn sync_cri_playback_paused(&self, playback_id: u32, paused: bool) {
        if playback_id == 0 {
            return;
        }
        if let Ok(mut m) = self.mixer.lock() {
            for v in &mut m.voices {
                if v.playback_id == playback_id {
                    v.cri_playback_paused = paused;
                }
            }
        }
    }

    pub fn active_voices_snapshot(&self) -> Vec<VoiceSnapshot> {
        let Ok(m) = self.mixer.lock() else {
            return Vec::new();
        };
        m.voices
            .iter()
            .filter(|v| !v.finished && !v.fading_out)
            .map(|v| {
                let sr = v.track.sample_rate.max(1) as f64;
                VoiceSnapshot {
                    cue_label: v.cue_label.clone(),
                    player_handle: v.player_handle,
                    playback_id: v.playback_id,
                    pos_sec: v.pos_frames / sr,
                    total_sec: v.track.total_frames as f64 / sr,
                    loop_enabled: v.loop_enabled,
                    paused: v.paused || v.cri_playback_paused,
                    prepared: v.prepared,
                }
            })
            .collect()
    }
}

fn run_audio_thread(mixer: Arc<Mutex<MixerState>>) {
    let host = cpal::default_host();
    let Some(device) = host.default_output_device() else {
        log_warn!("No default audio output device found");
        return;
    };

    let Ok(supported_config) = device.default_output_config() else {
        log_warn!("Failed to query default audio output config");
        return;
    };

    let sample_format = supported_config.sample_format();
    let config: cpal::StreamConfig = supported_config.into();
    let channels = config.channels as usize;
    let sample_rate = config.sample_rate.0;

    if let Ok(mut m) = mixer.lock() {
        m.out_sample_rate = sample_rate;
    }

    log_info!(
        "Initialized audio output: {} Hz, {} ch, {:?}",
        sample_rate,
        channels,
        sample_format
    );

    let err_fn = |err| {
        log_error!("CPAL audio stream error: {}", err);
    };

    let mixer_cb = mixer.clone();
    let stream = match sample_format {
        cpal::SampleFormat::F32 => device.build_output_stream(
            &config,
            move |data: &mut [f32], _| {
                if let Ok(mut m) = mixer_cb.try_lock() {
                    m.render(data, channels);
                } else {
                    data.fill(0.0);
                }
            },
            err_fn,
            None,
        ),
        cpal::SampleFormat::I16 => {
            let mut scratch = Vec::new();
            device.build_output_stream(
                &config,
                move |data: &mut [i16], _| {
                    scratch.resize(data.len(), 0.0f32);
                    if let Ok(mut m) = mixer_cb.try_lock() {
                        m.render(&mut scratch, channels);
                    } else {
                        scratch.fill(0.0);
                    }
                    for (dst, &src) in data.iter_mut().zip(scratch.iter()) {
                        *dst = (src.clamp(-1.0, 1.0) * i16::MAX as f32) as i16;
                    }
                },
                err_fn,
                None,
            )
        }
        cpal::SampleFormat::U16 => {
            let mut scratch = Vec::new();
            device.build_output_stream(
                &config,
                move |data: &mut [u16], _| {
                    scratch.resize(data.len(), 0.0f32);
                    if let Ok(mut m) = mixer_cb.try_lock() {
                        m.render(&mut scratch, channels);
                    } else {
                        scratch.fill(0.0);
                    }
                    for (dst, &src) in data.iter_mut().zip(scratch.iter()) {
                        let norm = (src.clamp(-1.0, 1.0) + 1.0) * 0.5;
                        *dst = (norm * u16::MAX as f32) as u16;
                    }
                },
                err_fn,
                None,
            )
        }
        other => {
            log_warn!("Unsupported cpal sample format: {:?}", other);
            return;
        }
    };

    let Ok(stream) = stream else {
        log_error!("Failed to build cpal output stream");
        return;
    };

    if let Err(e) = stream.play() {
        log_error!("Failed to start cpal output stream: {}", e);
        return;
    }

    loop {
        std::thread::sleep(std::time::Duration::from_secs(3600));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ramp_track(sample_rate: u32, frames: u64) -> Arc<DecodedTrack> {
        let mut samples = Vec::with_capacity((frames * 2) as usize);
        for i in 0..frames {
            let val = (i as f32) / (frames as f32);
            samples.push(val);
            samples.push(-val);
        }
        Arc::new(DecodedTrack {
            samples: Arc::new(samples),
            sample_rate,
            total_frames: frames,
        })
    }

    #[test]
    fn sample_accurate_loop_continuity_native_rate() {
        let track = ramp_track(48_000, 10);
        // Loop frames [3..7) -> frames 3, 4, 5, 6, 3, 4, 5, 6, ...
        let resolved = ResolvedLoop {
            enabled: true,
            start_frame: 3,
            end_frame: 7,
        };
        let voice = Voice::new(
            1,
            100,
            1,
            "test".to_owned(),
            track.clone(),
            resolved,
            0,
            1.0,
            1.0,
            Vec::new(),
            Vec::new(),
            GAME_CAT_BGM,
            false,
            false,
            0,
            48_000,
        );

        let mut mixer = MixerState {
            out_sample_rate: 48_000,
            enabled: true,
            ..Default::default()
        };
        mixer.voices.push(voice);
        // Prime current_gain to 1.0 to verify exact frame sequence without ramp skew
        mixer.voices[0].current_gain = 1.0;

        let mut out = vec![0.0f32; 12 * 2];
        mixer.render(&mut out, 2);

        let expected_frames = [0usize, 1, 2, 3, 4, 5, 6, 3, 4, 5, 6, 3];
        for (i, &ef) in expected_frames.iter().enumerate() {
            let expected_l = track.samples[ef * 2];
            assert!(
                (out[i * 2] - expected_l).abs() < 1e-5,
                "frame {} mismatch: got {}, expected {} (loop frame {})",
                i,
                out[i * 2],
                expected_l,
                ef
            );
        }
    }

    #[test]
    fn sample_accurate_loop_resampled_44100_to_48000() {
        let track = ramp_track(44_100, 100);
        let resolved = ResolvedLoop {
            enabled: true,
            start_frame: 20,
            end_frame: 80,
        };
        let voice = Voice::new(
            1,
            100,
            1,
            "resampled".to_owned(),
            track,
            resolved,
            0,
            1.0,
            1.0,
            Vec::new(),
            Vec::new(),
            GAME_CAT_BGM,
            false,
            false,
            0,
            48_000,
        );

        let mut mixer = MixerState {
            out_sample_rate: 48_000,
            enabled: true,
            ..Default::default()
        };
        mixer.voices.push(voice);

        let mut out = vec![0.0f32; 4800 * 2];
        mixer.render(&mut out, 2);

        // Voice must still be alive and its pos_frames strictly inside [20, 80)
        assert_eq!(mixer.voices.len(), 1);
        let pos = mixer.voices[0].pos_frames;
        assert!(pos >= 20.0 && pos < 80.0, "pos_frames out of loop range: {}", pos);
    }

    #[test]
    fn pause_seek_volume_and_fade_out() {
        let track = ramp_track(48_000, 48_000);
        let resolved = ResolvedLoop {
            enabled: false,
            start_frame: 0,
            end_frame: 48_000,
        };
        let voice = Voice::new(
            1,
            200,
            42,
            "seek_test".to_owned(),
            track,
            resolved,
            500, // seek to 0.5s -> 24000 frames
            1.0,
            0.5,
            Vec::new(),
            Vec::new(),
            GAME_CAT_BGM,
            false,
            false,
            0,
            48_000,
        );
        assert!((voice.pos_frames - 24_000.0).abs() < 1e-6);

        let mut mixer = MixerState {
            out_sample_rate: 48_000,
            enabled: true,
            ..Default::default()
        };
        mixer.voices.push(voice);

        // Pause -> output is silence and pos_frames does not advance
        mixer.voices[0].paused = true;
        let mut out = vec![0.0f32; 256 * 2];
        mixer.render(&mut out, 2);
        assert!(out.iter().all(|&s| s == 0.0));
        assert!((mixer.voices[0].pos_frames - 24_000.0).abs() < 1e-6);

        // Unpause -> plays and advances
        mixer.voices[0].paused = false;
        mixer.voices[0].current_gain = 0.5;
        mixer.render(&mut out, 2);
        assert!(mixer.voices[0].pos_frames > 24_000.0);
        assert!(out.iter().any(|&s| s.abs() > 0.0));

        // Fade out over 10ms (480 samples) -> removes voice after 512 frames
        mixer.voices[0].begin_fade_out(10, 48_000);
        let mut out_fade = vec![0.0f32; 512 * 2];
        mixer.render(&mut out_fade, 2);
        assert!(mixer.voices.is_empty());
    }

    #[test]
    fn category_id_name_solo_bus_and_listener_sync() {
        let mut samples = vec![1.0f32; 48_000 * 2];
        for s in samples.iter_mut() {
            *s = 0.8;
        }
        let track = Arc::new(DecodedTrack {
            samples: Arc::new(samples),
            sample_rate: 48_000,
            total_frames: 48_000,
        });
        let resolved = ResolvedLoop {
            enabled: true,
            start_frame: 0,
            end_frame: 48_000,
        };

        let mut mixer = MixerState {
            out_sample_rate: 48_000,
            enabled: true,
            ..Default::default()
        };
        mixer.voices.push(Voice::new(
            1,
            300,
            77,
            "bgm_cat".to_owned(),
            track.clone(),
            resolved,
            0,
            1.0,
            1.0,
            vec!["BGM".to_owned()],
            vec![5],
            GAME_CAT_BGM,
            false,
            false,
            0,
            48_000,
        ));
        mixer.voices[0].current_gain = 1.0;

        // Baked category ID volume (0.5) & inferred lowercase name "bgm" (0.5) -> 0.25 gain
        mixer.category_volumes_by_id.insert(5, 0.5);
        mixer.category_volumes_by_name.insert("bgm".to_owned(), 0.5);
        mixer.voices[0].current_gain = 0.25;
        let mut out = vec![0.0f32; 64 * 2];
        mixer.render(&mut out, 2);
        assert!((out[0] - 0.2).abs() < 1e-4);

        // Category mute -> target gain drops to 0.0
        mixer.category_mutes_by_id.insert(5, true);
        mixer.voices[0].current_gain = 0.0;
        mixer.render(&mut out, 2);
        assert!(out.iter().all(|&s| s == 0.0));
        mixer.category_mutes_by_id.insert(5, false);

        // Solo another category ID (9) with mute_volume 0.0 -> mutes our voice (id 5)
        mixer.solo_categories_by_id.insert(9, 0.0);
        mixer.voices[0].current_gain = 0.0;
        mixer.render(&mut out, 2);
        assert!(out.iter().all(|&s| s == 0.0));
        mixer.solo_categories_by_id.clear();

        // Global ASR bus + AudioListener pause
        mixer.global_bus_volume = 0.5;
        mixer.global_listener_volume = 0.5;
        mixer.global_listener_paused = true;
        let prev_pos = mixer.voices[0].pos_frames;
        mixer.render(&mut out, 2);
        assert!((mixer.voices[0].pos_frames - prev_pos).abs() < 1e-6);
        assert!(out.iter().all(|&s| s == 0.0));

        // Unpause listener, pause CRI playback handle -> stays paused
        mixer.global_listener_paused = false;
        mixer.voices[0].cri_playback_paused = true;
        mixer.render(&mut out, 2);
        assert!((mixer.voices[0].pos_frames - prev_pos).abs() < 1e-6);
        mixer.voices[0].cri_playback_paused = false;

        // Resume -> plays with 0.5 * 0.5 (categories) * 0.5 (bus) * 0.5 (listener) = 0.0625 gain
        mixer.voices[0].current_gain = 0.0625;
        mixer.render(&mut out, 2);
        assert!(mixer.voices[0].pos_frames > prev_pos);
        assert!((out[0] - 0.05).abs() < 1e-4);
    }

    #[test]
    fn stop_by_category_and_stop_all() {
        let track = ramp_track(48_000, 1000);
        let resolved = ResolvedLoop {
            enabled: true,
            start_frame: 0,
            end_frame: 1000,
        };
        let eng = AudioEngine::new();
        {
            let mut m = eng.mixer.lock().unwrap();
            m.voices.push(Voice::new(
                1,
                1,
                1,
                "a".to_owned(),
                track.clone(),
                resolved,
                0,
                1.0,
                1.0,
                vec!["bgm".to_owned()],
                vec![1],
                GAME_CAT_BGM,
                false,
                false,
                0,
                48_000,
            ));
            m.voices.push(Voice::new(
                2,
                2,
                2,
                "b".to_owned(),
                track,
                resolved,
                0,
                1.0,
                1.0,
                vec!["live".to_owned()],
                vec![2],
                GAME_CAT_LIVE,
                false,
                false,
                0,
                48_000,
            ));
        }

        eng.stop_by_category_id(1, 0);
        assert_eq!(eng.active_voices_snapshot().len(), 1);
        assert_eq!(eng.active_voices_snapshot()[0].cue_label, "b");

        eng.stop_all(0);
        assert!(!eng.has_active_voices());
    }

    #[test]
    fn game_option_bgm_and_live_volume_and_mute_sync() {
        let track = Arc::new(DecodedTrack {
            samples: Arc::new(vec![1.0f32; 48_000 * 2]),
            sample_rate: 48_000,
            total_frames: 48_000,
        });
        let resolved = ResolvedLoop {
            enabled: true,
            start_frame: 0,
            end_frame: 48_000,
        };

        let mut mixer = MixerState {
            out_sample_rate: 48_000,
            enabled: true,
            ..Default::default()
        };
        mixer.voices.push(Voice::new(
            1,
            10,
            1,
            "bgm_track".to_owned(),
            track.clone(),
            resolved,
            0,
            1.0,
            1.0,
            Vec::new(),
            Vec::new(),
            GAME_CAT_BGM,
            false,
            false,
            0,
            48_000,
        ));
        mixer.voices.push(Voice::new(
            2,
            20,
            2,
            "live_track".to_owned(),
            track,
            resolved,
            0,
            1.0,
            1.0,
            Vec::new(),
            Vec::new(),
            GAME_CAT_LIVE,
            false,
            false,
            0,
            48_000,
        ));

        let mut out = vec![0.0f32; 64 * 2];

        // Scale BGM down to 0.25 without affecting Live (still 1.0)
        mixer.game_option_volumes[GAME_CAT_BGM] = 0.25;
        mixer.game_option_volumes[GAME_CAT_LIVE] = 1.0;
        mixer.voices[0].current_gain = 0.25;
        mixer.voices[1].current_gain = 1.0;
        assert!((mixer.effective_category_volume(&mixer.voices[0]) - 0.25).abs() < 1e-6);
        assert!((mixer.effective_category_volume(&mixer.voices[1]) - 1.0).abs() < 1e-6);

        // Mute Live without affecting BGM
        mixer.game_option_mutes[GAME_CAT_LIVE] = true;
        mixer.voices[1].current_gain = 0.0;
        assert!(!mixer.is_category_muted(&mixer.voices[0]));
        assert!(mixer.is_category_muted(&mixer.voices[1]));

        // Mute BGM too -> full silence
        mixer.game_option_mutes[GAME_CAT_BGM] = true;
        mixer.voices[0].current_gain = 0.0;
        mixer.render(&mut out, 2);
        assert!(out.iter().all(|&s| s == 0.0));

        // Unmute BGM -> restores output at 0.25
        mixer.game_option_mutes[GAME_CAT_BGM] = false;
        mixer.voices[0].current_gain = 0.25;
        mixer.render(&mut out, 2);
        assert!((out[0] - 0.25).abs() < 1e-4);
    }
}
