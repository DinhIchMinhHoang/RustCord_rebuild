// RustCord addition (not from Serein); MIT OR Apache-2.0 like the rest of the crate.
//! Audio preferences shared by every call (Settings → Voice & Video): which microphone and
//! speakers, their volumes, echo cancellation and "Voice Isolation" noise suppression, plus
//! the device list and the settings page's mic test.
//!
//! The preferences are process-wide: a running call picks a change up within one audio
//! worker turn (5 ms). Volumes and processing apply to the next 20 ms frame; a new
//! microphone reopens only the microphone, a new speaker reopens both directions.
use crate::Frame;
use cpal::traits::{DeviceTrait, HostTrait};
use std::sync::{
    Mutex,
    atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
};
use std::time::{Duration, Instant};

/// The microphone, speaker, volume and processing choices of Voice & Video.
#[derive(Clone, Debug, PartialEq)]
pub struct AudioSettings {
    /// Microphone ([`AudioDevice::id`]); `None` follows the system default. A chosen device
    /// that is unplugged falls back to the default until it returns.
    pub input_device: Option<String>,
    /// Speakers ([`AudioDevice::id`]); `None` follows the system default.
    pub output_device: Option<String>,
    /// Microphone gain, `0.0..=1.0` (Discord's Microphone Volume).
    pub input_volume: f32,
    /// Playback gain, `0.0..=2.0` (Discord's Speaker Volume).
    pub output_volume: f32,
    /// RNNoise noise suppression on the microphone ("Voice Isolation"); off is "Studio":
    /// the microphone as it is.
    pub voice_isolation: bool,
    /// DeepFilterNet3 instead of RNNoise as Voice Isolation's denoiser; does nothing
    /// without Voice Isolation.
    pub deep_suppression: bool,
    /// Nearfield (16 kHz) instead of RNNoise as Voice Isolation's denoiser, for crowded
    /// rooms; wins over `deep_suppression` and does nothing without Voice Isolation.
    pub nearfield: bool,
    /// Echo cancellation (WebRTC's AEC3): what the speakers play is taken back out of the
    /// microphone, so the others don't hear themselves.
    pub echo_cancellation: bool,
    /// Automatic gain control: a quiet microphone raised toward a steady speech level.
    pub automatic_gain_control: bool,
    /// Play your own microphone (after processing, before the send gate) on the speakers
    /// while a call captures it: off while muted or deafened.
    pub listen_to_mic: bool,
    /// Input sensitivity: the microphone level (dBFS, `-100.0..=0.0`) above which you are sent
    /// and shown as speaking. Quieter sound, such as headphone bleed, is dropped.
    pub input_sensitivity_db: f32,
    /// Discord's "Automatically determine input sensitivity": while Voice Isolation runs,
    /// RNNoise's own speech detection decides when you are sent, not
    /// `input_sensitivity_db`. Without Voice Isolation it does nothing (so it never runs
    /// RNNoise by itself).
    pub automatic_sensitivity: bool,
    /// Discord's "Stream Attenuation": how much (`0.0..=1.0`) watched Go Live audio is
    /// lowered while someone else in the call talks; `0.0` leaves it alone.
    pub stream_attenuation: f32,
}
impl Default for AudioSettings {
    fn default() -> Self {
        Self {
            input_device: None,
            output_device: None,
            input_volume: 1.0,
            output_volume: 1.0,
            voice_isolation: false,
            deep_suppression: false,
            nearfield: false,
            echo_cancellation: false,
            automatic_gain_control: false,
            listen_to_mic: false,
            input_sensitivity_db: f32::from(crate::audio::SEND_THRESHOLD_DB),
            automatic_sensitivity: false,
            stream_attenuation: 0.0,
        }
    }
}

static SENSITIVITY: std::sync::atomic::AtomicI16 =
    std::sync::atomic::AtomicI16::new(crate::audio::SEND_THRESHOLD_DB);
static AUTO_SENSITIVITY: AtomicBool = AtomicBool::new(false);
static LISTEN: AtomicBool = AtomicBool::new(false);
static DEVICES: Mutex<(Option<String>, Option<String>)> = Mutex::new((None, None));
/// Bumped when a chosen device changes, so the worker only reopens on real changes.
static DEVICE_REVISION: AtomicU64 = AtomicU64::new(0);
static INPUT_GAIN: AtomicU32 = AtomicU32::new(1.0f32.to_bits());
static OUTPUT_GAIN: AtomicU32 = AtomicU32::new(1.0f32.to_bits());
static VOICES: AtomicU32 = AtomicU32::new(1.0f32.to_bits());
static STREAMS: AtomicU32 = AtomicU32::new(1.0f32.to_bits());
static ISOLATION: AtomicBool = AtomicBool::new(false);
static DEEP_SUPPRESSION: AtomicBool = AtomicBool::new(false);
static NEARFIELD: AtomicBool = AtomicBool::new(false);
static ECHO_CANCELLATION: AtomicBool = AtomicBool::new(false);
static GAIN_CONTROL: AtomicBool = AtomicBool::new(false);
static STREAM_ATTENUATION: AtomicU32 = AtomicU32::new(0);

fn devices() -> std::sync::MutexGuard<'static, (Option<String>, Option<String>)> {
    DEVICES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Apply audio preferences to running and future calls (and a running mic test).
/// Out-of-range or non-finite volumes are clamped (non-finite ones become 100%).
pub fn set_audio_settings(settings: &AudioSettings) {
    let gain = |value: f32, max: f32| {
        if value.is_finite() {
            value.clamp(0.0, max)
        } else {
            1.0
        }
    };
    INPUT_GAIN.store(gain(settings.input_volume, 1.0).to_bits(), Ordering::Release);
    OUTPUT_GAIN.store(gain(settings.output_volume, 2.0).to_bits(), Ordering::Release);
    ISOLATION.store(settings.voice_isolation, Ordering::Release);
    DEEP_SUPPRESSION.store(settings.deep_suppression, Ordering::Release);
    NEARFIELD.store(settings.nearfield, Ordering::Release);
    ECHO_CANCELLATION.store(settings.echo_cancellation, Ordering::Release);
    GAIN_CONTROL.store(settings.automatic_gain_control, Ordering::Release);
    LISTEN.store(settings.listen_to_mic, Ordering::Release);
    let sensitivity = if settings.input_sensitivity_db.is_finite() {
        settings.input_sensitivity_db.clamp(-100.0, 0.0).round() as i16
    } else {
        crate::audio::SEND_THRESHOLD_DB
    };
    SENSITIVITY.store(sensitivity, Ordering::Release);
    AUTO_SENSITIVITY.store(settings.automatic_sensitivity, Ordering::Release);
    let attenuation = if settings.stream_attenuation.is_finite() {
        settings.stream_attenuation.clamp(0.0, 1.0)
    } else {
        0.0
    };
    STREAM_ATTENUATION.store(attenuation.to_bits(), Ordering::Release);
    let mut chosen = devices();
    let wanted = (settings.input_device.clone(), settings.output_device.clone());
    if *chosen != wanted {
        *chosen = wanted;
        DEVICE_REVISION.fetch_add(1, Ordering::AcqRel);
    }
}

