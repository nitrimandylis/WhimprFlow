//! Microphone capture for WhimprFlow.
//!
//! [`start`] opens the default input device and streams audio. While it runs it
//! downmixes to mono, accumulates the whole utterance, and invokes a throttled
//! callback with a small rolling window of RMS levels (0..1) for the pill's live
//! waveform. [`CaptureHandle::stop`] returns the accumulated mono samples plus the
//! device sample rate, ready for resampling to 16 kHz and handing to ASR.
//!
//! cpal's macOS `Stream` is not `Send`, so the stream is created and owned on a
//! dedicated thread; control flows over channels.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

/// Number of bars in the rolling waveform window (matches the pill's bar count).
const WAVE_BARS: usize = 6;
/// Emit the waveform at ~30 fps.
const EMIT_INTERVAL: Duration = Duration::from_millis(33);
/// Perceptual gain applied to raw RMS so speech fills the meter without clipping.
const LEVEL_GAIN: f32 = 14.0;

/// The captured audio for one utterance.
pub struct CaptureResult {
    /// Mono samples at `sample_rate` (device-native; resample before ASR).
    pub samples: Vec<f32>,
    pub sample_rate: u32,
}

impl CaptureResult {
    pub fn duration_secs(&self) -> f32 {
        if self.sample_rate == 0 {
            0.0
        } else {
            self.samples.len() as f32 / self.sample_rate as f32
        }
    }
}

/// A running capture. Drop or [`stop`](Self::stop) to end it.
///
/// One handle can record several utterances: [`take`](Self::take) ends one but
/// leaves the microphone open, and [`resume`](Self::resume) begins the next.
/// Opening a microphone is slow (AirPods need over a second to switch into
/// microphone mode), so reusing an open one makes the next dictation instant.
pub struct CaptureHandle {
    stop_tx: Sender<()>,
    join: Option<JoinHandle<()>>,
    shared: Arc<Shared>,
    device_name: String,
    sample_rate: u32,
}

/// What the audio callback and the [`CaptureHandle`] both touch.
#[derive(Default)]
struct Shared {
    /// Mono samples of the current utterance.
    samples: Mutex<Vec<f32>>,
    /// False between utterances: the audio that arrives then is thrown away.
    recording: AtomicBool,
    /// Whether `on_live` has been called for the current utterance.
    live: AtomicBool,
    /// The device reported an error, e.g. the headset was switched off.
    failed: AtomicBool,
}

impl CaptureHandle {
    /// Close the microphone and return the accumulated audio.
    pub fn stop(self) -> CaptureResult {
        self.take()
        // Dropping `self` closes the stream.
    }

    /// End this utterance and return its audio, leaving the microphone open.
    pub fn take(&self) -> CaptureResult {
        self.shared.recording.store(false, Ordering::SeqCst);
        CaptureResult {
            samples: std::mem::take(&mut *self.shared.samples.lock().unwrap()),
            sample_rate: self.sample_rate,
        }
    }

    /// Start a new utterance on the microphone that is already open.
    pub fn resume(&self) {
        self.shared.samples.lock().unwrap().clear();
        self.shared.live.store(false, Ordering::SeqCst);
        self.shared.recording.store(true, Ordering::SeqCst);
    }

    /// Whether this still-open microphone is the one `device_name` asks for now.
    /// False after a device error, a settings change, or a new system default.
    pub fn can_reuse(&self, device_name: &str) -> bool {
        if self.shared.failed.load(Ordering::SeqCst) {
            return false;
        }
        let wanted = find_device(&cpal::default_host(), device_name).and_then(|d| d.name().ok());
        wanted.as_deref() == Some(self.device_name.as_str())
    }
}

/// The input device called `name`, or the system default when `name` is empty
/// or no longer present.
fn find_device(host: &cpal::Host, name: &str) -> Option<cpal::Device> {
    let chosen = if name.trim().is_empty() {
        None
    } else {
        host.input_devices()
            .ok()
            .and_then(|mut ds| ds.find(|d| d.name().map(|n| n == name).unwrap_or(false)))
    };
    chosen.or_else(|| host.default_input_device())
}

impl Drop for CaptureHandle {
    fn drop(&mut self) {
        // If dropped without an explicit stop, still end the capture thread.
        let _ = self.stop_tx.send(());
        if let Some(h) = self.join.take() {
            let _ = h.join();
        }
    }
}

