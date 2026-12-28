//! Opus VoIP, mono, 20 ms. Audio is optional and never saved to a document.
//! Only the capture worker encodes, and only the playback worker decodes.
//! The device callbacks never wait for a network read or a codec.
mod cleanup;
use super::*;
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use opus::{Application, Bitrate, Channels, Decoder, Encoder, Signal};
use std::collections::VecDeque;
use std::sync::atomic::AtomicU8;

/// These controls belong to this listener only. No settings or meter readings
/// are carried in a voice packet or written into the project.
struct Levels {
    denoise: AtomicBool,
    volume: AtomicU8,
    peak: AtomicU8,
    individual: Mutex<HashMap<u64, (u8, bool)>>,
    talking: Mutex<HashMap<u64, Instant>>,
}
impl Default for Levels {
    fn default() -> Self {
        Self {
            denoise: AtomicBool::new(true),
            volume: AtomicU8::new(85),
            peak: AtomicU8::new(0),
            talking: Default::default(),
            individual: Default::default(),
        }
    }
}
impl Levels {
    fn sample(&self, block: &Block) {
        let peak = block
            .iter()
            .filter(|v| v.is_finite())
            .fold(0f32, |p, v| p.max(v.abs()));
        let value = (peak.clamp(0., 1.) * 100.).round() as u8;
        // Fast attack, slower release. Keep it readable at the UI polling rate.
        let last = self.peak.load(Ordering::Relaxed);
        self.peak
            .store(value.max(last.saturating_sub(5)), Ordering::Relaxed);
    }
    // Mark only audible decoded blocks. Comfort noise and silence should
    // not light up a participant. Keep no audio in this indicator.
    fn mark_speech(&self, id: u64, block: &Block, now: Instant) {
        let power = block.iter().map(|v| v * v).sum::<f32>() / SAMPLES as f32;
        if !power.is_finite() || power < 0.0001 {
            return;
        }
        if let Ok(mut active) = self.talking.try_lock() {
            active.retain(|_, t| now.saturating_duration_since(*t) < Duration::from_millis(420));
            if active.len() < MAX_MEMBERS + 1 || active.contains_key(&id) {
                active.insert(id, now);
            }
        }
    }
    fn speaking(&self, id: u64, now: Instant) -> bool {
        self.talking.lock().is_ok_and(|v| {
            v.get(&id)
                .is_some_and(|t| now.saturating_duration_since(*t) < Duration::from_millis(420))
        })
    }
    fn mix(&self, id: u64) -> (u8, bool) {
        self.individual
            .lock()
            .ok()
            .and_then(|v| v.get(&id).copied())
            .unwrap_or((100, false))
    }
    fn output(&self, id: u64) -> f32 {
        let (gain, mute) = self.mix(id);
        if mute {
            0.
        } else {
            self.gain() * (f32::from(gain.min(200)) / 100.)
        }
    }
    fn gain(&self) -> f32 {
        self.volume.load(Ordering::Relaxed).min(100) as f32 / 100.
    }
}

const RATE: u32 = 24000;
const SAMPLES: usize = 480;
const MAX_BYTES: usize = 240;
type Block = [f32; SAMPLES];
type Audio = (u64, Vec<u8>, Instant);
fn parse(body: &str) -> Option<Vec<u8>> {
    if body.is_empty() || body.len() > MAX_BYTES * 4 / 3 {
        return None;
    }
    let payload = B64.decode(body).ok()?;
    (opus::packet::get_nb_channels(&payload).ok()? == Channels::Mono
        && opus::packet::get_nb_samples(&payload, RATE).ok()? == SAMPLES)
        .then_some(payload)
}
pub(super) fn valid(body: &str) -> bool {
    parse(body).is_some()
}

fn encoder() -> Result<Encoder, opus::Error> {
    let mut enc = Encoder::new(RATE, Channels::Mono, Application::Voip)?;
    enc.set_signal(Signal::Voice)?;
    enc.set_bitrate(Bitrate::Bits(36000))?;
    enc.set_complexity(6)?;
    enc.set_vbr(true)?;
    enc.set_dtx(true)?;
    Ok(enc)
}