/// The Audio Mixer's levels for the others' voices and for watched streams, `0.0..=1.0`
/// (non-finite: unchanged at 1.0).
pub fn set_mix_volumes(voices: f32, streams: f32) {
    let level = |v: f32| if v.is_finite() { v.clamp(0.0, 1.0) } else { 1.0 };
    VOICES.store(level(voices).to_bits(), Ordering::Release);
    STREAMS.store(level(streams).to_bits(), Ordering::Release);
}

/// (voices, streams) as set by [`set_mix_volumes`].
pub(crate) fn mix_volumes() -> (f32, f32) {
    (f32::from_bits(VOICES.load(Ordering::Acquire)), f32::from_bits(STREAMS.load(Ordering::Acquire)))
}

/// The preferences currently in effect.
pub fn audio_settings() -> AudioSettings {
    let (input_device, output_device) = devices().clone();
    AudioSettings {
        input_device,
        output_device,
        input_volume: input_gain(),
        output_volume: output_gain(),
        voice_isolation: ISOLATION.load(Ordering::Acquire),
        deep_suppression: DEEP_SUPPRESSION.load(Ordering::Acquire),
        nearfield: NEARFIELD.load(Ordering::Acquire),
        echo_cancellation: ECHO_CANCELLATION.load(Ordering::Acquire),
        automatic_gain_control: GAIN_CONTROL.load(Ordering::Acquire),
        listen_to_mic: listen_to_mic(),
        input_sensitivity_db: f32::from(send_threshold_db()),
        automatic_sensitivity: AUTO_SENSITIVITY.load(Ordering::Acquire),
        stream_attenuation: stream_attenuation(),
    }
}

/// How much watched streams are lowered while others talk (`0.0..=1.0`).
pub(crate) fn stream_attenuation() -> f32 {
    f32::from_bits(STREAM_ATTENUATION.load(Ordering::Acquire))
}

/// Automatic input sensitivity in effect: chosen, and Voice Isolation's RNNoise running
/// to detect speech.
pub(crate) fn automatic_sensitivity() -> bool {
    AUTO_SENSITIVITY.load(Ordering::Acquire) && ISOLATION.load(Ordering::Acquire)
}

/// "Video Hardware Acceleration" (on unless turned off).
static VIDEO_HARDWARE: AtomicBool = AtomicBool::new(true);

/// "Video Hardware Acceleration": H.264 encoded and decoded on the GPU. Off, video runs on
/// the CPU instead: a watched 1080p stream then takes about 80 MB less memory (the GPU
/// driver's video device) and about three times the decoding time. Applies to the next
/// stream or camera started or watched.
pub fn set_video_hardware_acceleration(on: bool) {
    VIDEO_HARDWARE.store(on, Ordering::Release);
}

pub(crate) fn video_hardware_acceleration() -> bool {
    VIDEO_HARDWARE.load(Ordering::Acquire)
}

/// "Fix Frozen Fullscreen Games" (on unless turned off).
static FULLSCREEN_FIX: AtomicBool = AtomicBool::new(true);

