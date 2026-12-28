//! A streaming high-pass filter followed by a soft downward expander.
//! Operates in the encoder thread after resampling, with no added frames.
use super::{Block, RATE, SAMPLES};

pub(super) struct Cleanup {
    b: f32,
    a1: f32,
    a2: f32,
    z1: f32,
    z2: f32,
    floor: f32,
    gain: f32,
    hold: u8,
}

impl Default for Cleanup {
    fn default() -> Self {
        // Second-order Butterworth at 78 Hz. Derive coefficients from the
        // codec clock, not the capture device's nominal sample rate.
        let k = (std::f32::consts::PI * 78. / RATE as f32).tan();
        let c = std::f32::consts::SQRT_2 * k;
        let b = 1. / (1. + c + k * k);
        Self {
            b,
            a1: 2. * (k * k - 1.) * b,
            a2: (1. - c + k * k) * b,
            z1: 0.,
            z2: 0.,
            floor: 0.003,
            gain: 1.,
            hold: 0,
        }
    }
}
impl Cleanup {
    pub(super) fn process(&mut self, block: &mut Block) {
        let mut power = 0.;
        for sample in block.iter_mut() {
            let x = if sample.is_finite() {
                sample.clamp(-1., 1.)
            } else {
                0.
            };
            let y = self.b * x + self.z1;
            self.z1 = -2. * self.b * x - self.a1 * y + self.z2;
            self.z2 = self.b * x - self.a2 * y;
            power += y * y;
            *sample = y;
        }
        let rms = (power / SAMPLES as f32).sqrt();
        // Do not let sustained speech raise the threshold. Leave 160 ms
        // for consonants and quiet word endings before reducing the gain.
        if rms > self.floor * 2.5 {
            self.hold = 8;
        } else if self.hold > 0 {
            self.hold -= 1;
        } else {
            let speed = if rms < self.floor { 0.18 } else { 0.025 };
            self.floor = (self.floor + (rms - self.floor) * speed).clamp(0.0015, 0.009);
        }
        let ratio = (rms / self.floor - 1.25).clamp(0., 1.);
        let target = if self.hold > 0 {
            1.
        } else {
            0.055 + 0.945 * ratio * ratio * (3. - 2. * ratio)
        };
        // Approach speech in about a millisecond. Decay over several
        // packets to avoid clicks at frame and DTX boundaries.
        let slope = if target > self.gain { 0.045 } else { 0.00065 };
        for sample in block {
            self.gain += (target - self.gain) * slope;
            *sample = (*sample * self.gain).clamp(-1., 1.);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn tone(frame: usize, hz: f32, level: f32) -> Block {
        std::array::from_fn(|i| {
            level * (std::f32::consts::TAU * hz * (frame * SAMPLES + i) as f32 / RATE as f32).sin()
        })
    }
    fn rms(b: &Block) -> f32 {
        (b.iter().map(|v| v * v).sum::<f32>() / SAMPLES as f32).sqrt()
    }
    #[test]
    fn steady_noise_falls_and_speech_recovers_in_one_frame() {
        let mut filter = Cleanup::default();
        for i in 0..60 {
            let mut b = tone(i, 810., 0.004);
            let before = rms(&b);
            filter.process(&mut b);
            if i > 45 {
                assert!(rms(&b) < before * 0.09);
            }
        }
        let mut speech = tone(60, 260., 0.12);
        let before = rms(&speech);
        filter.process(&mut speech);
        assert!(rms(&speech) > before * 0.88);
        for i in 61..67 {
            let mut end = tone(i, 350., 0.003);
            filter.process(&mut end);
            assert!(rms(&end) > 0.0017);
        }
    }
    #[test]
    fn speech_is_not_absorbed_and_rumble_is_attenuated() {
        for hz in [30., 200., 440., 3000.] {
            let mut f = Cleanup::default();
            for i in 0..220 {
                let mut b = tone(i, hz, 0.1);
                let before = rms(&b);
                f.process(&mut b);
                if i > 10 {
                    let ratio = rms(&b) / before;
                    if hz < 78. {
                        assert!(ratio < 0.22);
                    } else {
                        assert!((0.94..1.06).contains(&ratio));
                    }
                }
            }
            let mut bad = [f32::NAN; SAMPLES];
            f.process(&mut bad);
            assert!(bad.iter().all(|v| v.is_finite() && v.abs() <= 1.));
        }
    }
}