#[derive(Clone, Default)]
pub(super) struct Speaker(Arc<Mutex<Option<mpsc::SyncSender<Audio>>>>);
impl Speaker {
    pub(super) fn play(&self, id: u64, body: &str) {
        if let Some(tx) = self.0.lock().unwrap().as_ref() {
            if let Some(data) = parse(body) {
                let _ = tx.try_send((id, data, Instant::now()));
            }
        }
    }
    pub(super) fn stop(&self) {
        self.0.lock().unwrap().take();
    }
}

// A fixed-rate continuous source per speaker. Starting a new short-lived sink
// for every packet can restart resampling and clip syllables at packet edges.
#[derive(Default)]
struct Jitter {
    started: bool,
    waiting: u8,
    pending: VecDeque<Block>,
}
impl Jitter {
    fn push(&mut self, b: Block) {
        if self.pending.len() == 8 {
            self.pending.pop_front();
        }
        self.pending.push_back(b);
    }
    fn take(&mut self) -> Block {
        // Give even a final short word a bounded wait during silence/DTX.
        if !self.started && !self.pending.is_empty() && self.pending.len() < 3 && self.waiting < 3 {
            self.waiting += 1;
            return [0.; SAMPLES];
        }
        self.waiting = 0;
        if let Some(block) = self.pending.pop_front() {
            self.started = true;
            block
        } else {
            self.started = false;
            [0.; SAMPLES]
        }
    }
}
struct Output {
    queue: Arc<Mutex<Jitter>>,
    block: Block,
    index: usize,
}
impl Iterator for Output {
    type Item = f32;
    fn next(&mut self) -> Option<f32> {
        if self.index >= SAMPLES {
            self.block = self
                .queue
                .try_lock()
                .map(|mut q| q.take())
                .unwrap_or([0.; SAMPLES]);
            self.index = 0;
        }
        let v = self.block[self.index];
        self.index += 1;
        Some(v)
    }
}
impl rodio::Source for Output {
    fn current_frame_len(&self) -> Option<usize> {
        None
    }
    fn channels(&self) -> u16 {
        1
    }
    fn sample_rate(&self) -> u32 {
        RATE
    }
    fn total_duration(&self) -> Option<Duration> {
        None
    }
}
struct Talker {
    sink: rodio::Sink,
    decoder: Decoder,
    queue: Arc<Mutex<Jitter>>,
    last: Instant,
}
fn playback(
    rx: mpsc::Receiver<Audio>,
    active: &AtomicBool,
    levels: &Levels,
    device: Choice,
) -> Result<(), String> {
    let (_stream, handle) = if let Some(choice) = device {
        rodio::OutputStream::try_from_device(&device_named(false, &choice)?)
    } else {
        rodio::OutputStream::try_default()
    }
    .map_err(|e| e.to_string())?;
    let mut talkers: HashMap<u64, Talker> = HashMap::new();
    let mut updated = Instant::now();
    while active.load(Ordering::Acquire) {
        let item = rx.recv_timeout(Duration::from_millis(80));
        if !active.load(Ordering::Acquire) {
            break;
        }
        if updated.elapsed() >= Duration::from_millis(35) {
            for (&who, t) in &talkers {
                t.sink.set_volume(levels.output(who));
            }
            updated = Instant::now();
        }
        talkers.retain(|_, t| t.last.elapsed() < Duration::from_secs(2));
        let (id, data, when) = match item {
            Ok(x) => x,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(_) => break,
        };
        if when.elapsed() > Duration::from_millis(160) {
            continue;
        }
        if !talkers.contains_key(&id) {
            if talkers.len() > MAX_MEMBERS {
                continue;
            }
            let sink = rodio::Sink::try_new(&handle).map_err(|e| e.to_string())?;
            let decoder = Decoder::new(RATE, Channels::Mono).map_err(|e| e.to_string())?;
            let queue = Arc::new(Mutex::new(Jitter::default()));
            sink.set_volume(levels.output(id));
            sink.append(Output {
                queue: queue.clone(),
                block: [0.; SAMPLES],
                index: SAMPLES,
            });
            talkers.insert(
                id,
                Talker {
                    sink,
                    decoder,
                    queue,
                    last: when,
                },
            );
        }
        if let Some(t) = talkers.get_mut(&id) {
            let mut b = [0.; SAMPLES];
            if matches!(t.decoder.decode_float(&data, &mut b, false), Ok(SAMPLES)) {
                levels.mark_speech(id, &b, when);
                t.last = when;
                if let Ok(mut q) = t.queue.lock() {
                    q.push(b);
                }
            }
        }
    }
    Ok(())
}