/// Start capturing from the default input device.
///
/// `on_bars` is called ~30x/second with `WAVE_BARS` RMS levels in `[0, 1]`
/// (oldest→newest), from the audio thread. Returns once the stream is playing (so
/// a microphone-permission failure surfaces here, not silently).
pub fn start<F>(on_bars: F) -> anyhow::Result<CaptureHandle>
where
    F: Fn(&[f32]) + Send + 'static,
{
    start_on_device("", || {}, on_bars)
}

/// Names of the available input devices, for the microphone picker.
pub fn input_device_names() -> Vec<String> {
    let host = cpal::default_host();
    match host.input_devices() {
        Ok(devices) => devices.filter_map(|d| d.name().ok()).collect(),
        Err(_) => Vec::new(),
    }
}

/// As [`start`], but capturing from a named input device. An empty name — or one
/// that is no longer present, e.g. a headset that has since been unplugged — falls
/// back to the system default rather than failing to record at all.
///
/// `on_live` is called once per utterance, when the first real audio arrives. A
/// Bluetooth headset sends exact zeros for about a second before that, so
/// anything said earlier is lost. Do not tell the user to speak before this.
pub fn start_on_device<L, F>(device_name: &str, on_live: L, on_bars: F) -> anyhow::Result<CaptureHandle>
where
    L: Fn() + Send + 'static,
    F: Fn(&[f32]) + Send + 'static,
{
    let device_name = device_name.to_string();
    let shared = Arc::new(Shared {
        recording: AtomicBool::new(true),
        ..Default::default()
    });
    let shared_out = shared.clone();
    let (stop_tx, stop_rx) = channel::<()>();
    let (ready_tx, ready_rx) = channel::<anyhow::Result<(String, u32)>>();

    let join = std::thread::spawn(move || {
        let host = cpal::default_host();
        let device = match find_device(&host, &device_name) {
            Some(d) => d,
            None => {
                let _ = ready_tx.send(Err(anyhow::anyhow!("no default input device")));
                return;
            }
        };
        let supported = match device.default_input_config() {
            Ok(c) => c,
            Err(e) => {
                let _ = ready_tx.send(Err(anyhow::anyhow!("no default input config: {e}")));
                return;
            }
        };

        let sample_format = supported.sample_format();
        let sample_rate = supported.sample_rate().0;
        let channels = supported.channels().max(1) as usize;
        let config = supported.config();

        let opened_name = device.name().unwrap_or_default();
        let shared_err = shared.clone();

        let mut ring: VecDeque<f32> = VecDeque::from(vec![0.0f32; WAVE_BARS]);
        let mut last_emit = Instant::now();
        let err_fn = move |e| {
            shared_err.failed.store(true, Ordering::SeqCst);
            eprintln!("[whimpr-audio] stream error: {e}");
        };

        // Only the common f32 input format is handled for now; other formats error
        // out clearly rather than capturing silence.
        let stream = match sample_format {
            cpal::SampleFormat::F32 => device.build_input_stream(
                &config,
                move |data: &[f32], _| {
                    if !shared.recording.load(Ordering::SeqCst) {
                        return;
                    }
                    if data.iter().any(|s| *s != 0.0) && !shared.live.swap(true, Ordering::SeqCst) {
                        on_live();
                    }
                    let frames = data.len() / channels;
                    let mut sumsq = 0.0f32;
                    {
                        let mut buf = shared.samples.lock().unwrap();
                        buf.reserve(frames);
                        for f in 0..frames {
                            let mut acc = 0.0f32;
                            for c in 0..channels {
                                acc += data[f * channels + c];
                            }
                            let mono = acc / channels as f32;
                            buf.push(mono);
                            sumsq += mono * mono;
                        }
                    }
                    if last_emit.elapsed() >= EMIT_INTERVAL {
                        last_emit = Instant::now();
                        let rms = if frames > 0 {
                            (sumsq / frames as f32).sqrt()
                        } else {
                            0.0
                        };
                        let level = (rms * LEVEL_GAIN).clamp(0.0, 1.0);
                        ring.pop_front();
                        ring.push_back(level);
                        let bars: Vec<f32> = ring.iter().copied().collect();
                        on_bars(&bars);
                    }
                },
                err_fn,
                None,
            ),
            other => {
                let _ = ready_tx.send(Err(anyhow::anyhow!("unsupported sample format {other:?}")));
                return;
            }
        };

        let stream = match stream {
            Ok(s) => s,
            Err(e) => {
                let _ = ready_tx.send(Err(anyhow::anyhow!("failed to build input stream: {e}")));
                return;
            }
        };
        if let Err(e) = stream.play() {
            let _ = ready_tx.send(Err(anyhow::anyhow!("failed to start stream: {e}")));
            return;
        }
        let _ = ready_tx.send(Ok((opened_name, sample_rate)));

        // Keep the stream alive on this thread until asked to stop.
        let _ = stop_rx.recv();
        drop(stream);
    });

    match ready_rx.recv() {
        Ok(Ok((device_name, sample_rate))) => Ok(CaptureHandle {
            stop_tx,
            join: Some(join),
            shared: shared_out,
            device_name,
            sample_rate,
        }),
        Ok(Err(e)) => Err(e),
        Err(_) => Err(anyhow::anyhow!("capture thread exited before starting")),
    }
}

