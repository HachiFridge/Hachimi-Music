//! Plugin configuration, JSON loop timestamp schema, and `music/` folder scanner.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};

use crate::{log_error, log_info, log_warn};

pub const CONFIG_FILE_NAME: &str = "config.json";
pub const DUMPED_TRACKS_FILE_NAME: &str = "dumped_tracks.json";
pub const OBSERVED_CUES_FILE_NAME: &str = "observed_cues.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct MusicConfig {
    pub enabled: bool,
    pub auto_scan_files: bool,
    pub default_fade_ms: u32,
    pub log_cues: bool,
    pub dump_all_sound_categories: bool,
    pub tracks: BTreeMap<String, TrackConfig>,
}

impl Default for MusicConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            auto_scan_files: true,
            default_fade_ms: 50,
            log_cues: false,
            dump_all_sound_categories: false,
            tracks: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TrackConfig {
    pub file: Option<String>,
    pub enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub volume: Option<f32>,
    #[serde(rename = "loop")]
    pub loop_enabled: Option<bool>,
    pub loop_start_samples: Option<u64>,
    pub loop_end_samples: Option<u64>,
    pub loop_start_ms: Option<f64>,
    pub loop_end_ms: Option<f64>,
    pub loop_start: Option<f64>,
    pub loop_end: Option<f64>,
}

impl Default for TrackConfig {
    fn default() -> Self {
        Self {
            file: None,
            enabled: true,
            volume: None,
            loop_enabled: None,
            loop_start_samples: None,
            loop_end_samples: None,
            loop_start_ms: None,
            loop_end_ms: None,
            loop_start: None,
            loop_end: None,
        }
    }
}