// A rational clock carries fractional positions between callbacks, including
// at 44.1 kHz. Normalized windowed sinc suppresses foldover on downsampling.
const TAPS: usize = 32;
const PHASES: usize = 128;
struct Sampler {
    phase: u64,
    input: u32,
    coeff: Vec<[f32; TAPS]>,
    history: [f32; TAPS],
    at: usize,
    buf: Block,
    used: usize,
}
impl Sampler {
    fn new(input: u32) -> Self {
        let cutoff = (RATE as f64 / input as f64).min(1.) * 0.90;
        let coeff = (0..PHASES)
            .map(|phase| {
                let mut row = [0.; TAPS];
                let mut sum = 0.;
                for (i, c) in row.iter_mut().enumerate() {
                    let x = i as f64 - (TAPS / 2 - 1) as f64 - phase as f64 / PHASES as f64;
                    let t = std::f64::consts::PI * x;
                    let sinc = if x.abs() < 1e-9 {
                        cutoff
                    } else {
                        (t * cutoff).sin() / t
                    };
                    *c = (sinc * (0.5 + 0.5 * (2. * t / TAPS as f64).cos())) as f32;
                    sum += *c;
                }
                for c in &mut row {
                    *c /= sum;
                }
                row
            })
            .collect();
        Self {
            phase: 0,
            input,
            coeff,
            history: [0.; TAPS],
            at: 0,
            buf: [0.; SAMPLES],
            used: 0,
        }
    }
    fn feed(&mut self, x: f32, tx: &mpsc::SyncSender<Block>) {
        self.at = (self.at + TAPS - 1) % TAPS;
        self.history[self.at] = if x.is_finite() { x.clamp(-1., 1.) } else { 0. };
        self.phase += u64::from(RATE);
        while self.phase >= u64::from(self.input) {
            self.phase -= u64::from(self.input);
            let row = &self.coeff[(self.phase * PHASES as u64 / u64::from(RATE)) as usize];
            self.buf[self.used] = row
                .iter()
                .enumerate()
                .map(|(i, c)| c * self.history[(self.at + i) % TAPS])
                .sum::<f32>()
                .clamp(-1., 1.);
            self.used += 1;
            if self.used == SAMPLES {
                let _ = tx.try_send(self.buf);
                self.used = 0;
            }
        }
    }
}