/// "Fix Frozen Fullscreen Games" (Windows): while a share's picture is frozen because the
/// game in it took exclusive fullscreen, which Windows can't capture on some PCs, the game's
/// window is made one pixel taller so Windows captures it again. It gets its size back when
/// the share ends or this is turned off. Off, such a game's stream stays frozen.
pub fn set_fullscreen_fix(on: bool) {
    FULLSCREEN_FIX.store(on, Ordering::Release);
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn fullscreen_fix() -> bool {
    FULLSCREEN_FIX.load(Ordering::Acquire)
}

/// Cameras on macOS, which are experimental (off unless turned on).
static MACOS_CAMERAS: AtomicBool = AtomicBool::new(false);

/// macOS: cameras are experimental there and stay hidden (no list, nothing opens) until
/// this turns them on. No effect on other systems, where cameras are always available.
pub fn set_macos_cameras(on: bool) {
    MACOS_CAMERAS.store(on, Ordering::Release);
}

/// Whether cameras may be listed and opened on this system.
#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
pub(crate) fn cameras_enabled() -> bool {
    !cfg!(target_os = "macos") || MACOS_CAMERAS.load(Ordering::Acquire)
}

/// Push to Talk: 0 = off (voice activity), 1 = on and the key is up, 2 = held.
static PUSH_TO_TALK: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// Input mode: `None` sends while you speak (voice activity); `Some(held)` is Push to
/// Talk, sending everything while the key is held and nothing otherwise. The mic test
/// keeps using the input sensitivity.
pub fn set_push_to_talk(mode: Option<bool>) {
    let value = match mode {
        None => 0,
        Some(false) => 1,
        Some(true) => 2,
    };
    PUSH_TO_TALK.store(value, Ordering::Release);
}

/// The call's send threshold: the input sensitivity, or with Push to Talk a level
/// nothing reaches (key up) or everything does (key held).
pub(crate) fn call_threshold_db() -> i16 {
    match PUSH_TO_TALK.load(Ordering::Acquire) {
        1 => i16::MAX,
        2 => i16::MIN,
        _ => send_threshold_db(),
    }
}

/// Push to Talk is the input mode (key held or not).
pub(crate) fn push_to_talk_on() -> bool {
    PUSH_TO_TALK.load(Ordering::Acquire) != 0
}

/// The send gate's and the speaking indicator's threshold, in dBFS.
pub(crate) fn send_threshold_db() -> i16 {
    SENSITIVITY.load(Ordering::Acquire)
}

pub(crate) fn listen_to_mic() -> bool {
    LISTEN.load(Ordering::Acquire)
}

pub(crate) fn input_gain() -> f32 {
    f32::from_bits(INPUT_GAIN.load(Ordering::Acquire))
}
pub(crate) fn output_gain() -> f32 {
    f32::from_bits(OUTPUT_GAIN.load(Ordering::Acquire))
}
pub(crate) fn device_revision() -> u64 {
    DEVICE_REVISION.load(Ordering::Acquire)
}
/// (microphone, speakers) chosen; `None` is the system default.
pub(crate) fn wanted_devices() -> (Option<String>, Option<String>) {
    devices().clone()
}

/// Scale a frame in place (skipped at unity gain).
pub(crate) fn scale(frame: &mut Frame, gain: f32) {
    if gain != 1.0 {
        for sample in frame.iter_mut() {
            *sample *= gain;
        }
    }
}

/// Timing of a heavy denoiser: units of work counted and timed per window, and the verdict
/// "too slow" after two windows in a row over budget (one may be a passing load spike).
#[derive(Default)]
struct Budget {
    count: u32,
    time: Duration,
    slow_windows: u8,
    /// Too slow here: RNNoise stands in until the setting changes.
    slow: bool,
}
impl Budget {
    /// Adds one timed unit; at the end of a window of `window` units returns the time it
    /// took when that made it the second slow one in a row.
    fn record(&mut self, took: Duration, window: u32, budget: Duration) -> Option<Duration> {
        self.time += took;
        self.count += 1;
        if self.count < window {
            return None;
        }
        let total = self.time;
        self.slow_windows = if total > budget { self.slow_windows + 1 } else { 0 };
        (self.count, self.time) = (0, Duration::ZERO);
        if self.slow_windows == 2 {
            self.slow = true;
            return Some(total);
        }
        None
    }
    fn reset(&mut self) {
        *self = Self::default();
    }
}

/// Microphone processing before the send gate: echo cancellation (`echo.rs`, about 9 ms of
/// added latency), automatic gain control, "Voice Isolation" (RNNoise at 48 kHz, two 10 ms
/// hops per 20 ms frame, about 10 ms of added latency; DeepFilterNet3, about 30 ms; or Nearfield at 16 kHz, about 52 ms) and the microphone volume. Each stage
/// only exists while it is on.
#[derive(Default)]
pub(crate) struct Processing {
    echo: Option<Box<crate::echo::Canceller>>,
    agc: Option<crate::agc::Agc>,
    denoiser: Option<Box<nnnoiseless::DenoiseState<'static>>>,
    /// DeepFilterNet3, while it does the denoising.
    deep: Option<Box<deepfilternet::DeepFilterNet>>,
    deep_budget: Budget,
    /// Nearfield, while it does the denoising.
    nf: Option<Box<crate::nearfield_stage::Stage>>,
    nf_budget: Budget,
    /// The last frame was speech by [`gate_speech`]; false while Voice Isolation is off.
    speaking: bool,
}
impl Processing {
    /// 20 ms the speakers played: the echo canceller's reference (ignored while it is off).
    pub fn played(&mut self, frame: &Frame) {
        if ECHO_CANCELLATION.load(Ordering::Acquire) {
            self.echo.get_or_insert_default().played(frame);
        }
    }
    /// New devices: a new echo path and delay for the canceller to learn from scratch.
    pub fn reset_echo(&mut self) {
        self.echo = None;
    }
    /// The microphone audio was interrupted: the denoisers and the speech verdict start over.
    pub fn reset_voice(&mut self) {
        self.denoiser = None;
        if let Some(model) = &mut self.deep {
            model.reset();
        }
        if let Some(stage) = &mut self.nf {
            stage.reset();
        }
        self.speaking = false;
    }
    /// Processes `frame` in place; returns the automatic gain it was raised by (dB), which
    /// the send gate discounts so the input sensitivity keeps meaning the microphone's level.
    pub fn apply(&mut self, frame: &mut Frame) -> f32 {
        // First, as in WebRTC: the gain control and denoiser would change the echo path the
        // canceller learns.
        if ECHO_CANCELLATION.load(Ordering::Acquire) {
            self.echo.get_or_insert_default().capture(frame);
        } else {
            self.echo = None;
        }
        let isolation = ISOLATION.load(Ordering::Acquire);
        // Before noise suppression, which handles soft speech badly.
        let raised = if GAIN_CONTROL.load(Ordering::Acquire) {
            let agc = self.agc.get_or_insert_default();
            // Keys and clicks the last frame wasn't speech must not be turned up.
            // AGC hold follows the speech verdict of the delayed (Nearfield/DF3) audio, so it lags speech onset by the stage delay; accepted.
            agc.hold = isolation && !self.speaking;
            agc.apply(frame)
        } else {
            self.agc = None;
            0.0
        };
        // Nearfield wins when both are set.
        let nf = isolation && NEARFIELD.load(Ordering::Acquire);
        let deep = isolation && !nf && DEEP_SUPPRESSION.load(Ordering::Acquire);
        if !deep {
            self.deep = None;
            self.deep_budget.reset();
        }
        if !nf {
            self.nf = None;
            self.nf_budget.reset();
        }
        let nf = nf && !self.nf_budget.slow;
        if nf {
            let stage = self.nf.get_or_insert_with(|| Box::new(crate::nearfield_stage::Stage::new()));
            // A NaN would stay in the network's state for good.
            finite(frame);
            let start = Instant::now();
            stage.process(frame);
            let took = start.elapsed();
            finite(frame);
            if let Some(total) = self.nf_budget.record(took, NF_WINDOW, NF_BUDGET) {
                log::warn!("voice audio: Nearfield too slow ({total:?} for {NF_WINDOW} frames); using RNNoise");
                self.nf = None;
            }
        }
        if isolation {
            const HOP: usize = nnnoiseless::DenoiseState::FRAME_SIZE;
            let denoiser = self
                .denoiser
                .get_or_insert_with(nnnoiseless::DenoiseState::new);
            // RNNoise works on 16-bit-scaled samples.
            let mut input = [0.0f32; HOP];
            let mut output = [0.0f32; HOP];
            let mut speech = [0.0f32; 2];
            for (hop, speech) in frame.as_chunks_mut::<HOP>().0.iter_mut().zip(&mut speech) {
                let deep = (deep && !self.deep_budget.slow) || nf;
                if deep && !nf {
                    let model = self.deep.get_or_insert_default();
                    // A NaN would stay in the model's recurrent state for good.
                    finite(hop);
                    let start = Instant::now();
                    model.process(hop);
                    let took = start.elapsed();
                    finite(hop);
                    if let Some(total) = self.deep_budget.record(took, DEEP_WINDOW, DEEP_BUDGET) {
                        log::warn!("voice audio: DeepFilterNet too slow ({total:?} for {DEEP_WINDOW} hops); using RNNoise");
                        self.deep = None;
                    }
                }
                for (scaled, sample) in input.iter_mut().zip(hop.iter()) {
                    *scaled = sample * 32_768.0;
                }
                // (Its voice activity estimate comes with the denoising, at no extra cost.)
                *speech = denoiser.process_frame(&mut output, &input);
                // After DeepFilterNet only that estimate is wanted: its audio stays.
                if !deep {
                    for (sample, denoised) in hop.iter_mut().zip(output.iter()) {
                        *sample = denoised / 32_768.0;
                    }
                    finite(hop);
                }
            }
            self.speaking = gate_speech(self.speaking, speech);
        } else {
            self.denoiser = None;
            self.speaking = false;
        }
        scale(frame, input_gain());
        raised
    }

    /// Whether the last frame sounded like speech to RNNoise (always false while Voice
    /// Isolation is off).
    pub fn speech(&self) -> bool {
        self.speaking
    }
}

/// Non-finite samples become silence, the rest stays within full scale.
fn finite(samples: &mut [f32]) {
    for sample in samples {
        *sample = if sample.is_finite() { sample.clamp(-1.0, 1.0) } else { 0.0 };
    }
}

/// Speech starts only when both 10 ms hops sound like it (a click or a key fills one), and
/// either hop keeps it going.
fn gate_speech(speaking: bool, hops: [f32; 2]) -> bool {
    let speech = |probability: &f32| *probability >= SPEECH_PROBABILITY;
    if speaking { hops.iter().any(speech) } else { hops.iter().all(speech) }
}

/// DeepFilterNet3 hops timed together, and the most they may take (30% of their 500 ms).
const DEEP_WINDOW: u32 = 50;
const DEEP_BUDGET: Duration = Duration::from_millis(150);
/// Nearfield frames timed together, and the most they may take (50% of their 500 ms).
const NF_WINDOW: u32 = 25;
const NF_BUDGET: Duration = Duration::from_millis(250);

/// RNNoise's speech probability from which a frame counts as speech for automatic
/// sensitivity: the activation threshold Discord's own (Krisp) voice detection uses.
const SPEECH_PROBABILITY: f32 = 0.5;

/// One microphone or speaker device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioDevice {
    /// Stable identifier to store in [`AudioSettings`] (survives restarts and replugging).
    pub id: String,
    /// The name Windows shows, e.g. "Microphone (fifine Microphone)".
    pub name: String,
}