/// Resample mono `input` from `src_rate` to 16 kHz (what ASR models expect):
/// a moving-average low-pass sized to the decimation ratio, then linear
/// interpolation. The low-pass is what stops content above 8 kHz folding back
/// into the speech band (aliasing), which plain interpolation did on 48 kHz mics.
/// Returns `input` unchanged when already at 16 kHz.
pub fn resample_to_16k(input: &[f32], src_rate: u32) -> Vec<f32> {
    const DST: u32 = 16_000;
    if src_rate == DST || src_rate == 0 || input.is_empty() {
        return input.to_vec();
    }
    // ponytail: box filter, not a windowed sinc. Good enough for speech; swap in
    // a proper FIR if Whisper accuracy on 48 kHz mics is ever measured lacking.
    let window = (src_rate as f64 / DST as f64).round() as usize;
    let input: std::borrow::Cow<[f32]> = if window > 1 {
        std::borrow::Cow::Owned(box_filter(input, window))
    } else {
        std::borrow::Cow::Borrowed(input)
    };
    let input = &input[..];
    let ratio = DST as f64 / src_rate as f64;
    let out_len = ((input.len() as f64) * ratio).round() as usize;
    let mut out = Vec::with_capacity(out_len);
    for i in 0..out_len {
        let src_pos = i as f64 / ratio;
        let idx = src_pos.floor() as usize;
        let frac = (src_pos - idx as f64) as f32;
        let a = input.get(idx).copied().unwrap_or(0.0);
        let b = input.get(idx + 1).copied().unwrap_or(a);
        out.push(a + (b - a) * frac);
    }
    out
}

/// Centred moving average of width `window` (odd widths centre exactly; even
/// widths lean half a sample late, which is irrelevant for ASR).
fn box_filter(input: &[f32], window: usize) -> Vec<f32> {
    let half = window / 2;
    let n = input.len();
    let mut out = Vec::with_capacity(n);
    let mut sum = 0.0f32;
    let mut count = 0usize;
    // Prime the window with the first `half` samples to the right of index 0.
    for &x in input.iter().take(half) {
        sum += x;
        count += 1;
    }
    for i in 0..n {
        // Add the sample entering on the right, drop the one leaving on the left.
        if i + half < n {
            sum += input[i + half];
            count += 1;
        }
        if i > half {
            sum -= input[i - half - 1];
            count -= 1;
        }
        out.push(sum / count as f32);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn box_filter_smooths_a_spike_and_keeps_dc() {
        let flat = vec![0.5f32; 10];
        let out = box_filter(&flat, 3);
        assert!(out.iter().all(|&v| (v - 0.5).abs() < 1e-6), "DC must pass unchanged");
        let mut spike = vec![0.0f32; 9];
        spike[4] = 1.0;
        let out = box_filter(&spike, 3);
        assert!((out[4] - 1.0 / 3.0).abs() < 1e-6);
        assert!((out[3] - 1.0 / 3.0).abs() < 1e-6);
        assert_eq!(out[1], 0.0);
    }

    #[test]
    fn resample_attenuates_a_tone_above_nyquist() {
        // A 20 kHz tone at 48 kHz would alias into the speech band without the
        // low-pass; after filtering it must come out much quieter than it went in.
        let n = 48_000;
        let tone: Vec<f32> = (0..n)
            .map(|i| (2.0 * std::f32::consts::PI * 20_000.0 * i as f32 / 48_000.0).sin())
            .collect();
        let out = resample_to_16k(&tone, 48_000);
        let peak = out.iter().fold(0f32, |m, &s| m.max(s.abs()));
        assert!(peak < 0.35, "aliased tone should be attenuated, got peak {peak}");
    }

    #[test]
    fn resample_48k_to_16k_thirds_the_length() {
        let input = vec![0.0f32; 48_000];
        let out = resample_to_16k(&input, 48_000);
        assert!((out.len() as i64 - 16_000).abs() <= 1);
    }

    #[test]
    fn resample_noop_at_16k() {
        let input = vec![0.1f32, 0.2, 0.3];
        assert_eq!(resample_to_16k(&input, 16_000), input);
    }
}
