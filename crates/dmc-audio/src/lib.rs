//! Three-track audio mixer (SFX / BGM / Voice) built on `kira`.
//!
//! - **SFX** track: caches decoded `StaticSoundData` by path for zero-I/O repeat triggers.
//! - **BGM** track: supports looping & cross-fade replacement.
//! - **Voice** track: plays dialogue clips and automatically ducks the BGM sub-track
//!   with smooth [`kira::Tween`] transitions, restoring BGM level when dialogue finishes.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use dmc_core::{AudioAction, AudioTrackKind};
use kira::backend::mock::{MockBackend, MockBackendSettings};
use kira::backend::{Backend, DefaultBackend};
use kira::sound::static_sound::{StaticSoundData, StaticSoundHandle, StaticSoundSettings};
use kira::sound::streaming::{StreamingSoundData, StreamingSoundHandle, StreamingSoundSettings};
use kira::sound::PlaybackState;
use kira::track::{TrackBuilder, TrackHandle};
use kira::{AudioManager, AudioManagerSettings, Decibels, Easing, Tween};
use thiserror::Error;
use tracing::{debug, warn};

const MAX_SFX_CACHE_ENTRIES: usize = 64;
const DUCK_FADE_MS: u64 = 120;
const RESTORE_FADE_MS: u64 = 350;
const BGM_STOP_FADE_MS: u64 = 250;

#[derive(Debug, Error)]
pub enum AudioError {
    #[error("failed to initialize audio backend: {0}")]
    BackendInit(String),
    #[error("failed to create audio sub-track: {0}")]
    SubTrack(String),
    #[error("failed to load audio file '{path}': {message}")]
    Load { path: String, message: String },
    #[error("failed to play audio on track {track:?}: {message}")]
    Play {
        track: AudioTrackKind,
        message: String,
    },
}

enum ActiveSound {
    Static(StaticSoundHandle),
    Streaming(StreamingSoundHandle<kira::sound::FromFileError>),
}

impl ActiveSound {
    fn state(&self) -> PlaybackState {
        match self {
            Self::Static(h) => h.state(),
            Self::Streaming(h) => h.state(),
        }
    }

    fn stop(&mut self, tween: Tween) {
        match self {
            Self::Static(h) => h.stop(tween),
            Self::Streaming(h) => h.stop(tween),
        }
    }
}

/// Core 3-track mixer generic over `kira`'s [`Backend`] (real CPAL or deterministic [`MockBackend`]).
pub struct ThreeTrackMixer<B: Backend> {
    manager: AudioManager<B>,
    sfx_track: TrackHandle,
    bgm_track: TrackHandle,
    voice_track: TrackHandle,

    sfx_cache: HashMap<PathBuf, StaticSoundData>,
    active_sfx: Vec<StaticSoundHandle>,
    active_bgm: Option<ActiveSound>,
    active_voice: Option<ActiveSound>,

    master_volume_db: f32,
    sfx_volume_db: f32,
    bgm_volume_db: f32,
    voice_volume_db: f32,
    muted: bool,
    bgm_duck_db: Option<f32>,
}

impl<B: Backend> ThreeTrackMixer<B> {
    pub fn with_settings(settings: AudioManagerSettings<B>) -> Result<Self, AudioError>
    where
        B::Error: std::fmt::Debug,
    {
        let mut manager = AudioManager::<B>::new(settings)
            .map_err(|e| AudioError::BackendInit(format!("{e:?}")))?;

        let sfx_track = manager
            .add_sub_track(TrackBuilder::default())
            .map_err(|e| AudioError::SubTrack(e.to_string()))?;
        let bgm_track = manager
            .add_sub_track(TrackBuilder::default())
            .map_err(|e| AudioError::SubTrack(e.to_string()))?;
        let voice_track = manager
            .add_sub_track(TrackBuilder::default())
            .map_err(|e| AudioError::SubTrack(e.to_string()))?;

        Ok(Self {
            manager,
            sfx_track,
            bgm_track,
            voice_track,
            sfx_cache: HashMap::new(),
            active_sfx: Vec::new(),
            active_bgm: None,
            active_voice: None,
            master_volume_db: 0.0,
            sfx_volume_db: 0.0,
            bgm_volume_db: -4.0,
            voice_volume_db: 0.0,
            muted: false,
            bgm_duck_db: None,
        })
    }

