//! Symphonia-based decoder for WAV, OGG Vorbis, MP3, and FLAC into normalized stereo f32 PCM.

use std::collections::VecDeque;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;

use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::DecoderOptions;
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;

#[derive(Debug, Clone)]
pub struct DecodedTrack {
    /// Interleaved stereo PCM samples (`2 * total_frames`) in `[-1.0, 1.0]`.
    pub samples: Arc<Vec<f32>>,
    pub sample_rate: u32,
    pub total_frames: u64,
}

impl DecodedTrack {
    pub fn byte_len(&self) -> usize {
        self.samples.len() * std::mem::size_of::<f32>()
    }
}

pub fn decode_file(path: &Path) -> Result<DecodedTrack, String> {
    let file = File::open(path).map_err(|e| format!("open {:?}: {}", path, e))?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());

    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }

    let probed = symphonia::default::get_probe()
        .format(
            &hint,
            mss,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .map_err(|e| format!("probe {:?}: {}", path, e))?;

    let mut format = probed.format;

    let track = format
        .tracks()
        .iter()
        .find(|t| t.codec_params.codec != symphonia::core::codecs::CODEC_TYPE_NULL)
        .ok_or_else(|| format!("no supported audio track in {:?}", path))?;

    let track_id = track.id;
    let mut sample_rate = track.codec_params.sample_rate.unwrap_or(0);

    let mut decoder = symphonia::default::get_codecs()
        .make(&track.codec_params, &DecoderOptions::default())
        .map_err(|e| format!("decoder init {:?}: {}", path, e))?;

    let mut stereo_samples: Vec<f32> = Vec::new();
    let mut sample_buf: Option<SampleBuffer<f32>> = None;

    loop {
        let packet = match format.next_packet() {
            Ok(p) => p,
            Err(SymphoniaError::IoError(ref e))
                if e.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                break;
            }
            Err(SymphoniaError::ResetRequired) => {
                decoder.reset();
                continue;
            }
            Err(e) => return Err(format!("read packet {:?}: {}", path, e)),
        };

        if packet.track_id() != track_id {
            continue;
        }

        let decoded = match decoder.decode(&packet) {
            Ok(d) => d,
            Err(SymphoniaError::DecodeError(_)) => continue,
            Err(SymphoniaError::IoError(ref e))
                if e.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                break;
            }
            Err(e) => return Err(format!("decode {:?}: {}", path, e)),
        };

        let spec = *decoded.spec();
        if sample_rate == 0 {
            sample_rate = spec.rate;
        }
        let channels = spec.channels.count();
        if channels == 0 {
            continue;
        }

        let need_new_buf = match &sample_buf {
            Some(buf) => buf.capacity() < decoded.capacity() * channels,
            None => true,
        };
        if need_new_buf {
            sample_buf = Some(SampleBuffer::<f32>::new(decoded.capacity() as u64, spec));
        }

        let buf = sample_buf.as_mut().unwrap();
        buf.copy_interleaved_ref(decoded);
        let raw = buf.samples();

        match channels {
            1 => {
                stereo_samples.reserve(raw.len() * 2);
                for &s in raw {
                    stereo_samples.push(s);
                    stereo_samples.push(s);
                }
            }
            2 => {
                stereo_samples.extend_from_slice(raw);
            }
            n => {
                let frames = raw.len() / n;
                stereo_samples.reserve(frames * 2);
                for frame in raw.chunks_exact(n) {
                    stereo_samples.push(frame[0]);
                    stereo_samples.push(frame[1]);
                }
            }
        }
    }

    if sample_rate == 0 || stereo_samples.is_empty() {
        return Err(format!("decoded 0 audio frames from {:?}", path));
    }

    let total_frames = (stereo_samples.len() / 2) as u64;
    Ok(DecodedTrack {
        samples: Arc::new(stereo_samples),
        sample_rate,
        total_frames,
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct CacheKey {
    path: PathBuf,
    modified_nanos: u128,
}

fn file_modified_nanos(path: &Path) -> u128 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

struct CacheEntry {
    key: CacheKey,
    track: Arc<DecodedTrack>,
}

/// Bounded LRU-style decoded PCM cache (~256 MB / max 8 tracks).
pub struct TrackCache {
    entries: VecDeque<CacheEntry>,
    total_bytes: usize,
    max_entries: usize,
    max_bytes: usize,
}

impl Default for TrackCache {
    fn default() -> Self {
        Self {
            entries: VecDeque::new(),
            total_bytes: 0,
            max_entries: 8,
            max_bytes: 256 * 1024 * 1024,
        }
    }
}

impl TrackCache {
    pub fn get_cached(&mut self, path: &Path) -> Option<Arc<DecodedTrack>> {
        let modified_nanos = file_modified_nanos(path);
        let key = CacheKey {
            path: path.to_path_buf(),
            modified_nanos,
        };
        if let Some(pos) = self.entries.iter().position(|e| e.key == key) {
            let entry = self.entries.remove(pos)?;
            let track = entry.track.clone();
            self.entries.push_back(entry);
            return Some(track);
        }
        None
    }

    pub fn insert(&mut self, path: &Path, track: Arc<DecodedTrack>) {
        let modified_nanos = file_modified_nanos(path);
        let key = CacheKey {
            path: path.to_path_buf(),
            modified_nanos,
        };
        if let Some(pos) = self.entries.iter().position(|e| e.key == key) {
            if let Some(old) = self.entries.remove(pos) {
                self.total_bytes = self.total_bytes.saturating_sub(old.track.byte_len());
            }
        }

        let bytes = track.byte_len();
        while !self.entries.is_empty()
            && (self.entries.len() >= self.max_entries || self.total_bytes + bytes > self.max_bytes)
        {
            if let Some(evicted) = self.entries.pop_front() {
                self.total_bytes = self.total_bytes.saturating_sub(evicted.track.byte_len());
            }
        }

        self.total_bytes += bytes;
        self.entries.push_back(CacheEntry { key, track });
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.total_bytes = 0;
    }
}

pub static GLOBAL_CACHE: once_cell::sync::Lazy<Mutex<TrackCache>> =
    once_cell::sync::Lazy::new(|| Mutex::new(TrackCache::default()));

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn decode_synthetic_wav_file() {
        let dir = std::env::temp_dir().join(format!("hachimi_music_wav_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let wav_path = dir.join("test.wav");

        // Build a minimal 16-bit mono 44100Hz PCM WAV with 100 samples
        let num_samples: u32 = 100;
        let data_size = num_samples * 2;
        let riff_size = 36 + data_size;
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&riff_size.to_le_bytes());
        bytes.extend_from_slice(b"WAVE");
        bytes.extend_from_slice(b"fmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes()); // chunk size
        bytes.extend_from_slice(&1u16.to_le_bytes()); // PCM
        bytes.extend_from_slice(&1u16.to_le_bytes()); // mono
        bytes.extend_from_slice(&44100u32.to_le_bytes());
        bytes.extend_from_slice(&(44100u32 * 2).to_le_bytes());
        bytes.extend_from_slice(&2u16.to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data_size.to_le_bytes());
        for i in 0..num_samples {
            let sample = ((i as i16) * 100).to_le_bytes();
            bytes.extend_from_slice(&sample);
        }

        let mut f = File::create(&wav_path).unwrap();
        f.write_all(&bytes).unwrap();
        drop(f);

        let decoded = decode_file(&wav_path).unwrap();
        assert_eq!(decoded.sample_rate, 44100);
        assert_eq!(decoded.total_frames, 100);
        assert_eq!(decoded.samples.len(), 200); // stereo interleaved

        let _ = std::fs::remove_dir_all(&dir);
    }
}