/// The system's audio devices.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AudioDevices {
    pub inputs: Vec<AudioDevice>,
    pub outputs: Vec<AudioDevice>,
    /// Names of the current system default microphone and speakers.
    pub default_input: Option<String>,
    pub default_output: Option<String>,
}

/// List the active microphones and speakers. Blocking (a few to tens of milliseconds of
/// system calls): call it off the UI thread.
pub fn audio_devices() -> AudioDevices {
    let host = cpal::default_host();
    let name = |device: &cpal::Device| device.description().ok().map(|d| d.name().to_string());
    let mut out = AudioDevices {
        default_input: host.default_input_device().as_ref().and_then(name),
        default_output: host.default_output_device().as_ref().and_then(name),
        ..AudioDevices::default()
    };
    let Ok(all) = host.devices() else {
        return out;
    };
    for device in all.take(128) {
        let (Ok(id), Some(name)) = (device.id(), name(&device)) else {
            continue;
        };
        let entry = AudioDevice {
            id: id.to_string(),
            name,
        };
        if device.supports_input() {
            out.inputs.push(entry.clone());
        }
        if device.supports_output() {
            out.outputs.push(entry);
        }
    }
    out
}

/// Voice & Video's "Mic Test": the chosen microphone with the call's processing and send
/// gate, played back on the chosen speakers so you hear what others would. Runs until
/// dropped, or stops by itself once [`MicTest::level_db`] has not been read for two seconds
/// (the settings page closed).
pub struct MicTest {
    audio: crate::audio::Audio,
    failure: std::sync::Arc<std::sync::OnceLock<&'static str>>,
}
impl MicTest {
    pub fn start() -> MicTest {
        let failure: std::sync::Arc<std::sync::OnceLock<&'static str>> = Default::default();
        let failed = failure.clone();
        let audio = crate::audio::Audio::start_test(move |error| {
            let _ = failed.set(error);
        });
        MicTest { audio, failure }
    }
    /// Microphone level after processing, in dBFS (-100 when silent or not open yet).
    pub fn level_db(&self) -> f32 {
        self.audio.test_level()
    }
    /// Still capturing (false after a failure or the idle stop).
    pub fn is_running(&self) -> bool {
        self.failure.get().is_none() && self.audio.running()
    }
    /// Why the test cannot hear anything, if it cannot.
    pub fn error(&self) -> Option<&'static str> {
        self.failure.get().copied().or_else(|| {
            self.audio
                .microphone_problem()
                .map(crate::MicrophoneProblem::message)
        })
    }
}