    pub fn backend_mut(&mut self) -> &mut B {
        self.manager.backend_mut()
    }

    pub fn is_bgm_ducked(&self) -> bool {
        self.bgm_duck_db.is_some()
    }

    pub fn sfx_cache_len(&self) -> usize {
        self.sfx_cache.len()
    }

    pub fn active_sfx_count(&self) -> usize {
        self.active_sfx.len()
    }

    pub fn has_active_bgm(&self) -> bool {
        self.active_bgm.is_some()
    }

    pub fn has_active_voice(&self) -> bool {
        self.active_voice.is_some()
    }

    pub fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
        let target = if muted {
            Decibels::SILENCE
        } else {
            Decibels(self.master_volume_db)
        };
        self.manager
            .main_track()
            .set_volume(target, quick_tween(40));
    }

    pub fn is_muted(&self) -> bool {
        self.muted
    }

    pub fn set_master_volume_db(&mut self, db: f32) {
        self.master_volume_db = db;
        if !self.muted {
            self.manager
                .main_track()
                .set_volume(Decibels(db), quick_tween(40));
        }
    }

    pub fn set_track_volume_db(&mut self, track: AudioTrackKind, db: f32) {
        match track {
            AudioTrackKind::Sfx => {
                self.sfx_volume_db = db;
                self.sfx_track.set_volume(Decibels(db), quick_tween(40));
            }
            AudioTrackKind::Bgm => {
                self.bgm_volume_db = db;
                self.apply_effective_bgm_volume(quick_tween(40));
            }
            AudioTrackKind::Voice => {
                self.voice_volume_db = db;
                self.voice_track.set_volume(Decibels(db), quick_tween(40));
            }
        }
    }

    fn apply_effective_bgm_volume(&mut self, tween: Tween) {
        let effective = match self.bgm_duck_db {
            Some(duck) => self.bgm_volume_db + duck,
            None => self.bgm_volume_db,
        };
        self.bgm_track.set_volume(Decibels(effective), tween);
    }

    /// Play an audio file on the requested sub-track.
    pub fn play_file(
        &mut self,
        track: AudioTrackKind,
        path: &Path,
        volume_db: f32,
        looping: bool,
        duck_bgm_db: Option<f32>,
    ) -> Result<(), AudioError> {
        match track {
            AudioTrackKind::Sfx => {
                let data = self.load_or_cache_static(path)?;
                let mut settings = StaticSoundSettings::new().volume(Decibels(volume_db));
                if looping {
                    settings = settings.loop_region(0.0..);
                }
                let handle = self
                    .sfx_track
                    .play(data.with_settings(settings))
                    .map_err(|e| AudioError::Play {
                        track,
                        message: e.to_string(),
                    })?;
                self.active_sfx
                    .retain(|h| h.state() != PlaybackState::Stopped);
                self.active_sfx.push(handle);
                Ok(())
            }
            AudioTrackKind::Bgm => {
                if let Some(mut prev) = self.active_bgm.take() {
                    prev.stop(quick_tween(BGM_STOP_FADE_MS));
                }
                let mut settings = StreamingSoundSettings::new().volume(Decibels(volume_db));
                if looping {
                    settings = settings.loop_region(0.0..);
                }
                let data = StreamingSoundData::from_file(path)
                    .map_err(|e| AudioError::Load {
                        path: path.display().to_string(),
                        message: e.to_string(),
                    })?
                    .with_settings(settings);
                let handle = self
                    .bgm_track
                    .play(data)
                    .map_err(|e| AudioError::Play {
                        track,
                        message: e.to_string(),
                    })?;
                self.active_bgm = Some(ActiveSound::Streaming(handle));
                self.apply_effective_bgm_volume(quick_tween(DUCK_FADE_MS));
                Ok(())
            }
            AudioTrackKind::Voice => {
                if let Some(mut prev) = self.active_voice.take() {
                    prev.stop(quick_tween(40));
                }
                let data = StaticSoundData::from_file(path)
                    .map_err(|e| AudioError::Load {
                        path: path.display().to_string(),
                        message: e.to_string(),
                    })?
                    .volume(Decibels(volume_db));
                let handle = self
                    .voice_track
                    .play(data)
                    .map_err(|e| AudioError::Play {
                        track,
                        message: e.to_string(),
                    })?;
                self.active_voice = Some(ActiveSound::Static(handle));
                if let Some(duck_db) = duck_bgm_db {
                    self.bgm_duck_db = Some(duck_db.min(0.0));
                    self.apply_effective_bgm_volume(quick_tween(DUCK_FADE_MS));
                }
                Ok(())
            }
        }
    }

    pub fn play_action(&mut self, action: &AudioAction, resolved_path: &Path) -> Result<(), AudioError> {
        self.play_file(
            action.track,
            resolved_path,
            action.volume_db,
            action.looping,
            action.duck_bgm_db,
        )
    }

    pub fn stop_track(&mut self, track: AudioTrackKind) {
        match track {
            AudioTrackKind::Sfx => {
                for h in &mut self.active_sfx {
                    h.stop(quick_tween(30));
                }
                self.active_sfx.clear();
            }
            AudioTrackKind::Bgm => {
                if let Some(mut h) = self.active_bgm.take() {
                    h.stop(quick_tween(BGM_STOP_FADE_MS));
                }
            }
            AudioTrackKind::Voice => {
                if let Some(mut h) = self.active_voice.take() {
                    h.stop(quick_tween(40));
                }
                if self.bgm_duck_db.take().is_some() {
                    self.apply_effective_bgm_volume(quick_tween(RESTORE_FADE_MS));
                }
            }
        }
    }

    pub fn stop_all(&mut self) {
        self.stop_track(AudioTrackKind::Sfx);
        self.stop_track(AudioTrackKind::Bgm);
        self.stop_track(AudioTrackKind::Voice);
    }

    /// Periodic lightweight maintenance: prune finished SFX handles and restore BGM volume
    /// when active dialogue voice finishes.
    pub fn tick(&mut self) {
        self.active_sfx
            .retain(|h| h.state() != PlaybackState::Stopped);
        if let Some(voice) = &self.active_voice {
            if voice.state() == PlaybackState::Stopped {
                self.active_voice = None;
                if self.bgm_duck_db.take().is_some() {
                    self.apply_effective_bgm_volume(quick_tween(RESTORE_FADE_MS));
                }
            }
        }
    }

    fn load_or_cache_static(&mut self, path: &Path) -> Result<StaticSoundData, AudioError> {
        if let Some(cached) = self.sfx_cache.get(path) {
            return Ok(cached.clone());
        }
        let data = StaticSoundData::from_file(path).map_err(|e| AudioError::Load {
            path: path.display().to_string(),
            message: e.to_string(),
        })?;
        if self.sfx_cache.len() >= MAX_SFX_CACHE_ENTRIES {
            // Simple bounded cache eviction: clear oldest map snapshot if full.
            self.sfx_cache.clear();
        }
        self.sfx_cache.insert(path.to_path_buf(), data.clone());
        Ok(data)
    }
}

