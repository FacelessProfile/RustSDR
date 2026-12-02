use crate::packet::{self, FRAME, Fragment};
use num_complex::Complex32;
use std::f32::consts::TAU;

const SPS: usize = 32;
const DEV: f32 = 12_500.;
pub const RADIO_RATE: u32 = 500_000;
const TRAIN: [u8; 12] = [
    0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0xd3, 0x91, 0x67, 0xb2,
];
const BITS: usize = TRAIN.len() * 8;
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Fsk,
    Ook,
}

impl Mode {
    pub fn name(self) -> &'static str {
        match self {
            Self::Fsk => "2-FSK",
            Self::Ook => "OOK",
        }
    }

    pub fn rate(self) -> u32 {
        RADIO_RATE
    }

    pub fn burst_samples(self) -> usize {
        (BITS + FRAME * 8 + 16) * SPS
    }
}

fn bit(bytes: &[u8], index: usize) -> u8 {
    (bytes[index / 8] >> (7 - index % 8)) & 1
}

pub fn modulate(mode: Mode, frame: &[u8; FRAME]) -> Vec<Complex32> {
    let rate = mode.rate();
    let mut output = Vec::with_capacity(mode.burst_samples());
    output.resize(8 * SPS, Complex32::default());
    let mut phase = 0.0_f32;
    for data in [TRAIN.as_slice(), frame] {
        for index in 0..data.len() * 8 {
            let high = bit(data, index) == 1;
            let frequency = if mode == Mode::Ook {
                0.
            } else if high {
                DEV
            } else {
                -DEV
            };
            let amplitude = f32::from(mode != Mode::Ook || high);
            for _ in 0..SPS {
                phase = (phase + TAU * frequency / rate as f32).rem_euclid(TAU);
                output.push(Complex32::from_polar(amplitude, phase));
            }
        }
    }
    output.resize(mode.burst_samples(), Complex32::default());
    output
}

#[derive(Default, Clone)]
pub struct Diagnostics {
    pub cfo: Option<f32>,
    pub iq: Vec<Complex32>,
    pub frequency: Vec<f32>,
    pub period: usize,
}

pub struct Receiver {
    mode: Mode,
    compensate: bool,
    iq: Vec<Complex32>,
    sums: Vec<f64>,
    previous: Complex32,
    fsk_filter: [Complex32; 7],
    scan: usize,
    pub diagnostics: Diagnostics,
    pub crc_ok: usize,
    pub crc_bad: usize,
}

impl Receiver {
    pub fn new(mode: Mode, compensate: bool) -> Self {
        Self {
            mode,
            compensate,
            iq: Vec::new(),
            sums: vec![0.],
            previous: Complex32::default(),
            fsk_filter: [Complex32::default(); 7],
            scan: 0,
            diagnostics: Diagnostics::default(),
            crc_ok: 0,
            crc_bad: 0,
        }
    }

    pub fn discontinuity(&mut self) {
        self.iq.clear();
        self.sums.truncate(1);
        self.sums[0] = 0.;
        self.previous = Complex32::default();
        self.fsk_filter.fill(Complex32::default());
        self.scan = 0;
    }

