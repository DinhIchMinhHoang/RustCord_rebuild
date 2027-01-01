//! Microphones whose sound gets lost in the effects their maker put into Windows (#743).
//!
//! Some laptops' effects (AISpeech's, on Intel's microphones) hand nothing but zeros to
//! programs they don't know. Windows can also give a microphone without any effects ("raw"),
//! as browsers ask for it. RustCord does so only where it has to, because on every other PC
//! the effects are wanted: a microphone that has been silent, to the last digit, since it was
//! opened is listened to a second time without them. A muted one is silent both ways, and one
//! with a noise gate speaks up by itself when it gets loud. So when only the second one does,
//! the effects are to blame, and the microphone is used without them until RustCord is closed.

use cpal::traits::{DeviceTrait, StreamTrait};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::time::{Duration, Instant};

/// How long a microphone may be silent before it is looked into.
const SILENT: Duration = Duration::from_secs(2);
/// Below this (-80 dBFS) a sample counts as silence: some effects leave a trace of the sound.
const TRACE: f32 = 1e-4;
/// Somebody talking or a noise nearby (-36 dBFS), not the room.
const LOUD: f32 = 0.016;
/// How much loud sound (10 ms pieces) it takes: half a second.
const LOUD_PIECES: u32 = 50;

/// The microphones (their IDs) that are used without their effects.
static WITHOUT: Mutex<Vec<String>> = Mutex::new(Vec::new());

pub(crate) fn known(device: &cpal::Device) -> bool {
    let Ok(id) = device.id() else { return false };
    WITHOUT.lock().unwrap_or_else(PoisonError::into_inner).contains(&id.to_string())
}

/// Whether a microphone has given any sound since it was opened.
#[derive(Clone, Default)]
pub(crate) struct Heard(Arc<AtomicBool>);

impl Heard {
    /// Called with everything the microphone gives, on its own thread.
    pub fn listen<T: cpal::SizedSample>(&self, data: &[T])
    where
        f32: cpal::FromSample<T>,
    {
        if !self.0.load(Ordering::Relaxed) && data.iter().any(|sample| sample.to_sample::<f32>().abs() > TRACE) {
            self.0.store(true, Ordering::Relaxed);
        }
    }