fn quick_tween(ms: u64) -> Tween {
    Tween {
        duration: Duration::from_millis(ms),
        easing: Easing::Linear,
        ..Default::default()
    }
}

/// High-level runtime audio engine supporting live WASAPI output, silent/headless mode,
/// and deterministic mock mode for testing.
pub enum AudioEngine {
    Live(Box<ThreeTrackMixer<DefaultBackend>>),
    Mock(Box<ThreeTrackMixer<MockBackend>>),
    Disabled,
}

impl AudioEngine {
    /// Initialize real audio output; falls back gracefully to `Disabled` if no device exists.
    pub fn new() -> Self {
        match ThreeTrackMixer::<DefaultBackend>::with_settings(AudioManagerSettings::default()) {
            Ok(mixer) => {
                debug!("initialized kira 3-track audio engine (SFX/BGM/Voice)");
                Self::Live(Box::new(mixer))
            }
            Err(err) => {
                warn!("audio output unavailable ({err}); running with audio disabled");
                Self::Disabled
            }
        }
    }

    /// Create an explicitly disabled (silent) audio engine.
    pub fn disabled() -> Self {
        Self::Disabled
    }

    /// Create a deterministic in-memory mock audio engine at `sample_rate` Hz (for tests).
    pub fn new_mock(sample_rate: u32) -> Result<Self, AudioError> {
        let settings = AudioManagerSettings::<MockBackend> {
            backend_settings: MockBackendSettings { sample_rate },
            ..Default::default()
        };
        Ok(Self::Mock(Box::new(ThreeTrackMixer::with_settings(
            settings,
        )?)))
    }