// Permit short bursts after Wi-Fi jitter instead of discarding every packet
// arriving less than one frame after its predecessor.
pub(super) struct Budget {
    at: Instant,
    credit: f32,
}
impl Default for Budget {
    fn default() -> Self {
        Self {
            at: Instant::now(),
            credit: 10.,
        }
    }
}
impl Budget {
    pub(super) fn allow(&mut self, now: Instant) -> bool {
        self.take(now, 55.)
    }
    pub(super) fn take(&mut self, now: Instant, rate: f32) -> bool {
        self.credit =
            (self.credit + now.saturating_duration_since(self.at).as_secs_f32() * rate).min(10.);
        self.at = now;
        if self.credit < 1. {
            false
        } else {
            self.credit -= 1.;
            true
        }
    }
}
fn open<T: cpal::SizedSample + Copy + 'static>(
    device: &cpal::Device,
    cfg: &cpal::StreamConfig,
    convert: fn(T) -> f32,
    tx: mpsc::SyncSender<Block>,
    failed: Arc<AtomicBool>,
) -> Result<cpal::Stream, String> {
    let rate = cfg.sample_rate.0;
    let channels = usize::from(cfg.channels);
    if !(8000..=384000).contains(&rate) || channels == 0 {
        return Err("Unsupported microphone rate".into());
    }
    let mut sampler = Sampler::new(rate);
    device
        .build_input_stream(
            cfg,
            move |input: &[T], _| {
                for frame in input.chunks_exact(channels) {
                    sampler.feed(
                        frame.iter().copied().map(convert).sum::<f32>() / channels as f32,
                        &tx,
                    );
                }
            },
            move |_| {
                failed.store(true, Ordering::Release);
            },
            None,
        )
        .map_err(|e| e.to_string())
}
fn record(
    device: Choice,
    active: &AtomicBool,
    running: &AtomicBool,
    levels: &Levels,
    send: impl Fn(String),
) -> Result<(), String> {
    let dev = if let Some(choice) = device {
        device_named(true, &choice)?
    } else {
        cpal::default_host()
            .default_input_device()
            .ok_or("No microphone / مفيش مايك")?
    };
    let conf = dev.default_input_config().map_err(|e| e.to_string())?;
    let (tx, rx) = mpsc::sync_channel(6);
    let mut enc = encoder().map_err(|e| e.to_string())?;
    let err = Arc::new(AtomicBool::new(false));
    let cfg = conf.config();
    let stream = match conf.sample_format() {
        cpal::SampleFormat::F32 => open(&dev, &cfg, |v: f32| v, tx, err.clone()),
        cpal::SampleFormat::F64 => open(&dev, &cfg, |v: f64| v as f32, tx, err.clone()),
        cpal::SampleFormat::I32 => {
            open(&dev, &cfg, |v: i32| v as f32 / 2147483648., tx, err.clone())
        }
        cpal::SampleFormat::U32 => open(
            &dev,
            &cfg,
            |v: u32| v as f32 / 2147483648. - 1.,
            tx,
            err.clone(),
        ),
        cpal::SampleFormat::I16 => open(&dev, &cfg, |v: i16| v as f32 / 32768., tx, err.clone()),
        cpal::SampleFormat::U16 => {
            open(&dev, &cfg, |v: u16| v as f32 / 32768. - 1., tx, err.clone())
        }
        _ => Err("Unsupported microphone format".into()),
    }?;
    if !active.load(Ordering::Acquire) || !running.load(Ordering::Acquire) {
        return Ok(());
    }
    let mut filter = cleanup::Cleanup::default();
    stream.play().map_err(|e| e.to_string())?;
    while active.load(Ordering::Acquire) && running.load(Ordering::Acquire) {
        if err.load(Ordering::Acquire) {
            return Err("Microphone disconnected".into());
        }
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(mut data) if active.load(Ordering::Acquire) && running.load(Ordering::Acquire) => {
                if levels.denoise.load(Ordering::Relaxed) {
                    filter.process(&mut data);
                } else {
                    filter = cleanup::Cleanup::default();
                }
                levels.sample(&data);
                let mut buf = [0; MAX_BYTES];
                let size = enc
                    .encode_float(&data, &mut buf)
                    .map_err(|e| e.to_string())?;
                if size > 1 && active.load(Ordering::Acquire) && running.load(Ordering::Acquire) {
                    send(B64.encode(&buf[..size]));
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            _ => {}
        }
    }
    Ok(())
}

type DeviceKey = (String, usize);
type Choice = Option<DeviceKey>;
fn named(input: bool) -> Result<Vec<(DeviceKey, cpal::Device)>, String> {
    let host = cpal::default_host();
    let mut counts = HashMap::new();
    let devices: Vec<_> = if input {
        host.input_devices()
            .map_err(|e| e.to_string())?
            .take(96)
            .collect()
    } else {
        host.output_devices()
            .map_err(|e| e.to_string())?
            .take(96)
            .collect()
    };
    Ok(devices
        .into_iter()
        .filter_map(|d| {
            let name = d.name().ok()?;
            let count = counts.entry(name.clone()).or_insert(0);
            *count += 1;
            Some(((name, *count), d))
        })
        .collect())
}
fn device_named(input: bool, key: &(String, usize)) -> Result<cpal::Device, String> {
    named(input)?
        .into_iter()
        .find_map(|(name, d)| (name == *key).then_some(d))
        .ok_or_else(|| "Device unavailable / الجهاز مش متصل".to_string())
}
#[derive(Default)]
pub(super) struct Devices {
    input: Mutex<Choice>,
    output: Mutex<Choice>,
    pub(super) speaker: Speaker,
    mic: Mutex<Arc<AtomicBool>>,
    levels: Levels,
    hear: Mutex<Arc<AtomicBool>>,
    pub(super) error: Mutex<Option<String>>,
}
impl Devices {
    pub(super) fn stop(&self) {
        self.mic.lock().unwrap().store(false, Ordering::Release);
        self.hear.lock().unwrap().store(false, Ordering::Release);
        self.speaker.stop();
    }
}
impl OnlineSession {
    pub(crate) fn mix_for(&self, id: u64) -> (u8, bool) {
        self.devices.levels.mix(id)
    }
    pub(crate) fn set_mix(&self, id: u64, gain: u8, mute: bool) {
        if let Ok(mut map) = self.devices.levels.individual.lock() {
            if map.len() <= MAX_MEMBERS || map.contains_key(&id) {
                map.insert(id, (gain.min(200), mute));
            }
        }
    }
    pub(crate) fn retain_mix(&self, users: &[Participant]) {
        if let Ok(mut map) = self.devices.levels.individual.lock() {
            map.retain(|id, _| users.iter().any(|m| m.id == *id));
        }
    }
    pub(crate) fn audio_choices(input: bool) -> Result<Vec<(String, usize)>, String> {
        named(input).map(|list| list.into_iter().map(|(key, _)| key).collect())
    }
    pub(crate) fn audio_choice(&self, input: bool) -> Choice {
        (if input {
            &self.devices.input
        } else {
            &self.devices.output
        })
        .lock()
        .unwrap()
        .clone()
    }
    pub(crate) fn choose_audio(&self, input: bool, choice: Choice) {
        if self.audio_choice(input) == choice {
            return;
        }
        let on = if input { self.mic() } else { self.hearing() };
        *(if input {
            &self.devices.input
        } else {
            &self.devices.output
        })
        .lock()
        .unwrap() = choice;
        if on {
            if input {
                self.set_mic(true)
            } else {
                self.set_hearing(true)
            }
        }
    }

    pub(crate) fn speaking(&self, id: u64) -> bool {
        if id == self.member_id() {
            self.mic_level() >= 3
        } else {
            self.hearing() && self.devices.levels.speaking(id, Instant::now())
        }
    }
    pub(crate) fn denoise(&self) -> bool {
        self.devices.levels.denoise.load(Ordering::Relaxed)
    }
    pub(crate) fn set_denoise(&self, enabled: bool) {
        self.devices.levels.denoise.store(enabled, Ordering::Relaxed);
    }
    pub(crate) fn mic_level(&self) -> u8 {
        if self.mic() {
            self.devices.levels.peak.load(Ordering::Relaxed)
        } else {
            0
        }
    }
    pub(crate) fn speaker_volume(&self) -> u8 {
        self.devices.levels.volume.load(Ordering::Relaxed)
    }
    pub(crate) fn set_speaker_volume(&self, value: u8) {
        self.devices
            .levels
            .volume
            .store(value.min(100), Ordering::Relaxed);
    }
    pub(crate) fn mic(&self) -> bool {
        self.devices.mic.lock().unwrap().load(Ordering::Acquire)
    }
    pub(crate) fn hearing(&self) -> bool {
        self.devices.hear.lock().unwrap().load(Ordering::Acquire)
    }
    pub(crate) fn set_mic(&self, on: bool) {
        let mut state = self.devices.mic.lock().unwrap();
        self.devices.levels.peak.store(0, Ordering::Relaxed);
        state.store(false, Ordering::Release);
        if !on || self.rules.muted.contains(&self.member_id()) || self.member_id() == u64::MAX {
            return;
        }
        let active = Arc::new(AtomicBool::new(true));
        *state = active.clone();
        let choice = self.devices.input.lock().unwrap().clone();
        let mesh = self.mesh.clone();
        let (host, tx, running, devices) = (
            self.host.clone(),
            self.outgoing.clone(),
            self.running.clone(),
            self.devices.clone(),
        );
        thread::spawn(move || {
            if let Err(err) = record(choice, &active, &running, &devices.levels, |body| {
                if let Some(h) = &host {
                    h.voice(0, body);
                } else if let Some(out) = &tx {
                    let data = mesh::Live::Voice(body.clone());
                    let sent = mesh.send(&data);
                    let _ = out.send(if sent.is_empty() {
                        Packet::Voice {
                            id: 0,
                            body,
                            queued: Instant::now(),
                        }
                    } else {
                        Packet::Sent(sent, data)
                    });
                }
            }) {
                if active.load(Ordering::Acquire) {
                    *devices.error.lock().unwrap() = Some(err);
                }
            }
            active.store(false, Ordering::Release);
        });
    }
    pub(crate) fn set_hearing(&self, on: bool) {
        let mut state = self.devices.hear.lock().unwrap();
        state.store(false, Ordering::Release);
        self.devices.speaker.stop();
        if let Ok(mut map) = self.devices.levels.talking.lock() {
            map.clear();
        }
        if !on {
            return;
        }
        let (tx, rx) = mpsc::sync_channel(24);
        *self.devices.speaker.0.lock().unwrap() = Some(tx);
        let active = Arc::new(AtomicBool::new(true));
        *state = active.clone();
        let devices = self.devices.clone();
        let choice = devices.output.lock().unwrap().clone();
        thread::spawn(move || {
            if let Err(err) = playback(rx, &active, &devices.levels, choice) {
                if active.load(Ordering::Acquire) {
                    *devices.error.lock().unwrap() = Some(err);
                }
            }
            active.store(false, Ordering::Release);
        });
    }
    pub(crate) fn audio_error(&self) -> Option<String> {
        self.devices.error.lock().unwrap().take()
    }
}

#[cfg(test)]
pub(super) fn test_receiver(session: &OnlineSession) -> mpsc::Receiver<Audio> {
    let (tx, rx) = mpsc::sync_channel(2);
    *session.devices.speaker.0.lock().unwrap() = Some(tx);
    rx
}
#[cfg(test)]
pub(super) fn test_voice() -> String {
    let pcm: Block = std::array::from_fn(|i| (i as f32 * 0.12).sin() * 0.25);
    B64.encode(
        encoder()
            .unwrap()
            .encode_vec_float(&pcm, MAX_BYTES)
            .unwrap(),
    )
}
#[cfg(test)]
pub(super) fn test_bytes(body: &str) -> Vec<u8> {
    parse(body).unwrap()
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn speech_status_skips_silence_and_expires() {
        let levels = Levels::default();
        let now = Instant::now();
        levels.mark_speech(3, &[0.; SAMPLES], now);
        assert!(!levels.speaking(3, now));
        levels.mark_speech(3, &[0.02; SAMPLES], now);
        assert!(levels.speaking(3, now));
        assert!(!levels.speaking(4, now));
        assert!(!levels.speaking(3, now + Duration::from_millis(420)));
    }
    #[test]
    fn volume_is_local_and_meter_recovers_from_loud_peaks() {
        let first = Levels::default();
        let second = Levels::default();
        first.volume.store(0, Ordering::Relaxed);
        assert_eq!(first.gain(), 0.);
        assert_eq!(second.gain(), 0.85);
        first.sample(&[0.125; SAMPLES]);
        assert_eq!(first.peak.load(Ordering::Relaxed), 13);
        first.sample(&[-1.5; SAMPLES]);
        assert_eq!(first.peak.load(Ordering::Relaxed), 100);
        for _ in 0..20 {
            first.sample(&[0.; SAMPLES]);
        }
        assert_eq!(first.peak.load(Ordering::Relaxed), 0);
        assert_eq!(second.peak.load(Ordering::Relaxed), 0);
    }
    #[test]
    fn opus_roundtrip_keeps_one_second_and_pitch_at_device_rates() {
        use rodio::Source;
        for input in [8000u32, 16000, 24000, 44100, 48000, 96000] {
            let (tx, rx) = mpsc::sync_channel(60);
            let mut capture = Sampler::new(input);
            for n in 0..input {
                capture.feed(
                    0.55 * (std::f32::consts::TAU * 440. * n as f32 / input as f32).sin(),
                    &tx,
                );
            }
            let packets = rx.try_iter().collect::<Vec<_>>();
            assert_eq!(packets.len(), 50);
            let mut enc = encoder().unwrap();
            let mut dec = Decoder::new(RATE, Channels::Mono).unwrap();
            let mut decoded = Vec::new();
            let mut size = 0;
            for packet in packets {
                let bytes = enc.encode_vec_float(&packet, MAX_BYTES).unwrap();
                size += bytes.len();
                let raw = parse(&B64.encode(bytes)).unwrap();
                let mut frame = [0.; SAMPLES];
                assert_eq!(dec.decode_float(&raw, &mut frame, false).unwrap(), SAMPLES);
                decoded.extend_from_slice(&frame);
            }
            let source = Output {
                queue: Default::default(),
                block: [0.; SAMPLES],
                index: SAMPLES,
            };
            assert_eq!(decoded.len(), source.sample_rate() as usize);
            let count = decoded[4800..]
                .windows(2)
                .filter(|pair| pair[0] < 0. && pair[1] >= 0.)
                .count();
            let hz = count as f32 / 0.8;
            eprintln!(
                "Capture {input} Hz: decoded {} samples, measured {hz:.2} Hz, {size} bytes",
                decoded.len()
            );
            assert!((hz - 440.).abs() <= 4.0);
            assert!(size < 10000);
        }
    }
    #[test]
    fn stereo_output_preserves_pitch_at_the_device_clock() {
        for rate in [44100u32, 48000, 96000] {
            let queue = Arc::new(Mutex::new(Jitter::default()));
            let source = Output {
                queue: queue.clone(),
                block: [0.; SAMPLES],
                index: SAMPLES,
            };
            let mut enc = encoder().unwrap();
            let mut decoder = Decoder::new(RATE, Channels::Mono).unwrap();
            let enqueue = |n: usize, enc: &mut Encoder, decoder: &mut Decoder| {
                let input: Block = std::array::from_fn(|i| {
                    0.5 * (std::f32::consts::TAU * 440. * (n * SAMPLES + i) as f32 / RATE as f32)
                        .sin()
                });
                let packet = enc.encode_vec_float(&input, MAX_BYTES).unwrap();
                let mut b = [0.; SAMPLES];
                decoder.decode_float(&packet, &mut b, false).unwrap();
                queue.lock().unwrap().push(b);
            };
            for i in 0..4 {
                enqueue(i, &mut enc, &mut decoder);
            }
            let mut out = rodio::source::UniformSourceIterator::<_, f32>::new(source, 2, rate);
            let mut wave = Vec::new();
            for n in 4..54 {
                enqueue(n, &mut enc, &mut decoder);
                for _ in 0..rate / 50 {
                    let left = out.next().unwrap();
                    assert_eq!(out.next(), Some(left));
                    wave.push(left);
                }
            }
            assert_eq!(wave.len(), rate as usize);
            let hz = wave[rate as usize / 5..]
                .windows(2)
                .filter(|p| p[0] < 0. && p[1] >= 0.)
                .count() as f32
                / 0.8;
            eprintln!("Stereo output {rate} Hz: measured {hz:.2} Hz");
            assert!((hz - 440.).abs() <= 4.);
        }
    }
    #[test]
    fn continuous_playout_prefills_then_drains_and_bounds_jitter() {
        let mut out = Output {
            queue: Default::default(),
            block: [0.; SAMPLES],
            index: SAMPLES,
        };
        let queue = out.queue.clone();
        for i in 1..=2 {
            queue.lock().unwrap().push([i as f32; SAMPLES]);
        }
        assert!(out.by_ref().take(SAMPLES).all(|v| v == 0.));
        queue.lock().unwrap().push([3.; SAMPLES]);
        for i in 1..=3 {
            assert!(out.by_ref().take(SAMPLES).all(|v| v == i as f32));
        }
        assert_eq!(out.next(), Some(0.));
        let mut short = Jitter::default();
        short.push([0.2; SAMPLES]);
        assert!((0..4).any(|_| short.take()[0] == 0.2));
        for _ in 0..200 {
            queue.lock().unwrap().push([1.; SAMPLES]);
        }
        assert_eq!(queue.lock().unwrap().pending.len(), 8);
        let start = Instant::now();
        let mut budget = Budget::default();
        assert!((0..6).all(|_| budget.allow(start)));
        assert!((0..10).any(|_| !budget.allow(start)));
        assert!(budget.allow(start + Duration::from_millis(20)));
        assert!(!valid("bad"));
        assert!(!valid(&"A".repeat(640)));
    }
}

#[cfg(test)]
#[test]
fn member_gain_and_local_mute_are_independent() {
    let first = Levels::default();
    let other = Levels::default();
    first.individual.lock().unwrap().insert(12, (180, false));
    assert!((first.output(12) - 1.53).abs() < 0.001);
    assert_eq!(first.output(99), 0.85);
    first.individual.lock().unwrap().insert(12, (180, true));
    assert_eq!(first.output(12), 0.);
    assert_eq!(other.output(12), 0.85);
    assert_eq!(first.mix(12).0, 180);
}
