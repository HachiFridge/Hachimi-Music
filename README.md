# `hachimi_music` — Custom Music & Loop Timestamp Plugin for Hachimi-Edge

A native Rust plugin for **Hachimi-Edge** (`Hachimi-Edge`) that replaces in-game music and audio cues with custom audio files, supports sample-accurate JSON loop timestamps, synchronizes with the game's audio state and volume sliders, and dumps track metadata and loop points from game archives.

## Features

- **Custom Audio Replacement**: Drop `.wav`, `.ogg`, or `.mp3` files into `hachimi/music/` named after a cue (or map them in `config.json`).
- **Seamless Looping via JSON Timestamps**: Define custom loop points in `config.json` or per-track `<track>.json` sidecar files using sample indices, milliseconds, or seconds.
- **Game Audio & Volume Synchronization**:
  - Automatically follows in-game **Master**, **BGM**, and **Live / Music** volume sliders and mute states (via `Gallop.AudioManager`, CRIWARE category/ASR bus volume controls, and `AudioListener` pause/mute hooks).
  - Replaces tracks stay synced with game pause/resume and cue stop/fade-out events.
- **Per-Track Volume**: Set custom `volume` per track (`0.0` to `2.0`, i.e., up to 200%, defaulting to `1.0`).
- **Built-in Track & Loop Dumper**:
  - Reads the game's `meta` and `master.mdb` databases (including encrypted JP `meta`) as well as preinstalled `.acb` / `.awb` containers in `StreamingAssets`.
  - Extracts loop timestamps from HCA/ADX headers and ACB `WaveformExtensionDataTable` entries into `hachimi/music/dumped_tracks.json`.
- **Observed Cue Tracking**: Logs played BGM/Live cues (and any replaced cues) during gameplay, or all sound categories when `dump_all_sound_categories` is enabled, exportable to `hachimi/music/observed_cues.json`.
- **Hot Reload & Overlay UI**: Built-in **Custom Music** controls in the Hachimi overlay sidebar plus a floating **Music Manager** window for live inspection, cue logging, dumping, and reloading without restarting the game.

## Building

From the repository root:

```powershell
cargo build --release
```

The compiled plugin DLL is output to:

```text
target/release/hachimi_music.dll
```

Run unit tests with:

```powershell
cargo test
```

## Installation

1. Copy `target/release/hachimi_music.dll` into your game's Hachimi plugins folder (typically `<game_dir>/hachimi/plugins/hachimi_music.dll`).
2. Add plugin into Hachimi's `config.json`/`plugins` field
3. Launch the game once (or create `<game_dir>/hachimi/music/`) — the plugin initializes `<game_dir>/hachimi/music/` and generates a default `config.json`.

## Usage & Configuration

All plugin files live inside `<game_dir>/hachimi/music/`.

### 1. Drop-in File Replacement

Place an audio file named after the target cue directly inside `hachimi/music/`:

- Supported extensions: `.wav`, `.ogg`, `.mp3` (WAV takes priority if multiple extensions share the same stem, followed by OGG, then MP3).
- Example: `hachimi/music/snd_bgm_title_02_landscape.ogg`

### 2. Per-Track Sidecar JSON

To configure loop points, volume, or overrides for a drop-in file without editing `config.json`, place a matching `.json` file next to it (e.g., `snd_bgm_title_02_landscape.json`):

```json
{
  "loop": true,
  "loop_start_samples": 240000,
  "loop_end_samples": 4800000,
  "volume": 1.0,
  "fade_in_ms": 0,
  "fade_out_ms": 500
}
```

### 3. `hachimi/music/config.json`

Global settings and explicit cue mappings live in `hachimi/music/config.json`:

```json
{
  "enabled": true,
  "auto_scan_files": true,
  "default_fade_ms": 500,
  "log_cues": false,
  "dump_all_sound_categories": false,
  "tracks": {
    "snd_bgm_title_02_landscape": {
      "file": "custom_title.ogg",
      "loop": true,
      "loop_start": 4.25,
      "loop_end": 98.5,
      "volume": 1.0,
      "fade_in_ms": 0,
      "fade_out_ms": 500
    }
  }
}
```

#### Config Options

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `enabled` | `bool` | `true` | Master toggle for custom music replacement. |
| `auto_scan_files` | `bool` | `true` | Automatically register `<cue_name>.{wav,ogg,mp3}` files in `hachimi/music/`. |
| `default_fade_ms` | `u32` | `500` | Default fade duration (ms) when stopping/fading out a replaced cue. |
| `log_cues` | `bool` | `false` | Log played cues to the Hachimi log. |
| `dump_all_sound_categories` | `bool` | `false` | Include non-BGM/Live categories (SFX, voice, UI) in track dumps and observed cues. |
| `tracks` | `object` | `{}` | Explicit cue-name (or `cue_sheet/cue_name`) overrides. |

#### Track Entry & Loop Timestamp Options

- `file`: Audio filename relative to `hachimi/music/` (in `config.json` `tracks`).
- `enabled`: Enable/disable replacement for this specific track (`true` by default).
- `loop`: Whether the track loops (`true` by default).
- **Loop start/end precedence**:
  1. `loop_start_samples` / `loop_end_samples` (`u64`, sample frame index — most accurate)
  2. `loop_start_ms` / `loop_end_ms` (`f64`, milliseconds)
  3. `loop_start` / `loop_end` (`f64`, seconds)
- `volume`: Track-specific gain multiplier (`0.0` to `2.0`, clamped at `2.0` / 200%). Defaults to `1.0` when omitted, or inherits the `<stem>.json` sidecar `volume` if an explicit `config.json` entry leaves `volume` unset. Final output gain is scaled by the game's Master and BGM/Live volume sliders.
- `fade_in_ms` / `fade_out_ms`: Optional per-track fade durations in milliseconds.

## Overlay UI & Track Dumping

Open Hachimi's overlay menu (`Right Arrow` by default):

### Custom Music (Sidebar)

- **Enable Custom Music**: Toggle custom track replacement on/off.
- **Now / File**: Shows the currently active cue and whether it is `[ORIG]` or `[REPLACED]`.
- **Reload**: Hot-reloads `config.json`, sidecar JSONs, and audio files in `hachimi/music/` without restarting the game.
- **Dump**: Runs the track dumper in the background and writes `hachimi/music/dumped_tracks.json`.
- **Music Manager**: Opens the floating **Music Manager** window (also accessible under **Plugins -> Music Manager**).

### Music Manager Window

- Toggle **Enable Custom Music**, **Log Played Cues to Hachimi Log**, and **Include All Sound Categories (Dump & Observed)**.
- **Reload Music**: Reloads tracks and configuration from `hachimi/music/`.
- **Dump All Tracks**: Parses `meta`, `master.mdb`, downloaded `.acb`/`.awb` assets, and preinstalled `StreamingAssets` banks, writing `hachimi/music/dumped_tracks.json` with cue sheet names, cue names, cue IDs, song titles, sample rates, durations, and extracted loop points.
- **Dump Observed Cues**: Writes `hachimi/music/observed_cues.json` with cues played during the current session (filtered to BGM/Live and replaced cues unless **Include All Sound Categories (Dump & Observed)** is enabled).
- Inspect **Active Custom Voices**, **Loaded Custom Tracks**, and **Recent Observed Cues** in real time.

## License

Licensed under the [MIT License](LICENSE).