    pub fn is_enabled(&self) -> bool {
        !matches!(self, Self::Disabled)
    }

    pub fn set_muted(&mut self, muted: bool) {
        match self {
            Self::Live(m) => m.set_muted(muted),
            Self::Mock(m) => m.set_muted(muted),
            Self::Disabled => {}
        }
    }

    pub fn is_muted(&self) -> bool {
        match self {
            Self::Live(m) => m.is_muted(),
            Self::Mock(m) => m.is_muted(),
            Self::Disabled => true,
        }
    }

    pub fn set_master_volume_db(&mut self, db: f32) {
        match self {
            Self::Live(m) => m.set_master_volume_db(db),
            Self::Mock(m) => m.set_master_volume_db(db),
            Self::Disabled => {}
        }
    }

    pub fn set_track_volume_db(&mut self, track: AudioTrackKind, db: f32) {
        match self {
            Self::Live(m) => m.set_track_volume_db(track, db),
            Self::Mock(m) => m.set_track_volume_db(track, db),
            Self::Disabled => {}
        }
    }

    pub fn play_action(&mut self, action: &AudioAction, resolved_path: &Path) -> Result<(), AudioError> {
        match self {
            Self::Live(m) => m.play_action(action, resolved_path),
            Self::Mock(m) => m.play_action(action, resolved_path),
            Self::Disabled => Ok(()),
        }
    }

    pub fn play_file(
        &mut self,
        track: AudioTrackKind,
        path: &Path,
        volume_db: f32,
        looping: bool,
        duck_bgm_db: Option<f32>,
    ) -> Result<(), AudioError> {
        match self {
            Self::Live(m) => m.play_file(track, path, volume_db, looping, duck_bgm_db),
            Self::Mock(m) => m.play_file(track, path, volume_db, looping, duck_bgm_db),
            Self::Disabled => Ok(()),
        }
    }

    pub fn stop_track(&mut self, track: AudioTrackKind) {
        match self {
            Self::Live(m) => m.stop_track(track),
            Self::Mock(m) => m.stop_track(track),
            Self::Disabled => {}
        }
    }

    pub fn stop_all(&mut self) {
        match self {
            Self::Live(m) => m.stop_all(),
            Self::Mock(m) => m.stop_all(),
            Self::Disabled => {}
        }
    }

    pub fn tick(&mut self) {
        match self {
            Self::Live(m) => m.tick(),
            Self::Mock(m) => m.tick(),
            Self::Disabled => {}
        }
    }
}

impl Default for AudioEngine {
    fn default() -> Self {
        Self::new()
    }
}