    fn anything(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

/// `device` as it is to be used: without its effects if they were found to swallow its sound.
pub(crate) fn microphone(device: cpal::Device) -> cpal::Device {
    known(&device).then(|| without_effects(&device)).flatten().unwrap_or(device)
}

#[cfg(windows)]
fn without_effects(device: &cpal::Device) -> Option<cpal::Device> {
    use cpal::platform::DeviceInner;
    match device.as_inner() {
        DeviceInner::Wasapi(device) => Some(DeviceInner::Wasapi(device.without_effects()).into()),
        #[allow(unreachable_patterns)]
        _ => None,
    }
}
#[cfg(not(windows))]
fn without_effects(_: &cpal::Device) -> Option<cpal::Device> {
    None
}

/// The watch over a microphone that was just opened.
pub(crate) struct Watch {
    opened: Instant,
    heard: Heard,
    /// The same microphone without its effects.
    second: Option<Second>,
    /// Nothing more to find out.
    done: bool,
}

/// It is open on a thread of its own, which waits until this is dropped: opening it can take
/// a while, and the call goes on.
struct Second {
    _open: mpsc::Sender<()>,
    /// How many loud pieces it gave.
    loud: Arc<AtomicU32>,
}

impl Watch {
    pub fn new(heard: Heard) -> Self {
        Self { opened: Instant::now(), heard, second: None, done: !cfg!(windows) }
    }

    /// Looks after the open microphone (`find` gives it again). True once it turned out that
    /// its effects swallow its sound: opened again, it comes without them.
    pub fn check(&mut self, find: impl FnOnce() -> Option<cpal::Device>) -> bool {
        if self.done {
            return false;
        }
        if self.heard.anything() {
            (self.second, self.done) = (None, true);
            return false;
        }
        let Some(second) = &self.second else {
            if self.opened.elapsed() >= SILENT {
                // (One that is used without them already is just quiet.)
                self.second = find().filter(|device| !known(device)).and_then(listen_without_effects);
                self.done = self.second.is_none();
            }
            return false;
        };
        if second.loud.load(Ordering::Relaxed) < LOUD_PIECES {
            return false;
        }
        (self.second, self.done) = (None, true);
        let Some(id) = find().and_then(|device| device.id().ok()) else { return false };
        WITHOUT.lock().unwrap_or_else(PoisonError::into_inner).push(id.to_string());
        true
    }
}

/// Listens to `device` without its effects, only for how loud it is.
fn listen_without_effects(device: cpal::Device) -> Option<Second> {
    let bare = without_effects(&device)?;
    let loud = Arc::new(AtomicU32::new(0));
    let (open, over) = mpsc::channel::<()>();
    let heard = loud.clone();
    let listen = move || {
        let _stream = open_bare(&bare, &heard);
        let _ = over.recv();
    };
    std::thread::Builder::new().name("rustcord-microphone-2".into()).spawn(listen).ok()?;
    Some(Second { _open: open, loud })
}

fn open_bare(bare: &cpal::Device, loud: &Arc<AtomicU32>) -> Option<cpal::Stream> {
    let opened = crate::audio::first_that_opens(bare, |config| {
        let meter = Meter { piece: config.sample_rate() as usize / 100 * usize::from(config.channels()), peak: 0.0, seen: 0, loud: loud.clone() };
        let stream_config = config.config();
        let stream = match config.sample_format() {
            cpal::SampleFormat::F32 => meter.stream::<f32>(bare, stream_config),
            cpal::SampleFormat::I16 => meter.stream::<i16>(bare, stream_config),
            cpal::SampleFormat::I32 => meter.stream::<i32>(bare, stream_config),
            _ => return Err("its sample format is not supported".into()),
        }?;
        stream.play()?;
        Ok(stream)
    });
    match opened {
        Ok(stream) => {
            log::info!("voice audio: the microphone is silent; listening to it without Windows' sound effects too");
            Some(stream)
        }
        Err(error) => {
            log::info!("voice audio: the microphone is silent, and there is none without sound effects ({error})");
            None
        }
    }
}

/// Counts loud pieces of 10 ms.
struct Meter {
    piece: usize,
    peak: f32,
    seen: usize,
    loud: Arc<AtomicU32>,
}

impl Meter {
    fn listen<T: cpal::SizedSample>(&mut self, data: &[T])
    where
        f32: cpal::FromSample<T>,
    {
        for sample in data {
            self.peak = self.peak.max(sample.to_sample::<f32>().abs());
            self.seen += 1;
            if self.seen >= self.piece {
                if self.peak >= LOUD {
                    self.loud.fetch_add(1, Ordering::Relaxed);
                }
                (self.peak, self.seen) = (0.0, 0);
            }
        }
    }

    fn stream<T: cpal::SizedSample>(mut self, device: &cpal::Device, config: cpal::StreamConfig) -> Result<cpal::Stream, cpal::Error>
    where
        f32: cpal::FromSample<T>,
    {
        device.build_input_stream(config, move |data: &[T], _| self.listen(data), |_| {}, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_real_sound_counts_as_heard() {
        let heard = Heard::default();
        heard.listen(&[0.0f32; 480]);
        heard.listen(&[0i16; 480]);
        // What AISpeech's effects leave of it at 16 kHz.
        heard.listen(&[0.00002f32, -0.00002]);
        assert!(!heard.anything());
        heard.listen(&[0i16, 12]);
        assert!(heard.anything());
    }

    #[test]
    fn half_a_second_of_talking_is_loud_and_a_room_is_not() {
        let loud = Arc::new(AtomicU32::new(0));
        let mut meter = Meter { piece: 480, peak: 0.0, seen: 0, loud: loud.clone() };
        // A quiet room, for ten seconds.
        for _ in 0..1000 {
            meter.listen(&[0.004f32, -0.008].repeat(240));
        }
        assert_eq!(loud.load(Ordering::Relaxed), 0);
        // Talking, in pieces as uneven as devices give them.
        let talk = [0.0f32, 0.05, -0.03].repeat(8_000);
        for piece in talk.chunks(441) {
            meter.listen(piece);
        }
        assert_eq!(loud.load(Ordering::Relaxed), LOUD_PIECES);
    }

    #[test]
    fn a_microphone_that_was_heard_is_not_looked_into() {
        let heard = Heard::default();
        let mut watch = Watch::new(heard.clone());
        watch.opened = Instant::now().checked_sub(SILENT).unwrap_or_else(Instant::now);
        heard.listen(&[0.1f32]);
        assert!(!watch.check(|| panic!("not to be asked for")));
        assert!(watch.done);
    }

    /// `cargo test -p voice -- --ignored --nocapture without_windows_effects`
    #[cfg(windows)]
    #[test]
    #[ignore = "needs a microphone"]
    fn a_microphone_opens_without_windows_effects() {
        use cpal::traits::HostTrait;
        let host = cpal::default_host();
        for device in host.input_devices().expect("microphones") {
            let name = crate::audio::label(&device);
            let Some(second) = listen_without_effects(device.clone()) else {
                println!("{name}: not without effects");
                continue;
            };
            std::thread::sleep(Duration::from_millis(700));
            // As if it was loud, while the one with the effects gave nothing.
            println!("{name}: {} loud pieces", second.loud.swap(LOUD_PIECES, Ordering::Relaxed));
            let mut watch = Watch::new(Heard::default());
            watch.second = Some(second);
            assert!(!known(&device));
            assert!(watch.check(|| Some(device.clone())) && known(&device));
            // Opened again it comes without them, and isn't looked into another time.
            let again = microphone(device.clone());
            let _reopened = crate::audio::first_that_opens(&again, |config| {
                Ok(again.build_input_stream(config.config(), |_: &[f32], _| {}, |_| {}, None)?)
            })
            .unwrap();
            let mut watch = Watch::new(Heard::default());
            watch.opened = Instant::now().checked_sub(SILENT).unwrap();
            assert!(!watch.check(|| Some(device.clone())) && watch.done);
        }
    }
}