/// The preferences are process-wide: tests that change them take turns.
#[cfg(test)]
pub(crate) fn test_serial() -> std::sync::MutexGuard<'static, ()> {
    static SERIAL: Mutex<()> = Mutex::new(());
    SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preferences_round_trip_and_clamp() {
        let _serial = test_serial();
        let before = device_revision();
        set_audio_settings(&AudioSettings {
            input_device: Some("wasapi:mic".into()),
            output_device: None,
            input_volume: 3.0,
            output_volume: f32::NAN,
            voice_isolation: true,
            deep_suppression: true,
            nearfield: false,
            echo_cancellation: true,
            automatic_gain_control: true,
            listen_to_mic: true,
            input_sensitivity_db: -200.0,
            automatic_sensitivity: true,
            stream_attenuation: 7.0,
        });
        let now = audio_settings();
        assert!(now.listen_to_mic && now.echo_cancellation);
        assert!(now.deep_suppression);
        assert_eq!(now.input_sensitivity_db, -100.0);
        assert_eq!(now.input_device.as_deref(), Some("wasapi:mic"));
        assert_eq!((now.input_volume, now.output_volume), (1.0, 1.0));
        assert!(now.voice_isolation && now.automatic_gain_control && now.automatic_sensitivity);
        assert!(automatic_sensitivity(), "with Voice Isolation on");
        assert_eq!(now.stream_attenuation, 1.0);
        assert!(device_revision() > before);
        // Changing only volumes keeps the device revision (no device reopen).
        let revision = device_revision();
        set_audio_settings(&AudioSettings {
            output_volume: 1.5,
            ..now.clone()
        });
        assert_eq!(device_revision(), revision);
        assert_eq!(output_gain(), 1.5);
        set_audio_settings(&AudioSettings::default());
    }

    #[test]
    fn white_noise_is_not_speech() {
        let _serial = test_serial();
        let mut processing = Processing::default();
        ISOLATION.store(true, Ordering::Release);
        // Fresh white noise each frame: RNNoise denoises it and doesn't call it speech.
        let mut seed = 1u32;
        for _ in 0..50 {
            let mut frame: Frame = std::array::from_fn(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 8) as f32 / 16_777_216.0 * 0.1 - 0.05
            });
            processing.apply(&mut frame);
        }
        assert!(!processing.speech(), "steady noise isn't speech");
        ISOLATION.store(false, Ordering::Release);
    }

    #[test]
    fn processing_scales_and_denoises_finitely() {
        let _serial = test_serial();
        let mut processing = Processing::default();
        INPUT_GAIN.store(0.5f32.to_bits(), Ordering::Release);
        let mut frame = [0.4f32; 960];
        processing.apply(&mut frame);
        assert!(frame.iter().all(|s| (*s - 0.2).abs() < 1e-6));
        ISOLATION.store(true, Ordering::Release);
        let mut noisy: Frame = std::array::from_fn(|i| ((i * 7919) % 200) as f32 / 1000.0 - 0.1);
        for _ in 0..10 {
            processing.apply(&mut noisy);
        }
        assert!(noisy.iter().all(|s| s.is_finite() && s.abs() <= 1.0));
        assert!(processing.denoiser.is_some());
        ISOLATION.store(false, Ordering::Release);
        processing.apply(&mut noisy);
        assert!(processing.denoiser.is_none(), "Studio frees the denoiser");
        assert!(!processing.speech() && !automatic_sensitivity(), "nothing detects speech without it");
        INPUT_GAIN.store(1.0f32.to_bits(), Ordering::Release);
    }

    #[test]
    fn deep_suppression_runs_finitely_and_is_freed_when_off() {
        let _serial = test_serial();
        let mut processing = Processing::default();
        ISOLATION.store(true, Ordering::Release);
        DEEP_SUPPRESSION.store(true, Ordering::Release);
        // Fewer hops than a timing window: a debug build never counts as too slow.
        let mut noisy: Frame = std::array::from_fn(|i| ((i * 7919) % 200) as f32 / 1000.0 - 0.1);
        for _ in 0..5 {
            processing.apply(&mut noisy);
        }
        assert!(processing.deep.is_some());
        assert!(noisy.iter().all(|s| s.is_finite() && s.abs() <= 1.0));
        DEEP_SUPPRESSION.store(false, Ordering::Release);
        processing.apply(&mut noisy);
        assert!(processing.deep.is_none(), "off frees the model");
        ISOLATION.store(false, Ordering::Release);
    }

    #[test]
    fn nearfield_runs_finitely_and_is_freed_when_off() {
        let _serial = test_serial();
        let mut processing = Processing::default();
        ISOLATION.store(true, Ordering::Release);
        NEARFIELD.store(true, Ordering::Release);
        let mut seed = 1u32;
        // One timing window; a debug build may be slow, so only finiteness and presence count.
        for _ in 0..25 {
            let mut noisy: Frame = std::array::from_fn(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 8) as f32 / 16_777_216.0 * 0.2 - 0.1
            });
            processing.apply(&mut noisy);
            assert!(noisy.iter().all(|s| s.is_finite() && s.abs() <= 1.0));
            assert!(processing.nf.is_some() || processing.nf_budget.slow);
        }
        NEARFIELD.store(false, Ordering::Release);
        let mut quiet = [0.0f32; 960];
        processing.apply(&mut quiet);
        assert!(processing.nf.is_none(), "off frees the stage");
        ISOLATION.store(false, Ordering::Release);
    }

    #[test]
    fn nearfield_wins_over_deep_when_both_set() {
        let _serial = test_serial();
        let mut processing = Processing::default();
        ISOLATION.store(true, Ordering::Release);
        NEARFIELD.store(true, Ordering::Release);
        DEEP_SUPPRESSION.store(true, Ordering::Release);
        let mut frame: Frame = std::array::from_fn(|i| ((i * 7919) % 200) as f32 / 1000.0 - 0.1);
        processing.apply(&mut frame);
        assert!(processing.nf.is_some() && processing.deep.is_none());
        NEARFIELD.store(false, Ordering::Release);
        DEEP_SUPPRESSION.store(false, Ordering::Release);
        ISOLATION.store(false, Ordering::Release);
    }

    #[test]
    fn echo_is_cancelled_first_and_freed_when_off() {
        let _serial = test_serial();
        let (far, echo) = crate::echo::test_call(3, 60);
        let frame = |samples: &[f32], k: usize| -> Frame { samples[k * 960..(k + 1) * 960].try_into().unwrap() };
        let mut processing = Processing::default();
        // Off: nothing is kept for the speakers' audio, and the echo goes through.
        processing.played(&frame(&far, 0));
        assert!(processing.echo.is_none());
        ECHO_CANCELLATION.store(true, Ordering::Release);
        let (mut heard, mut cleaned) = (0.0f64, 0.0f64);
        for k in 0..far.len() / 960 {
            processing.played(&frame(&far, k));
            let mut mic = frame(&echo, k);
            processing.apply(&mut mic);
            if k >= 100 {
                heard += frame(&echo, k).iter().map(|s| f64::from(*s).powi(2)).sum::<f64>();
                cleaned += mic.iter().map(|s| f64::from(*s).powi(2)).sum::<f64>();
            }
        }
        assert!(10.0 * (heard / cleaned).log10() > 25.0, "the echo should be gone after two seconds");
        // A new device starts the canceller over; turning it off frees it.
        processing.reset_echo();
        assert!(processing.echo.is_none());
        processing.played(&frame(&far, 0));
        assert!(processing.echo.is_some());
        ECHO_CANCELLATION.store(false, Ordering::Release);
        let mut mic = frame(&echo, 0);
        processing.apply(&mut mic);
        assert!(processing.echo.is_none());
        assert_eq!(mic, frame(&echo, 0), "off leaves the microphone as it is");
    }

    /// This machine's device list as RustCord sees it:
    /// `cargo test -p voice --lib -- --ignored --nocapture list_devices`.
    #[test]
    #[ignore]
    fn list_devices() {
        let start = std::time::Instant::now();
        let devices = audio_devices();
        println!("listed in {:?}", start.elapsed());
        println!("default input: {:?}", devices.default_input);
        println!("default output: {:?}", devices.default_output);
        for (kind, list) in [("input", &devices.inputs), ("output", &devices.outputs)] {
            for device in list {
                println!("{kind}: {} [{}]", device.name, device.id);
            }
        }
    }

    #[test]
    fn speech_needs_both_hops_to_start_and_one_to_go_on() {
        assert!(!gate_speech(false, [0.9, 0.1]) && !gate_speech(false, [0.1, 0.9]));
        assert!(gate_speech(false, [0.5, 0.9]));
        assert!(gate_speech(true, [0.9, 0.1]) && gate_speech(true, [0.1, 0.9]));
        assert!(!gate_speech(true, [0.1, f32::NAN]));
    }

    /// Listening comparison: `RC_AB_IN=<48 kHz mono 16-bit WAV> cargo test -p voice --release
    /// -- --ignored --nocapture ab_wav` writes `<input>.rnnoise.wav` and `<input>.df3.wav`:
    /// what a call with automatic sensitivity would send, silence where it sends nothing.
    #[test]
    #[ignore]
    fn ab_wav() {
        let _serial = test_serial();
        let path = std::env::var("RC_AB_IN").expect("RC_AB_IN: the input WAV");
        let bytes = std::fs::read(&path).expect("read RC_AB_IN");
        assert!(bytes.len() > 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WAVE", "not a WAV");
        let (mut at, mut format, mut data) = (12, None, None);
        while at + 8 <= bytes.len() {
            let size = u32::from_le_bytes(bytes[at + 4..at + 8].try_into().unwrap()) as usize;
            let body = &bytes[at + 8..bytes.len().min(at + 8 + size)];
            match &bytes[at..at + 4] {
                b"fmt " => format = Some(body),
                b"data" => data = Some(body),
                _ => {}
            }
            at += 8 + size + size % 2;
        }
        let format = format.expect("no fmt chunk");
        // Channels, sample rate and bits per sample.
        assert_eq!((&format[2..4], &format[4..8], &format[14..16]), (&1u16.to_le_bytes()[..], &48_000u32.to_le_bytes()[..], &16u16.to_le_bytes()[..]), "48 kHz mono 16-bit");
        let samples: Vec<f32> = data.expect("no data chunk").as_chunks::<2>().0.iter().map(|s| f32::from(i16::from_le_bytes(*s)) / 32_768.0).collect();
        for (name, deep) in [("rnnoise", false), ("df3", true)] {
            set_audio_settings(&AudioSettings {
                voice_isolation: true,
                deep_suppression: deep,
                automatic_gain_control: true,
                automatic_sensitivity: true,
                ..AudioSettings::default()
            });
            let (mut processing, mut gate) = (Processing::default(), crate::activity::InputGate::default());
            let frames = samples.len() / 960;
            let mut out = vec![0.0f32; frames * 960];
            let mut sent = 0;
            for (k, input) in samples.as_chunks::<960>().0.iter().enumerate() {
                let mut frame = *input;
                processing.apply(&mut frame);
                let threshold = if processing.speech() { -80 } else { i16::MAX };
                if gate.apply(&mut frame, Some(threshold)) {
                    if let Some(lead) = gate.take_lead() {
                        out[(k - 1) * 960..k * 960].copy_from_slice(&lead);
                        sent += 1;
                    }
                    out[k * 960..(k + 1) * 960].copy_from_slice(&frame);
                    sent += 1;
                }
            }
            let size = (out.len() * 2) as u32;
            let mut wav = [&b"RIFF"[..], &(36 + size).to_le_bytes(), b"WAVEfmt ", &16u32.to_le_bytes()].concat();
            for field in [1u16, 1] {
                wav.extend(field.to_le_bytes());
            }
            for field in [48_000u32, 96_000] {
                wav.extend(field.to_le_bytes());
            }
            for field in [2u16, 16] {
                wav.extend(field.to_le_bytes());
            }
            wav.extend(b"data");
            wav.extend(size.to_le_bytes());
            wav.extend(out.iter().flat_map(|s| ((s * 32_767.0) as i16).to_le_bytes()));
            let to = format!("{path}.{name}.wav");
            std::fs::write(&to, wav).expect("write the WAV");
            println!("{name}: {sent} of {frames} frames sent -> {to}{}", if processing.deep_budget.slow { " (DeepFilterNet was too slow: partly RNNoise)" } else { "" });
        }
        set_audio_settings(&AudioSettings::default());
    }

    /// End-to-end check of the noise modes through `Processing::apply`: delay, level, SI-SDR,
    /// timing and fifo drift; WAVs go to latency-bench\listen-e2e:
    /// `cargo test -p voice --release -- --ignored --nocapture nearfield_e2e_wav`.
    #[test]
    #[ignore]
    fn nearfield_e2e_wav() {
        const ROOT: &str = r"D:\00_Workspace\Code_Playground\Discord_Rust\latency-bench";
        let read = |path: &str| -> (Vec<f32>, u32) {
            let bytes = std::fs::read(path).expect("read WAV");
            let (mut at, mut rate, mut data) = (12, 0, &bytes[..0]);
            while at + 8 <= bytes.len() {
                let size = u32::from_le_bytes(bytes[at + 4..at + 8].try_into().unwrap()) as usize;
                let body = &bytes[at + 8..bytes.len().min(at + 8 + size)];
                match &bytes[at..at + 4] {
                    b"fmt " => rate = u32::from_le_bytes(body[4..8].try_into().unwrap()),
                    b"data" => data = body,
                    _ => {}
                }
                at += 8 + size + size % 2;
            }
            (data.as_chunks::<2>().0.iter().map(|s| f32::from(i16::from_le_bytes(*s)) / 32_768.0).collect(), rate)
        };
        let write = |path: &str, out: &[f32]| {
            let size = (out.len() * 2) as u32;
            let mut wav = [&b"RIFF"[..], &(36 + size).to_le_bytes(), b"WAVEfmt ", &16u32.to_le_bytes(), &1u16.to_le_bytes(), &1u16.to_le_bytes(), &48_000u32.to_le_bytes(), &96_000u32.to_le_bytes(), &2u16.to_le_bytes(), &16u16.to_le_bytes(), b"data", &size.to_le_bytes()].concat();
            wav.extend(out.iter().flat_map(|s| ((s.clamp(-1.0, 1.0) * 32_767.0).round() as i16).to_le_bytes()));
            std::fs::write(path, wav).expect("write WAV");
        };
        // 20 ms frames above 1/1000 of the loudest one: what the standalone evaluation counts.
        let active = |x: &[f32]| -> Vec<bool> {
            let power: Vec<f64> = x.chunks(960).map(|c| c.iter().map(|s| f64::from(*s).powi(2)).sum::<f64>() / c.len() as f64).collect();
            let top = power.iter().cloned().fold(0.0, f64::max);
            x.chunks(960).zip(&power).flat_map(|(c, p)| vec![*p > top / 1000.0; c.len()]).collect()
        };
        let energy = |x: &[f32], mask: &[bool]| -> f64 { x.iter().zip(mask).filter(|(_, m)| **m).map(|(s, _)| f64::from(*s).powi(2)).sum() };
        let arms = |x: &[f32]| -> f64 {
            let mask = active(x);
            (energy(x, &mask) / mask.iter().filter(|m| **m).count() as f64).sqrt()
        };
        // Gain of `y` over `x` (dB) on the frames where `x` is active.
        let gain = |y: &[f32], x: &[f32]| -> f64 {
            let mask = active(x);
            10.0 * ((energy(y, &mask) / energy(x, &mask).max(1e-20)) + 1e-20).log10()
        };
        let sisdr = |x: &[f32], y: &[f32]| -> f64 {
            let dot: f64 = x.iter().zip(y).map(|(a, b)| f64::from(*a) * f64::from(*b)).sum();
            let (xx, yy): (f64, f64) = (x.iter().map(|a| f64::from(*a).powi(2)).sum(), y.iter().map(|a| f64::from(*a).powi(2)).sum());
            let s = dot * dot / xx;
            10.0 * (s / (yy - s).max(1e-20)).log10()
        };
        // Delay of `y` behind `x` in samples (0..=MAX): coarse on 8-sample sums, then exact.
        const MAX: usize = 9_600;
        let delay = |x: &[f32], y: &[f32]| -> usize {
            let n = x.len().min(y.len() - MAX);
            let dec = |s: &[f32]| -> Vec<f32> { s.chunks_exact(8).map(|c| c.iter().sum()).collect() };
            let (xd, yd) = (dec(&x[..n]), dec(y));
            let score = |a: &[f32], b: &[f32]| -> f64 { a.iter().zip(b).map(|(a, b)| f64::from(*a) * f64::from(*b)).sum() };
            let coarse = (0..=MAX / 8).max_by(|a, b| score(&xd, &yd[*a..]).total_cmp(&score(&xd, &yd[*b..]))).unwrap();
            let around = coarse * 8;
            (around.saturating_sub(8)..=(around + 8).min(MAX)).max_by(|a, b| score(&x[..n], &y[*a..]).total_cmp(&score(&x[..n], &y[*b..]))).unwrap()
        };
        let run = |processing: &mut Processing, input: &[f32], times: &mut Vec<f64>| -> Vec<f32> {
            let mut out = Vec::with_capacity(input.len());
            for chunk in input.as_chunks::<960>().0 {
                let mut frame = *chunk;
                let start = std::time::Instant::now();
                processing.apply(&mut frame);
                times.push(start.elapsed().as_secs_f64() * 1e3);
                out.extend_from_slice(&frame);
            }
            assert_eq!(out.len(), input.len(), "output length");
            out
        };
        let _serial = test_serial();
        let wav48 = |name: &str| {
            let (x, rate) = read(&format!(r"{ROOT}\yt-clips\{name}.wav"));
            assert_eq!(rate, 48_000);
            x
        };
        // ESC-50 is 44.1 kHz: linear resampling is enough for noise; looped to the length wanted.
        let esc = |name: &str, len: usize| -> Vec<f32> {
            let (x, rate) = read(&format!(r"{ROOT}\esc50\{name}.wav"));
            assert_eq!(rate, 44_100);
            (0..len).map(|i| {
                let at = (i as f64 * 44_100.0 / 48_000.0) % x.len() as f64;
                let (k, f) = (at as usize, (at - at.floor()) as f32);
                x[k] * (1.0 - f) + x[(k + 1) % x.len()] * f
            }).collect()
        };
        let (win, lead_len) = (480_000usize, 192_000usize);
        let others: Vec<(&str, Vec<f32>, f64)> = vec![
            ("o1_babble", wav48("o1_babble"), -12.0),
            ("o2_speaker", wav48("o2_speaker"), -12.0),
            ("keyboard", esc("1-137-A-32", win), 5.0),
            ("vacuum", esc("1-100210-A-36", win), 5.0),
        ];
        let settings: [(&str, bool, bool, bool); 4] = [("rnnoise", true, false, false), ("df3", true, true, false), ("nearfield", true, false, true), ("none", false, false, false)];
        let apply = |(_, iso, deep, nf): (&str, bool, bool, bool)| {
            set_audio_settings(&AudioSettings { voice_isolation: iso, deep_suppression: deep, nearfield: nf, ..AudioSettings::default() });
        };
        std::fs::create_dir_all(format!(r"{ROOT}\listen-e2e")).expect("mkdir");
        let mut timing: Vec<Vec<f64>> = vec![vec![]; 4];
        let mut bad = [0usize; 4];
        println!("{:<22} {:<9} {:>6} {:>6} {:>6} {:>6} {:>6} {:>6} {:>6}", "scenario", "setting", "dly ms", "unp", "sdr", "gp", "go", "att", "pump");
        for primary in ["p1_vi", "p2_en"] {
            let s1: Vec<f32> = wav48(primary)[..win].to_vec();
            for (oname, other_full, level) in &others {
                let mut other: Vec<f32> = other_full[..win].to_vec();
                // Speech others sit `level` dB re the primary; noises sit at the given SNR.
                let scale = (arms(&s1) / arms(&other) * 10f64.powf(if *level < 0.0 { *level } else { -*level } / 20.0)) as f32;
                other.iter_mut().for_each(|s| *s *= scale);
                let mix: Vec<f32> = s1.iter().zip(&other).map(|(a, b)| a + b).collect();
                let alone: Vec<f32> = s1[..lead_len].iter().chain(&other).copied().collect();
                let scenario = format!("{primary}+{oname}");
                write(&format!(r"{ROOT}\listen-e2e\{scenario}.input.wav"), &mix);
                for (i, setting) in settings.iter().enumerate() {
                    apply(*setting);
                    let mut processing = Processing::default();
                    let y = run(&mut processing, &mix, &mut timing[i]);
                    let mut processing = Processing::default();
                    let ya = run(&mut processing, &alone, &mut timing[i]);
                    bad[i] += y.iter().chain(&ya).filter(|s| !s.is_finite()).count();
                    write(&format!(r"{ROOT}\listen-e2e\{scenario}.{}.wav", setting.0), &y);
                    let d = delay(&s1[..win - MAX], &y);
                    let (da, n) = (delay(&alone[..alone.len() - MAX], &ya), win - d);
                    let sdr = sisdr(&s1[..n], &y[d..]);
                    let unp = sisdr(&s1, &mix);
                    let gp = gain(&ya[da..da + lead_len], &alone[..lead_len]);
                    let go = gain(&ya[lead_len + da..], &alone[lead_len..alone.len() - da]);
                    // Pumping: spread of the primary's gain over 1 s blocks of the lead-in.
                    let blocks: Vec<f64> = (0..4).map(|b| gain(&ya[da + b * 48_000..da + (b + 1) * 48_000], &alone[b * 48_000..(b + 1) * 48_000])).collect();
                    let pump = blocks.iter().cloned().fold(f64::MIN, f64::max) - blocks.iter().cloned().fold(f64::MAX, f64::min);
                    println!("{:<22} {:<9} {:>6.1} {:>6.1} {:>6.1} {:>6.1} {:>6.1} {:>6.1} {:>6.1}", scenario, setting.0, d as f64 / 48.0, unp, sdr, gp, go, gp - go, pump);
                }
            }
        }
        println!("{:<9} {:>9} {:>9} {:>9} {:>8}", "setting", "mean ms", "p99 ms", "max ms", "nonfinite");
        for (i, setting) in settings.iter().enumerate() {
            let mut t = timing[i].clone();
            t.sort_by(f64::total_cmp);
            println!("{:<9} {:>9.3} {:>9.3} {:>9.3} {:>8}", setting.0, t.iter().sum::<f64>() / t.len() as f64, t[t.len() * 99 / 100], t[t.len() - 1], bad[i]);
        }
        // Fifo: 120 s of looped audio; the delay must not drift.
        let clip = wav48("p1_vi");
        let long: Vec<f32> = clip.iter().cycle().take(120 * 48_000).copied().collect();
        for setting in &settings[2..3] {
            apply(*setting);
            let mut processing = Processing::default();
            let mut times = vec![];
            let y = run(&mut processing, &long, &mut times);
            let seg = 10 * 48_000;
            let first = delay(&long[..seg], &y[..seg + MAX]);
            let end = long.len() - seg - MAX;
            let last = delay(&long[end..end + seg], &y[end..end + seg + MAX]);
            println!("fifo {}: delay start {:.1} ms, end {:.1} ms, nonfinite {}, slow fallback {}", setting.0, first as f64 / 48.0, last as f64 / 48.0, y.iter().filter(|s| !s.is_finite()).count(), processing.nf_budget.slow);
            assert_eq!(first, last, "fifo drift");
        }
        set_audio_settings(&AudioSettings::default());
    }

    /// CPU cost of Voice Isolation: `cargo test -p voice --release -- --ignored --nocapture rnnoise_cost`.
    #[test]
    #[ignore]
    fn rnnoise_cost() {
        let _serial = test_serial();
        ISOLATION.store(true, Ordering::Release);
        let mut processing = Processing::default();
        // A tone over noise, fresh each frame (silence would take RNNoise's shortcut).
        let input: Frame = std::array::from_fn(|i| (i as f32 * 0.05).sin() * 0.2 + ((i * 7919) % 200) as f32 / 4000.0);
        let frames = 500; // 10 s of audio
        let start = std::time::Instant::now();
        for _ in 0..frames {
            let mut frame = input;
            processing.apply(&mut frame);
        }
        let per_frame = start.elapsed() / frames;
        ISOLATION.store(false, Ordering::Release);
        println!("RNNoise: {per_frame:?} per 20 ms frame = {:.2}% of one core", per_frame.as_secs_f64() / 0.02 * 100.0);
    }

    /// CPU cost of Echo Cancellation (the played audio and the microphone, while the far end
    /// talks): `cargo test -p voice --release -- --ignored --nocapture echo_cancellation_cost`.
    #[test]
    #[ignore]
    fn echo_cancellation_cost() {
        let _serial = test_serial();
        ECHO_CANCELLATION.store(true, Ordering::Release);
        let mut processing = Processing::default();
        let (far, echo) = crate::echo::test_call(10, 80);
        let frames: Vec<(Frame, Frame)> = (0..far.len() / 960)
            .map(|k| {
                let range = k * 960..(k + 1) * 960;
                (far[range.clone()].try_into().unwrap(), echo[range].try_into().unwrap())
            })
            .collect();
        let start = std::time::Instant::now();
        for (played, heard) in &frames {
            processing.played(played);
            let mut frame = *heard;
            processing.apply(&mut frame);
        }
        let per_frame = start.elapsed() / frames.len() as u32;
        ECHO_CANCELLATION.store(false, Ordering::Release);
        println!("Echo cancellation: {per_frame:?} per 20 ms frame = {:.2}% of one core", per_frame.as_secs_f64() / 0.02 * 100.0);
    }
}
