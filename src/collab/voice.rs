//! Opt-in voice. The input callback only feeds a bounded queue. Neither
//! microphone nor speakers are opened automatically when a room is entered.
use super::*;
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

const RATE: u32 = 12000;
const SAMPLES: usize = 480; // 40 ms mono. Log companding keeps each block at 480 bytes.
const SIZE: usize = 640;
pub(super) fn valid(body: &str) -> bool {
    body.len() == SIZE
        && body
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'+' || c == b'/')
}
fn pack(x: f32) -> u8 {
    let a = x.clamp(-1., 1.);
    ((a.signum() * (255. * a.abs()).ln_1p() / 256f32.ln()) * 127.).round() as i8 as u8
}
fn unpack(b: u8) -> f32 {
    let x = (b as i8 as f32 / 127.).clamp(-1., 1.);
    x.signum() * (256f32.powf(x.abs()) - 1.) / 255.
}

type Audio = (u64, [u8; SAMPLES], Instant);
#[derive(Clone, Default)]
pub(super) struct Speaker(Arc<Mutex<Option<mpsc::SyncSender<Audio>>>>);
impl Speaker {
    pub(super) fn play(&self, id: u64, body: &str) {
        if !valid(body) {
            return;
        }
        if let Some(tx) = self.0.lock().unwrap().as_ref() {
            let mut buf = [0; SAMPLES];
            if B64.decode_slice(body, &mut buf) == Ok(SAMPLES) {
                let _ = tx.try_send((id, buf, Instant::now()));
            }
        }
    }
    pub(super) fn stop(&self) {
        self.0.lock().unwrap().take();
    }
}

fn playback(rx: mpsc::Receiver<Audio>, active: &AtomicBool) -> Result<(), String> {
    let (_stream, handle) = rodio::OutputStream::try_default().map_err(|e| e.to_string())?;
    let mut sinks: HashMap<u64, rodio::Sink> = HashMap::new();
    while active.load(Ordering::Acquire) {
        let Ok((id, data, time)) = rx.recv() else {
            break;
        };
        if time.elapsed() > Duration::from_millis(180) {
            continue;
        }
        if !sinks.contains_key(&id) {
            sinks.retain(|_, s| !s.empty());
            if sinks.len() > MAX_MEMBERS {
                continue;
            }
            let sink = rodio::Sink::try_new(&handle).map_err(|e| e.to_string())?;
            sink.set_volume(0.75);
            sinks.insert(id, sink);
        }
        let sink = &sinks[&id];
        if sink.len() < 3 {
            sink.append(rodio::buffer::SamplesBuffer::new(
                1,
                RATE,
                data.into_iter().map(unpack).collect::<Vec<_>>(),
            ));
        }
    }
    Ok(())
}