/// Write a standard mono 16-bit PCM WAV file (useful for synthesized placeholder SFX/voice/tests).
pub fn write_mono_wav_i16(
    path: &Path,
    sample_rate: u32,
    samples: &[i16],
) -> std::io::Result<()> {
    use std::io::Write;
    let data_bytes = (samples.len() * 2) as u32;
    let riff_chunk_size = 36 + data_bytes;
    let byte_rate = sample_rate * 2;
    let mut buf = Vec::with_capacity(44 + data_bytes as usize);
    buf.extend_from_slice(b"RIFF");
    buf.extend_from_slice(&riff_chunk_size.to_le_bytes());
    buf.extend_from_slice(b"WAVE");
    buf.extend_from_slice(b"fmt ");
    buf.extend_from_slice(&16u32.to_le_bytes()); // PCM chunk size
    buf.extend_from_slice(&1u16.to_le_bytes()); // PCM format
    buf.extend_from_slice(&1u16.to_le_bytes()); // mono
    buf.extend_from_slice(&sample_rate.to_le_bytes());
    buf.extend_from_slice(&byte_rate.to_le_bytes());
    buf.extend_from_slice(&2u16.to_le_bytes()); // block align
    buf.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    buf.extend_from_slice(b"data");
    buf.extend_from_slice(&data_bytes.to_le_bytes());
    for &s in samples {
        buf.extend_from_slice(&s.to_le_bytes());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut f = std::fs::File::create(path)?;
    f.write_all(&buf)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;

    fn sine_samples(sample_rate: u32, freq_hz: f32, secs: f32, amp: f32) -> Vec<i16> {
        let len = (sample_rate as f32 * secs) as usize;
        (0..len)
            .map(|i| {
                let t = i as f32 / sample_rate as f32;
                let s = (TAU * freq_hz * t).sin() * amp;
                (s.clamp(-1.0, 1.0) * i16::MAX as f32) as i16
            })
            .collect()
    }

    #[test]
    fn three_track_mixing_sfx_cache_and_voice_ducking() {
        let tmp = std::env::temp_dir().join(format!("dmc_audio_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let sr = 24_000u32;

        let sfx_path = tmp.join("sfx.wav");
        let bgm_path = tmp.join("bgm.wav");
        let voice_path = tmp.join("voice.wav");

        write_mono_wav_i16(&sfx_path, sr, &sine_samples(sr, 880.0, 0.15, 0.5)).unwrap();
        write_mono_wav_i16(&bgm_path, sr, &sine_samples(sr, 220.0, 0.50, 0.3)).unwrap();
        write_mono_wav_i16(&voice_path, sr, &sine_samples(sr, 440.0, 0.10, 0.6)).unwrap();

        let mut mixer = ThreeTrackMixer::<MockBackend>::with_settings(AudioManagerSettings {
            backend_settings: MockBackendSettings { sample_rate: sr },
            ..Default::default()
        })
        .expect("create mock mixer");

        // Start looping BGM
        mixer
            .play_file(AudioTrackKind::Bgm, &bgm_path, 0.0, true, None)
            .expect("play bgm");
        // Trigger SFX twice -> verify cache hit (only 1 entry)
        mixer
            .play_file(AudioTrackKind::Sfx, &sfx_path, 0.0, false, None)
            .expect("play sfx 1");
        mixer
            .play_file(AudioTrackKind::Sfx, &sfx_path, -3.0, false, None)
            .expect("play sfx 2");
        assert_eq!(mixer.sfx_cache_len(), 1);

        // Trigger Voice with BGM ducking
        mixer
            .play_file(AudioTrackKind::Voice, &voice_path, 0.0, false, Some(-12.0))
            .expect("play voice");
        assert!(mixer.is_bgm_ducked());
        assert!(mixer.has_active_bgm());
        assert!(mixer.has_active_voice());
        assert_eq!(mixer.active_sfx_count(), 2);

        // Process a few internal buffers (~25ms at 24kHz, default buffer 128 frames): voice still playing
        mixer.backend_mut().on_start_processing();
        for _ in 0..5 {
            mixer.backend_mut().process();
        }
        mixer.tick();
        assert!(mixer.has_active_voice(), "voice should still be playing at 25ms");
        assert!(mixer.is_bgm_ducked(), "BGM should stay ducked while voice plays");

        // Advance past the 0.10s voice clip and 0.15s SFX clip (~0.5s total = ~100 blocks)
        for _ in 0..100 {
            mixer.backend_mut().process();
        }
        mixer.tick();
        assert!(!mixer.has_active_voice(), "voice should have finished");
        assert!(!mixer.is_bgm_ducked(), "BGM ducking should restore after voice ends");
        assert_eq!(mixer.active_sfx_count(), 0, "finished SFX handles should be pruned");
        assert!(mixer.has_active_bgm(), "looping BGM should remain active");

        mixer.stop_all();
        assert!(!mixer.has_active_bgm());
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