/// Optional `<audio_stem>.json` sidecar next to an auto-scanned audio file.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct SidecarConfig {
    pub enabled: Option<bool>,
    pub volume: Option<f32>,
    #[serde(rename = "loop")]
    pub loop_enabled: Option<bool>,
    pub loop_start_samples: Option<u64>,
    pub loop_end_samples: Option<u64>,
    pub loop_start_ms: Option<f64>,
    pub loop_end_ms: Option<f64>,
    pub loop_start: Option<f64>,
    pub loop_end: Option<f64>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct LoopSpec {
    pub loop_enabled: Option<bool>,
    pub loop_start_samples: Option<u64>,
    pub loop_end_samples: Option<u64>,
    pub loop_start_ms: Option<f64>,
    pub loop_end_ms: Option<f64>,
    pub loop_start: Option<f64>,
    pub loop_end: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResolvedLoop {
    pub enabled: bool,
    pub start_frame: u64,
    pub end_frame: u64,
}

impl LoopSpec {
    pub fn from_track_config(cfg: &TrackConfig) -> Self {
        Self {
            loop_enabled: cfg.loop_enabled,
            loop_start_samples: cfg.loop_start_samples,
            loop_end_samples: cfg.loop_end_samples,
            loop_start_ms: cfg.loop_start_ms,
            loop_end_ms: cfg.loop_end_ms,
            loop_start: cfg.loop_start,
            loop_end: cfg.loop_end,
        }
    }

    pub fn from_sidecar(sidecar: &SidecarConfig) -> Self {
        Self {
            loop_enabled: sidecar.loop_enabled,
            loop_start_samples: sidecar.loop_start_samples,
            loop_end_samples: sidecar.loop_end_samples,
            loop_start_ms: sidecar.loop_start_ms,
            loop_end_ms: sidecar.loop_end_ms,
            loop_start: sidecar.loop_start,
            loop_end: sidecar.loop_end,
        }
    }

    pub fn has_explicit_bounds(&self) -> bool {
        self.loop_start_samples.is_some()
            || self.loop_end_samples.is_some()
            || self.loop_start_ms.is_some()
            || self.loop_end_ms.is_some()
            || self.loop_start.is_some()
            || self.loop_end.is_some()
    }

    /// Resolves loop boundaries in PCM frames for a track with `sample_rate` and `total_frames`.
    /// Priority: `*_samples` > `*_ms` > `loop_start`/`loop_end` (seconds).
    pub fn resolve_loop(&self, sample_rate: u32, total_frames: u64, default_loop: bool) -> ResolvedLoop {
        if total_frames == 0 || sample_rate == 0 {
            return ResolvedLoop {
                enabled: false,
                start_frame: 0,
                end_frame: 0,
            };
        }

        let enabled = match self.loop_enabled {
            Some(b) => b,
            None => {
                if self.has_explicit_bounds() {
                    true
                } else {
                    default_loop
                }
            }
        };

        if !enabled {
            return ResolvedLoop {
                enabled: false,
                start_frame: 0,
                end_frame: total_frames,
            };
        }

        let sr = sample_rate as f64;

        let raw_start = if let Some(s) = self.loop_start_samples {
            s
        } else if let Some(ms) = self.loop_start_ms {
            if ms.is_finite() && ms > 0.0 {
                ((ms / 1000.0) * sr).round() as u64
            } else {
                0
            }
        } else if let Some(sec) = self.loop_start {
            if sec.is_finite() && sec > 0.0 {
                (sec * sr).round() as u64
            } else {
                0
            }
        } else {
            0
        };

        let raw_end = if let Some(s) = self.loop_end_samples {
            s
        } else if let Some(ms) = self.loop_end_ms {
            if ms.is_finite() && ms > 0.0 {
                ((ms / 1000.0) * sr).round() as u64
            } else {
                total_frames
            }
        } else if let Some(sec) = self.loop_end {
            if sec.is_finite() && sec > 0.0 {
                (sec * sr).round() as u64
            } else {
                total_frames
            }
        } else {
            total_frames
        };

        let start_frame = raw_start.min(total_frames.saturating_sub(1));
        let end_frame = raw_end.min(total_frames);

        if end_frame <= start_frame {
            return ResolvedLoop {
                enabled: false,
                start_frame: 0,
                end_frame: total_frames,
            };
        }

        ResolvedLoop {
            enabled: true,
            start_frame,
            end_frame,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ResolvedTrackEntry {
    pub key: String,
    pub file_path: PathBuf,
    pub file_display: String,
    pub enabled: bool,
    pub volume: f32,
    pub loop_spec: LoopSpec,
    pub is_explicit: bool,
}

#[derive(Debug, Clone, Default)]
pub struct TrackRegistry {
    pub music_dir: PathBuf,
    pub config: MusicConfig,
    /// Normalized lowercase key -> resolved entry
    entries_by_key: HashMap<String, ResolvedTrackEntry>,
    /// Ordered unique list for GUI display
    pub display_entries: Vec<ResolvedTrackEntry>,
}

static REGISTRY: Lazy<RwLock<Arc<TrackRegistry>>> =
    Lazy::new(|| RwLock::new(Arc::new(TrackRegistry::default())));

fn audio_ext_priority(path: &Path) -> Option<u8> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "wav" => Some(4),
        "flac" => Some(3),
        "ogg" => Some(2),
        "mp3" => Some(1),
        _ => None,
    }
}

fn normalize_key(key: &str) -> String {
    key.trim()
        .replace('\\', "/")
        .trim_matches('/')
        .to_ascii_lowercase()
}

fn resolve_audio_path(music_dir: &Path, raw: &str) -> PathBuf {
    let p = PathBuf::from(raw);
    if p.is_absolute() {
        p
    } else {
        music_dir.join(p)
    }
}

fn sanitize_volume(raw: Option<f32>) -> Option<f32> {
    raw.filter(|v| v.is_finite()).map(|v| v.clamp(0.0, 2.0))
}

fn load_sidecar_for_audio(audio_path: &Path) -> Option<SidecarConfig> {
    let sidecar_path = audio_path.with_extension("json");
    if !sidecar_path.is_file() {
        return None;
    }
    let text = match fs::read_to_string(&sidecar_path) {
        Ok(s) => s,
        Err(e) => {
            log_warn!("Failed to read sidecar {:?}: {}", sidecar_path, e);
            return None;
        }
    };
    match serde_json::from_str::<SidecarConfig>(&text) {
        Ok(cfg) => Some(cfg),
        Err(e) => {
            log_warn!("Failed to parse sidecar {:?}: {}", sidecar_path, e);
            None
        }
    }
}

fn collect_audio_files_recursive(
    root: &Path,
    dir: &Path,
    out: &mut Vec<(PathBuf, String, u8)>,
) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
    entries.sort();

    for path in entries {
        if path.is_dir() {
            collect_audio_files_recursive(root, &path, out);
            continue;
        }
        let Some(prio) = audio_ext_priority(&path) else {
            continue;
        };
        let Ok(rel) = path.strip_prefix(root) else {
            continue;
        };
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        out.push((path, rel_str, prio));
    }
}

impl TrackRegistry {
    pub fn load_from_dir(music_dir: PathBuf) -> Self {
        if let Err(e) = fs::create_dir_all(&music_dir) {
            log_error!("Failed to create music dir {:?}: {}", music_dir, e);
        }

        let config_path = music_dir.join(CONFIG_FILE_NAME);
        let config = if config_path.is_file() {
            match fs::read_to_string(&config_path) {
                Ok(raw) => match serde_json::from_str::<MusicConfig>(&raw) {
                    Ok(cfg) => cfg,
                    Err(e) => {
                        log_error!("Failed to parse {:?}: {} (using defaults)", config_path, e);
                        MusicConfig::default()
                    }
                },
                Err(e) => {
                    log_error!("Failed to read {:?}: {}", config_path, e);
                    MusicConfig::default()
                }
            }
        } else {
            let default_cfg = MusicConfig::default();
            if let Ok(pretty) = serde_json::to_string_pretty(&default_cfg) {
                let _ = fs::write(&config_path, pretty);
            }
            default_cfg
        };

        let mut entries_by_key: HashMap<String, ResolvedTrackEntry> = HashMap::new();
        let mut key_priority: HashMap<String, u8> = HashMap::new();
        let mut display_entries: Vec<ResolvedTrackEntry> = Vec::new();

        if config.auto_scan_files {
            let mut found = Vec::new();
            collect_audio_files_recursive(&music_dir, &music_dir, &mut found);

            for (abs_path, rel_str, prio) in found {
                let stem = abs_path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("")
                    .to_owned();
                if stem.is_empty() {
                    continue;
                }

                let rel_without_ext = Path::new(&rel_str)
                    .with_extension("")
                    .to_string_lossy()
                    .replace('\\', "/");

                let sidecar = load_sidecar_for_audio(&abs_path);
                let (enabled, volume, loop_spec) = match sidecar {
                    Some(sc) => (
                        sc.enabled.unwrap_or(true),
                        sanitize_volume(sc.volume).unwrap_or(1.0),
                        LoopSpec::from_sidecar(&sc),
                    ),
                    None => (true, 1.0, LoopSpec::default()),
                };

                let entry = ResolvedTrackEntry {
                    key: rel_without_ext.clone(),
                    file_path: abs_path,
                    file_display: rel_str,
                    enabled,
                    volume,
                    loop_spec,
                    is_explicit: false,
                };

                let rel_key = normalize_key(&rel_without_ext);
                let stem_key = normalize_key(&stem);

                let should_insert_rel = key_priority.get(&rel_key).copied().unwrap_or(0) < prio;
                if should_insert_rel {
                    key_priority.insert(rel_key.clone(), prio);
                    entries_by_key.insert(rel_key, entry.clone());
                }

                let should_insert_stem = key_priority.get(&stem_key).copied().unwrap_or(0) < prio;
                if should_insert_stem {
                    key_priority.insert(stem_key.clone(), prio);
                    entries_by_key.insert(stem_key, entry.clone());
                }

                if should_insert_rel {
                    display_entries.push(entry);
                }
            }
        }

        // Explicit config.json entries always override auto-scanned ones.
        for (raw_key, track_cfg) in &config.tracks {
            let norm_key = normalize_key(raw_key);
            if norm_key.is_empty() {
                continue;
            }
            let Some(file_str) = track_cfg.file.as_deref().filter(|s| !s.trim().is_empty()) else {
                continue;
            };
            let abs_path = resolve_audio_path(&music_dir, file_str);
            let sidecar_vol = load_sidecar_for_audio(&abs_path).and_then(|sc| sc.volume);
            let entry = ResolvedTrackEntry {
                key: raw_key.clone(),
                file_path: abs_path,
                file_display: file_str.to_owned(),
                enabled: track_cfg.enabled,
                volume: sanitize_volume(track_cfg.volume)
                    .or_else(|| sanitize_volume(sidecar_vol))
                    .unwrap_or(1.0),
                loop_spec: LoopSpec::from_track_config(track_cfg),
                is_explicit: true,
            };
            entries_by_key.insert(norm_key, entry.clone());

            // Replace matching auto-scanned display entry or append
            if let Some(pos) = display_entries
                .iter()
                .position(|e| normalize_key(&e.key) == normalize_key(raw_key))
            {
                display_entries[pos] = entry;
            } else {
                display_entries.push(entry);
            }
        }

        display_entries.sort_by(|a, b| a.key.to_ascii_lowercase().cmp(&b.key.to_ascii_lowercase()));

        Self {
            music_dir,
            config,
            entries_by_key,
            display_entries,
        }
    }

    /// Matches a cue by priority:
    /// 1. `"{cue_sheet}/{cue_name}"`
    /// 2. `"{cue_sheet}:{cue_name}"`
    /// 3. `"{cue_name}"`
    /// 4. `"{cue_sheet}#{cue_id}"`
    /// 5. `"{cue_sheet}"`
    pub fn find_track(
        &self,
        cue_sheet: Option<&str>,
        cue_name: Option<&str>,
        cue_id: Option<i32>,
    ) -> Option<&ResolvedTrackEntry> {
        let mut candidates = Vec::with_capacity(5);
        if let (Some(sheet), Some(name)) = (cue_sheet, cue_name) {
            if !sheet.is_empty() && !name.is_empty() {
                candidates.push(normalize_key(&format!("{sheet}/{name}")));
                candidates.push(normalize_key(&format!("{sheet}:{name}")));
            }
        }
        if let Some(name) = cue_name {
            if !name.is_empty() {
                candidates.push(normalize_key(name));
            }
        }
        if let (Some(sheet), Some(id)) = (cue_sheet, cue_id) {
            if !sheet.is_empty() {
                candidates.push(normalize_key(&format!("{sheet}#{id}")));
            }
        }
        if let Some(sheet) = cue_sheet {
            if !sheet.is_empty() {
                candidates.push(normalize_key(sheet));
            }
        }

        for key in candidates {
            if let Some(entry) = self.entries_by_key.get(&key) {
                if entry.enabled && entry.file_path.is_file() {
                    return Some(entry);
                }
            }
        }
        None
    }

    pub fn track_count(&self) -> usize {
        self.display_entries.iter().filter(|e| e.enabled).count()
    }
}

pub fn init_music_dir(base_dir: &Path) -> Arc<TrackRegistry> {
    let music_dir = base_dir.join("music");
    let reg = Arc::new(TrackRegistry::load_from_dir(music_dir));
    log_info!(
        "Loaded music registry from {:?}: {} track(s) (enabled={}, auto_scan={})",
        reg.music_dir,
        reg.track_count(),
        reg.config.enabled,
        reg.config.auto_scan_files
    );
    *REGISTRY.write().unwrap_or_else(|e| e.into_inner()) = reg.clone();
    reg
}

pub fn current() -> Arc<TrackRegistry> {
    REGISTRY.read().unwrap_or_else(|e| e.into_inner()).clone()
}

pub fn reload() -> Arc<TrackRegistry> {
    let music_dir = {
        let cur = current();
        if !cur.music_dir.as_os_str().is_empty() {
            cur.music_dir.clone()
        } else if let Some(base) = crate::hachimi_api::base_dir() {
            base.join("music")
        } else {
            PathBuf::from("music")
        }
    };
    let reg = Arc::new(TrackRegistry::load_from_dir(music_dir));
    log_info!(
        "Reloaded music registry: {} track(s) active",
        reg.track_count()
    );
    *REGISTRY.write().unwrap_or_else(|e| e.into_inner()) = reg.clone();
    reg
}

pub fn update_and_save_config<F>(mutator: F) -> Result<Arc<TrackRegistry>, String>
where
    F: FnOnce(&mut MusicConfig),
{
    let cur = current();
    let music_dir = cur.music_dir.clone();
    if music_dir.as_os_str().is_empty() {
        return Err("music directory not initialized".to_owned());
    }

    let mut cfg = cur.config.clone();
    mutator(&mut cfg);

    let config_path = music_dir.join(CONFIG_FILE_NAME);
    let json = serde_json::to_string_pretty(&cfg).map_err(|e| e.to_string())?;
    fs::write(&config_path, json).map_err(|e| e.to_string())?;

    Ok(reload())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_test_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "hachimi_music_test_{}_{}",
            name,
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn loop_spec_priority_samples_over_ms_over_seconds() {
        let spec = LoopSpec {
            loop_enabled: None,
            loop_start_samples: Some(48_000),
            loop_end_samples: Some(240_000),
            loop_start_ms: Some(9999.0),
            loop_end_ms: Some(99_999.0),
            loop_start: Some(50.0),
            loop_end: Some(100.0),
        };
        let resolved = spec.resolve_loop(48_000, 480_000, false);
        assert_eq!(
            resolved,
            ResolvedLoop {
                enabled: true,
                start_frame: 48_000,
                end_frame: 240_000,
            }
        );

        let spec_ms = LoopSpec {
            loop_enabled: None,
            loop_start_samples: None,
            loop_end_samples: None,
            loop_start_ms: Some(1500.0),
            loop_end_ms: Some(4500.0),
            loop_start: Some(99.0),
            loop_end: Some(100.0),
        };
        let resolved_ms = spec_ms.resolve_loop(44_100, 441_000, false);
        assert_eq!(resolved_ms.start_frame, 66_150);
        assert_eq!(resolved_ms.end_frame, 198_450);
        assert!(resolved_ms.enabled);

        let spec_sec = LoopSpec {
            loop_enabled: Some(true),
            loop_start_samples: None,
            loop_end_samples: None,
            loop_start_ms: None,
            loop_end_ms: None,
            loop_start: Some(2.5),
            loop_end: Some(10.0),
        };
        let resolved_sec = spec_sec.resolve_loop(48_000, 960_000, false);
        assert_eq!(resolved_sec.start_frame, 120_000);
        assert_eq!(resolved_sec.end_frame, 480_000);
        assert!(resolved_sec.enabled);
    }

    #[test]
    fn loop_spec_clamps_and_handles_disabled() {
        let spec = LoopSpec {
            loop_enabled: Some(false),
            loop_start: Some(1.0),
            loop_end: Some(5.0),
            ..Default::default()
        };
        let res = spec.resolve_loop(48_000, 480_000, true);
        assert!(!res.enabled);

        let invalid_bounds = LoopSpec {
            loop_enabled: Some(true),
            loop_start_samples: Some(400_000),
            loop_end_samples: Some(200_000),
            ..Default::default()
        };
        let res2 = invalid_bounds.resolve_loop(48_000, 480_000, true);
        assert!(!res2.enabled);
    }

    #[test]
    fn auto_scan_sidecar_and_override_priority() {
        let dir = temp_test_dir("scan_override");
        let sub = dir.join("snd_bgm_home_01");
        fs::create_dir_all(&sub).unwrap();

        // Create dummy mp3 and wav for same stem -> wav must win
        fs::write(dir.join("snd_bgm_title.mp3"), b"mp3").unwrap();
        fs::write(dir.join("snd_bgm_title.wav"), b"wav").unwrap();
        fs::write(
            dir.join("snd_bgm_title.json"),
            r#"{"loop": true, "loop_start": 1.25, "loop_end": 12.5, "volume": 0.75}"#,
        )
        .unwrap();

        fs::write(sub.join("bgm_01.ogg"), b"ogg").unwrap();
        fs::write(dir.join("override_target.ogg"), b"ogg").unwrap();

        let cfg = MusicConfig {
            auto_scan_files: true,
            tracks: BTreeMap::from([(
                "snd_bgm_home_01/bgm_01".to_owned(),
                TrackConfig {
                    file: Some("override_target.ogg".to_owned()),
                    volume: Some(0.5),
                    loop_start_ms: Some(500.0),
                    ..Default::default()
                },
            )]),
            ..Default::default()
        };
        fs::write(
            dir.join("config.json"),
            serde_json::to_string_pretty(&cfg).unwrap(),
        )
        .unwrap();

        let reg = TrackRegistry::load_from_dir(dir.clone());

        // Title matched by stem with wav priority & sidecar
        let title = reg.find_track(None, Some("snd_bgm_title"), None).unwrap();
        assert!(title.file_path.ends_with("snd_bgm_title.wav"));
        assert!((title.volume - 0.75).abs() < 1e-6);
        assert_eq!(title.loop_spec.loop_start, Some(1.25));

        // Explicit config.json override wins over auto-scanned sub/bgm_01
        let home = reg
            .find_track(Some("snd_bgm_home_01"), Some("bgm_01"), None)
            .unwrap();
        assert!(home.file_path.ends_with("override_target.ogg"));
        assert!(home.is_explicit);
        assert!((home.volume - 0.5).abs() < 1e-6);
        assert_eq!(home.loop_spec.loop_start_ms, Some(500.0));

        // Auto-scanned track without sidecar defaults volume to 1.0
        let home_fallback = reg
            .find_track(Some("other_sheet"), Some("bgm_01"), None)
            .unwrap();
        assert!(home_fallback.file_path.ends_with("bgm_01.ogg"));
        assert!((home_fallback.volume - 1.0).abs() < 1e-6);

        // Volumes above 2.0 or below 0.0 clamp into 0.0..=2.0
        assert_eq!(sanitize_volume(Some(5.0)), Some(2.0));
        assert_eq!(sanitize_volume(Some(-1.0)), Some(0.0));
        assert_eq!(sanitize_volume(Some(f32::NAN)), None);

        let _ = fs::remove_dir_all(&dir);
    }
}
