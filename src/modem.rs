//! Streaming baseband modems for the lab packet format
//!
//! 2-FSK keeps the transmit phase continuous and detects tones from filtered
//! phase differences between adjacent samples
//! OOK uses symbol energy since the phase of a carrier does not encode the bit
//! Both modes use a known preamble to acquire timing and set their thresholds
//!
//! The lab CSS waveform uses 128-sample symbols at 125 kS/s
//! Opposite chirp slopes separate timing error from carrier offset
//! Periodic pilots give the detector a fresh reference for the dechirped FFT
//! A low-pass decimator converts 500 kS/s radio IQ to the CSS baseband rate
//!
//! Feed consecutive IQ blocks at the baseband rate for the selected mode
//! Signal any missing samples before pushing the next block so acquisition
//! can start again with a fresh window
//! The receiver emits fragments that pass the frame CRC and keeps traces
//! for inspection

use crate::packet::{self, FRAME, Fragment};
use num_complex::Complex32;
use rustfft::{Fft, FftPlanner};
use std::{f32::consts::TAU, sync::Arc};

const SPS: usize = 32;
const DEV: f32 = 12_500.;
const M: usize = 128;
const CSS_RATE: u32 = 125_000;
pub const RADIO_RATE: u32 = 500_000;
const TRAIN: [u8; 12] = [
    0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0xd3, 0x91, 0x67, 0xb2,
];
const BITS: usize = TRAIN.len() * 8;
const CSS_TRAIN: usize = 11;
const CSS_SYNC: [usize; 2] = [19, 53];
const CSS_SYMBOLS: usize = (8 * FRAME).div_ceil(7);
const CSS_PILOT_SPACING: usize = 12;
const CSS_BODY: usize = CSS_TRAIN + CSS_SYMBOLS + CSS_SYMBOLS.div_ceil(CSS_PILOT_SPACING);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Fsk,
    Css,
    Ook,
}

impl Mode {
    pub fn name(self) -> &'static str {
        match self {
            Self::Fsk => "2-FSK",
            Self::Css => "CSS · SF7/BW125",
            Self::Ook => "OOK",
        }
    }

    pub fn rate(self) -> u32 {
        if self == Self::Css {
            CSS_RATE
        } else {
            RADIO_RATE
        }
    }

    pub fn burst_samples(self, rate: u32) -> usize {
        if self == Self::Css {
            (CSS_BODY + 2) * M * (rate / CSS_RATE) as usize
        } else {
            (BITS + FRAME * 8 + 16) * SPS
        }
    }
}

fn bit(bytes: &[u8], index: usize) -> u8 {
    (bytes[index / 8] >> (7 - index % 8)) & 1
}

fn chirp(index: usize, symbol: usize, oversample: usize, down: bool) -> Complex32 {
    let n = ((index + symbol * oversample) % (M * oversample)) as f32 / oversample as f32;
    let s = symbol as f32;
    let phase = |x: f32| (TAU / 2.) * x * (x / M as f32 - 1.);
    Complex32::from_polar(1., (phase(n) - phase(s)) * if down { -1. } else { 1. })
}

pub fn modulate(mode: Mode, frame: &[u8; FRAME], rate: u32) -> Vec<Complex32> {
    let mut output = Vec::with_capacity(mode.burst_samples(rate));
    if mode == Mode::Css {
        let factor = (rate / CSS_RATE) as usize;
        output.resize(M * factor, Complex32::default());
        let data = (0..CSS_SYMBOLS).map(|symbol| {
            (0..7).fold(0, |value, offset| {
                let i = symbol * 7 + offset;
                (value << 1)
                    | if i < FRAME * 8 {
                        bit(frame, i) as usize
                    } else {
                        0
                    }
            })
        });
        let mut append = |symbol, down| {
            output.extend((0..M * factor).map(|n| chirp(n, symbol, factor, down)));
        };
        for (index, symbol) in [0; 9].into_iter().chain(CSS_SYNC).enumerate() {
            append(symbol, (6..9).contains(&index));
        }
        for (i, symbol) in data.enumerate() {
            if i % CSS_PILOT_SPACING == 0 {
                append(0, false);
            }
            append(symbol, false);
        }
    } else {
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
    }
    output.resize(mode.burst_samples(rate), Complex32::default());
    output
}

#[derive(Default, Clone)]
pub struct Diagnostics {
    pub cfo: Option<f32>,
    pub iq: Vec<Complex32>,
    pub frequency: Vec<f32>,
    pub period: usize,
    pub dechirped: Vec<Complex32>,
    pub bins: Vec<f32>,
    pub symbols: Vec<usize>,
    pub peak: Option<usize>,
}

struct CssFft {
    plan: Arc<dyn Fft<f32>>,
    reference: [Complex32; M],
    bins: [Complex32; M],
}

impl CssFft {
    fn new() -> Self {
        Self {
            plan: FftPlanner::new().plan_fft_forward(M),
            reference: std::array::from_fn(|i| chirp(i, 0, 1, false)),
            bins: [Complex32::default(); M],
        }
    }