    pub fn push(&mut self, samples: &[Complex32]) -> Vec<Fragment> {
        self.iq.extend_from_slice(samples);
        let mut sum = *self.sums.last().unwrap();
        for &sample in samples {
            let value = if self.mode == Mode::Ook {
                sample.norm_sqr()
            } else {
                // The 7-tap binomial filter smooths IQ before phase differencing
                // Preamble timing is measured after the filter's 3-sample delay
                self.fsk_filter.rotate_left(1);
                self.fsk_filter[6] = sample;
                let filtered = self
                    .fsk_filter
                    .iter()
                    .zip([1., 6., 15., 20., 15., 6., 1.])
                    .map(|(&sample, weight)| sample * weight)
                    .sum::<Complex32>()
                    / 64.;
                let difference = (filtered * self.previous.conj()).arg();
                self.previous = filtered;
                difference * RADIO_RATE as f32 / TAU
            };
            sum += f64::from(value);
            self.sums.push(sum);
        }
        let (body, stride, margin) = ((BITS + 8 * FRAME) * SPS, SPS / 4, SPS);
        let mut packets = Vec::new();
        while self.scan + body + margin <= self.iq.len() {
            let mut frame = [0; FRAME];
            let start = self.decode_bits(&mut frame);
            match start {
                Some(start) => {
                    if let Some(fragment) = packet::parse(&frame) {
                        packets.push(fragment);
                        self.crc_ok += 1;
                        self.scan = (start + body).max(self.scan + stride);
                    } else {
                        self.crc_bad += 1;
                        self.scan = (start + BITS * SPS).max(self.scan + stride);
                    }
                }
                None => self.scan += stride,
            }
        }
        let consumed = self.scan.saturating_sub(margin).min(self.iq.len());
        if consumed >= 4096 {
            self.iq.drain(..consumed);
            self.sums.drain(..consumed);
            let base = self.sums[0];
            for sum in &mut self.sums {
                *sum -= base;
            }
            self.scan -= consumed;
        }
        packets
    }

    fn level(&self, start: usize, count: usize) -> f32 {
        ((self.sums[start + count] - self.sums[start]) / count as f64) as f32
    }

    fn training(&self, start: usize, inset: usize) -> (f32, f32, f32) {
        let mut sums = [0.; 2];
        let mut counts = [0.; 2];
        let mut square = 0.;
        for i in 0..BITS {
            let value = self.level(start + i * SPS + inset, SPS - 2 * inset);
            let group = bit(&TRAIN, i) as usize;
            sums[group] += value;
            counts[group] += 1.;
            square += value * value;
        }
        let low = sums[0] / counts[0];
        let high = sums[1] / counts[1];
        let between = low * sums[0] + high * sums[1];
        let mean = sums.iter().sum::<f32>();
        let signal = between - mean * mean / BITS as f32;
        let score = if high > low {
            signal / (signal + (square - between).max(0.)).max(f32::MIN_POSITIVE)
        } else {
            0.
        };
        (score, low, high)
    }

    fn decode_bits(&mut self, frame: &mut [u8; FRAME]) -> Option<usize> {
        let (quality, _, _) = self.training(self.scan, 8);
        if quality < 0.68 {
            return None;
        }
        let mut best = (0., 0., 0.);
        let mut start = self.scan;
        for candidate in self.scan.saturating_sub(SPS / 2)..=self.scan + SPS / 2 {
            let training = self.training(candidate, 0);
            if training.0 > best.0 {
                start = candidate;
                best = training;
            }
        }
        let (_, low, high) = best;
        if self.mode == Mode::Fsk && !(DEV..3. * DEV).contains(&(high - low)) {
            return None;
        }
        let center = (low + high) / 2.;
        let cutoff = if self.mode == Mode::Fsk && !self.compensate {
            0.
        } else {
            center
        };
        for i in 0..FRAME * 8 {
            let level = self.level(start + (BITS + i) * SPS + 7, SPS - 14);
            frame[i / 8] |= u8::from(level > cutoff) << (7 - i % 8);
        }
        let iq = self.iq[start..start + 32 * SPS].to_vec();
        let cfo = if self.mode == Mode::Fsk {
            center
        } else {
            let mut sum = Complex32::default();
            for i in (0..BITS).filter(|&i| bit(&TRAIN, i) == 1) {
                let base = start + i * SPS;
                for n in base + 7..base + SPS - 7 {
                    sum += self.iq[n] * self.iq[n - 1].conj();
                }
            }
            sum.arg() * RADIO_RATE as f32 / TAU
        };
        self.diagnostics = Diagnostics {
            cfo: Some(cfo),
            frequency: iq
                .windows(2)
                .map(|w| (w[1] * w[0].conj()).arg() * RADIO_RATE as f32 / TAU)
                .collect(),
            iq,
            period: SPS,
        };
        Some(start)
    }
}