#[derive(Default)]
struct Sampler {
    phase: u32,
    sum: f32,
    count: u32,
    buf: Vec<u8>,
    peak: f32,
    hang: u8,
}
impl Sampler {
    fn feed(&mut self, x: f32, rate: u32, tx: &mpsc::SyncSender<Vec<u8>>) {
        self.sum += x;
        self.count += 1;
        self.phase += RATE;
        if self.phase < rate {
            return;
        }
        self.phase -= rate;
        let value = self.sum / self.count as f32;
        self.sum = 0.;
        self.count = 0;
        self.peak = self.peak.max(value.abs());
        self.buf.push(pack(value));
        if self.buf.len() == SAMPLES {
            if self.peak > 0.006 {
                self.hang = 6;
            }
            if self.hang > 0 {
                self.hang -= 1;
                let _ = tx.try_send(self.buf.clone());
            }
            self.buf.clear();
            self.peak = 0.;
        }
    }
}
fn open<T: cpal::SizedSample + Copy + 'static>(
    device: &cpal::Device,
    cfg: &cpal::StreamConfig,
    convert: fn(T) -> f32,
    tx: mpsc::SyncSender<Vec<u8>>,
    failed: Arc<AtomicBool>,
) -> Result<cpal::Stream, String> {
    let mut sampler = Sampler::default();
    let rate = cfg.sample_rate.0;
    let channels = usize::from(cfg.channels);
    if !(RATE..=384000).contains(&rate) || channels == 0 {
        return Err("Unsupported microphone rate".into());
    }
    device
        .build_input_stream(
            cfg,
            move |input: &[T], _| {
                for frame in input.chunks_exact(channels) {
                    sampler.feed(
                        frame.iter().copied().map(convert).sum::<f32>() / channels as f32,
                        rate,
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
fn record(active: &AtomicBool, running: &AtomicBool, send: impl Fn(String)) -> Result<(), String> {
    let dev = cpal::default_host()
        .default_input_device()
        .ok_or("No microphone / مفيش مايك")?;
    let conf = dev.default_input_config().map_err(|e| e.to_string())?;
    let (tx, rx) = mpsc::sync_channel(3);
    let err = Arc::new(AtomicBool::new(false));
    let cfg = conf.config();
    let stream = match conf.sample_format() {
        cpal::SampleFormat::F32 => open(&dev, &cfg, |v: f32| v, tx, err.clone()),
        cpal::SampleFormat::I16 => open(&dev, &cfg, |v: i16| v as f32 / 32768., tx, err.clone()),
        cpal::SampleFormat::U16 => {
            open(&dev, &cfg, |v: u16| v as f32 / 32768. - 1., tx, err.clone())
        }
        _ => Err("Unsupported microphone format".into()),
    }?;
    if !active.load(Ordering::Acquire) || !running.load(Ordering::Acquire) {
        return Ok(());
    }
    stream.play().map_err(|e| e.to_string())?;
    while active.load(Ordering::Acquire) && running.load(Ordering::Acquire) {
        if err.load(Ordering::Acquire) {
            return Err("Microphone disconnected".into());
        }
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(data) if active.load(Ordering::Acquire) && running.load(Ordering::Acquire) => {
                send(B64.encode(data))
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            _ => {}
        }
    }
    Ok(())
}

#[derive(Default)]
pub(super) struct Devices {
    pub(super) speaker: Speaker,
    mic: Mutex<Arc<AtomicBool>>,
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
    pub(crate) fn mic(&self) -> bool {
        self.devices.mic.lock().unwrap().load(Ordering::Acquire)
    }
    pub(crate) fn hearing(&self) -> bool {
        self.devices.hear.lock().unwrap().load(Ordering::Acquire)
    }
    pub(crate) fn set_mic(&self, on: bool) {
        let mut state = self.devices.mic.lock().unwrap();
        state.store(false, Ordering::Release);
        if !on || self.rules.muted.contains(&self.member_id()) || self.member_id() == u64::MAX {
            return;
        }
        let active = Arc::new(AtomicBool::new(true));
        *state = active.clone();
        let (host, tx, running, devices) = (
            self.host.clone(),
            self.outgoing.clone(),
            self.running.clone(),
            self.devices.clone(),
        );
        thread::spawn(move || {
            if let Err(err) = record(&active, &running, |body| {
                if let Some(h) = &host {
                    h.voice(0, body);
                } else if let Some(out) = &tx {
                    let _ = out.send(Packet::Voice {
                        id: 0,
                        body,
                        queued: Instant::now(),
                    });
                }
            }) {
                *devices.error.lock().unwrap() = Some(err);
            }
            active.store(false, Ordering::Release);
        });
    }
    pub(crate) fn set_hearing(&self, on: bool) {
        let mut state = self.devices.hear.lock().unwrap();
        state.store(false, Ordering::Release);
        self.devices.speaker.stop();
        if !on {
            return;
        }
        let (tx, rx) = mpsc::sync_channel(24);
        *self.devices.speaker.0.lock().unwrap() = Some(tx);
        let active = Arc::new(AtomicBool::new(true));
        *state = active.clone();
        let devices = self.devices.clone();
        thread::spawn(move || {
            if let Err(err) = playback(rx, &active) {
                *devices.error.lock().unwrap() = Some(err);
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
mod tests {
    use super::*;
    #[test]
    fn voice_resamples_checks_bounds_drops_silence_and_never_queues_unbounded_audio() {
        let mut sampler = Sampler::default();
        let (tx, rx) = mpsc::sync_channel(2);
        for _ in 0..48000 {
            sampler.feed(0., 48000, &tx);
        }
        assert!(rx.try_recv().is_err());
        for i in 0..44100 {
            sampler.feed((i as f32 * 0.02).sin(), 44100, &tx);
        }
        assert_eq!(rx.try_iter().count(), 2);
        let speaker = Speaker::default();
        let (out, play) = mpsc::sync_channel(1);
        *speaker.0.lock().unwrap() = Some(out);
        speaker.play(1, "bad");
        assert!(play.try_recv().is_err());
        let body = B64.encode([pack(0.35); SAMPLES]);
        speaker.play(7, &body);
        speaker.play(9, &body);
        let (id, buf, _) = play.try_recv().unwrap();
        assert_eq!(id, 7);
        assert!((unpack(buf[0]) - 0.35).abs() < 0.01);
        assert!(play.try_recv().is_err());
        speaker.stop();
    }
}