    fn dechirp(&self, n: usize, sample: Complex32, down: bool, cfo_bins: f32) -> Complex32 {
        let reference = if down {
            self.reference[n]
        } else {
            self.reference[n].conj()
        };
        sample * reference * Complex32::from_polar(1., -TAU * n as f32 * cfo_bins / M as f32)
    }

    fn peak(&mut self, iq: &[Complex32], down: bool, cfo_bins: f32) -> (usize, f32) {
        for (n, &sample) in iq[..M].iter().enumerate() {
            self.bins[n] = self.dechirp(n, sample, down, cfo_bins);
        }
        self.plan.process(&mut self.bins);
        let mut index = 0;
        let mut max = 0.;
        let mut sum = 0.;
        for (i, bin) in self.bins.iter().enumerate() {
            let power = bin.norm_sqr();
            sum += power;
            if power > max {
                max = power;
                index = i;
            }
        }
        (index, max / sum.max(f32::MIN_POSITIVE))
    }

    fn bin_quality(&mut self, iq: &[Complex32], down: bool, cfo: f32, bin: usize) -> f32 {
        self.peak(iq, down, cfo);
        let sum: f32 = self.bins.iter().map(Complex32::norm_sqr).sum();
        self.bins[bin].norm_sqr() / sum.max(f32::MIN_POSITIVE)
    }

    fn acquire(&mut self, iq: &[Complex32], scan: usize) -> Option<(usize, f32)> {
        let up = scan + M;
        let down = scan + 7 * M;
        let (u, up_quality) = self.peak(&iq[up..], false, 0.);
        let first = self.bins[u];
        if up_quality < 0.28 {
            return None;
        }
        let (_, quality) = self.peak(&iq[up + M..], false, 0.);
        if quality < 0.28 {
            return None;
        }
        let fraction = (self.bins[u] * first.conj()).arg() / TAU;
        let (d, quality) = self.peak(&iq[down..], true, fraction);
        if quality < 0.32 {
            return None;
        }

        // The upchirp and downchirp peaks give CFO ± timing shift in bins, modulo M
        // The sync symbols distinguish the two timing solutions M/2 bins apart
        let wrap = |value: f32| (value + M as f32 / 2.).rem_euclid(M as f32) - M as f32 / 2.;
        let shift = (wrap(u as f32 - fraction - d as f32) / 2.).round() as isize;
        let mut best = None;
        let mut best_score = 0.;
        for ambiguity in [-64, 0, 64] {
            for adjustment in -2..=2 {
                let shift = shift + ambiguity + adjustment;
                let Some(start) = scan.checked_add_signed(-shift) else {
                    continue;
                };
                if start + CSS_BODY * M > iq.len() {
                    continue;
                }
                let cfo = wrap(u as f32 - shift as f32 + fraction);
                if cfo.abs() > 0.32 * M as f32 {
                    continue;
                }
                let q1 = self.bin_quality(&iq[start + 9 * M..], false, cfo, CSS_SYNC[0]);
                if q1 < 0.28 {
                    continue;
                }
                let q2 = self.bin_quality(&iq[start + 10 * M..], false, cfo, CSS_SYNC[1]);
                if q2 < 0.28 {
                    continue;
                }
                let down = self.bin_quality(&iq[start + 7 * M..], true, cfo, 0);
                let score = q1 + q2 + down;
                if down > 0.28 && score > best_score {
                    best_score = score;
                    best = Some((start, cfo));
                }
            }
        }
        best
    }
}

pub struct Receiver {
    mode: Mode,
    compensate: bool,
    iq: Vec<Complex32>,
    sums: Vec<f64>,
    previous: Complex32,
    fsk_filter: [Complex32; 7],
    scan: usize,
    css: CssFft,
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
            css: CssFft::new(),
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
        if self.mode != Mode::Css {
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
        }
        let (body, stride, margin) = if self.mode == Mode::Css {
            (CSS_BODY * M, M / 4, M)
        } else {
            ((BITS + 8 * FRAME) * SPS, SPS / 4, SPS)
        };
        let mut packets = Vec::new();
        while self.scan + body + margin <= self.iq.len() {
            let mut frame = [0; FRAME];
            let start = if self.mode == Mode::Css {
                self.decode_css(&mut frame)
            } else {
                self.decode_bits(&mut frame)
            };
            match start {
                Some(start) => {
                    if let Some(fragment) = packet::parse(&frame) {
                        packets.push(fragment);
                        self.crc_ok += 1;
                        self.scan = (start + body).max(self.scan + stride);
                    } else {
                        self.crc_bad += 1;
                        let preamble = if self.mode == Mode::Css {
                            CSS_TRAIN * M
                        } else {
                            BITS * SPS
                        };
                        self.scan = (start + preamble).max(self.scan + stride);
                    }
                }
                None => self.scan += stride,
            }
        }
        let consumed = self.scan.saturating_sub(margin).min(self.iq.len());
        if consumed >= 4096 {
            self.iq.drain(..consumed);
            if self.mode != Mode::Css {
                self.sums.drain(..consumed);
                let base = self.sums[0];
                for sum in &mut self.sums {
                    *sum -= base;
                }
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
            ..Default::default()
        };
        Some(start)
    }

    fn decode_css(&mut self, frame: &mut [u8; FRAME]) -> Option<usize> {
        let (start, estimate) = self.css.acquire(&self.iq, self.scan)?;
        let cfo = if self.compensate { estimate } else { 0. };
        let mut diagnostics = Diagnostics {
            cfo: Some(estimate * CSS_RATE as f32 / M as f32),
            period: M,
            ..Default::default()
        };
        let mut pilot = [(0, Complex32::default()); 5];
        let mut index = start + CSS_TRAIN * M;
        for i in 0..CSS_SYMBOLS {
            if i % CSS_PILOT_SPACING == 0 {
                if self.compensate {
                    let (peak, _) = self.css.peak(&self.iq[index..], false, cfo);
                    pilot = std::array::from_fn(|j| {
                        let bin = (peak + M + j - 2) % M;
                        (bin, self.css.bins[bin])
                    });
                }
                index += M;
            }
            let iq = &self.iq[index..index + M];
            index += M;
            let (peak, _) = self.css.peak(iq, false, cfo);
            let symbol = if self.compensate {
                // Symbol shift s moves pilot bin k to (k + s) mod M and adds phase 2πks/M
                // Take the correlation magnitude to ignore a common phase offset
                let mut best = (0., peak);
                for (offset, _) in pilot {
                    let candidate = (peak + M - offset) % M;
                    let score: Complex32 = pilot
                        .iter()
                        .map(|&(k, reference)| {
                            let phase = -TAU * ((k * candidate) % M) as f32 / M as f32;
                            self.css.bins[(k + candidate) % M]
                                * reference.conj()
                                * Complex32::from_polar(1., phase)
                        })
                        .sum();
                    if score.norm_sqr() > best.0 {
                        best = (score.norm_sqr(), candidate);
                    }
                }
                best.1
            } else {
                peak
            };
            if i == 0 {
                diagnostics.iq = iq.to_vec();
                diagnostics.dechirped = iq
                    .iter()
                    .enumerate()
                    .map(|(n, &sample)| self.css.dechirp(n, sample, false, cfo))
                    .collect();
                diagnostics.bins = self
                    .css
                    .bins
                    .iter()
                    .map(|bin| 20. * (bin.norm() / M as f32).max(1e-8).log10())
                    .collect();
                diagnostics.peak = Some(peak);
            }
            diagnostics.symbols.push(symbol);
            for j in 0..7 {
                let k = i * 7 + j;
                if k < FRAME * 8 {
                    frame[k / 8] |= (((symbol >> (6 - j)) & 1) as u8) << (7 - k % 8);
                }
            }
        }
        self.diagnostics = diagnostics;
        Some(start)
    }
}

pub struct CssDecimator {
    taps: [f32; 41],
    delay: [Complex32; 41],
    index: usize,
    phase: usize,
}

impl Default for CssDecimator {
    fn default() -> Self {
        Self::new()
    }
}

impl CssDecimator {
    pub fn new() -> Self {
        // The wider passband keeps the chirp sweep at up to ±30 kHz CFO
        // Downsampling to 125 kHz wraps the band edges into the CSS band
        let cutoff = 104_000. / RADIO_RATE as f32;
        let mut taps = std::array::from_fn(|i| {
            let n = i as f32 - 20.;
            let sinc = if n == 0. {
                2. * cutoff
            } else {
                (TAU * cutoff * n).sin() / (TAU / 2. * n)
            };
            sinc * (0.54 - 0.46 * (TAU * i as f32 / 40.).cos())
        });
        let sum: f32 = taps.iter().sum();
        for tap in &mut taps {
            *tap /= sum;
        }
        Self {
            taps,
            delay: [Complex32::default(); 41],
            index: 0,
            phase: 0,
        }
    }

    pub fn push(&mut self, input: &[Complex32], output: &mut Vec<Complex32>) {
        output.clear();
        for &sample in input {
            self.delay[self.index] = sample;
            self.index = (self.index + 1) % self.delay.len();
            if self.phase == 0 {
                let sum = self.delay[self.index..]
                    .iter()
                    .chain(&self.delay[..self.index])
                    .zip(self.taps)
                    .map(|(&sample, tap)| sample * tap)
                    .sum();
                output.push(sum);
            }
            self.phase = (self.phase + 1) % 4;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_sf7_symbols() {
        let mut fft = CssFft::new();
        for symbol in 0..M {
            let iq: [_; M] = std::array::from_fn(|n| chirp(n, symbol, 1, false));
            let (value, quality) = fft.peak(&iq, false, 0.);
            assert_eq!(symbol, value);
            assert!(quality > 0.999);
        }
    }
}
