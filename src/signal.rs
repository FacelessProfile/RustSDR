//! Seeded IQ channel simulation and capture file I/O
//!
//! The channel applies delay, gain, oscillator offset and complex Gaussian noise
//! SNR is referenced to the amplitude of an active symbol so idle intervals
//! do not change the noise level
//! Linear interpolation models sampling clock error and the simulator carries
//! fractional position, carrier phase and random state between bursts
//!
//! RSDRIQ01 stores sample rate and center frequency in hertz followed by
//! interleaved little-endian float32 I and Q samples
//! Captures keep the original sampling rate so replay can use the same receive
//! path and frequency scale as the original source
//! The reader checks the header and rejects incomplete or non-finite samples

use num_complex::Complex32;
use rand::{Rng, SeedableRng, rngs::StdRng};
use rand_distr::StandardNormal;
use std::{
    f32::consts::TAU,
    fs::File,
    io::{self, Read, Write},
    path::Path,
};

#[derive(Clone, Copy)]
pub struct Channel {
    pub snr: f32,
    pub cfo: f32,
    pub sro: f32,
    pub phase: f32,
    pub random_phase: bool,
    pub amplitude: f32,
    pub delay: usize,
    pub seed: u64,
    pub compensate: bool,
}

impl Default for Channel {
    fn default() -> Self {
        Self {
            snr: 19.,
            cfo: 12_500.,
            sro: 80.,
            phase: 0.,
            random_phase: true,
            amplitude: 0.65,
            delay: 137,
            seed: 42,
            compensate: true,
        }
    }
}

pub struct Simulation {
    settings: Channel,
    rng: StdRng,
    sigma: f32,
    phase: f32,
    phase_step: f32,
    step: f64,
    position: f64,
}

impl Simulation {
    pub fn new(settings: Channel, rate: u32) -> Self {
        let mut rng = StdRng::seed_from_u64(settings.seed);
        let phase = if settings.random_phase {
            rng.random_range(0.0..TAU)
        } else {
            settings.phase
        };
        Self {
            settings,
            rng,
            phase,
            sigma: settings.amplitude * 10_f32.powf(-settings.snr / 20.) / 2_f32.sqrt(),
            phase_step: TAU * settings.cfo / rate as f32,
            step: 1. / (1. + f64::from(settings.sro) * 1e-6),
            position: -(settings.delay as f64),
        }
    }

    pub fn apply(&mut self, input: &[Complex32]) -> Vec<Complex32> {
        let mut output = Vec::new();
        // Carry the fractional sample position and carrier phase from burst to burst
        while self.position < input.len() as f64 {
            let index = self.position.floor() as isize;
            let at = |i| {
                usize::try_from(i)
                    .ok()
                    .and_then(|i| input.get(i))
                    .copied()
                    .unwrap_or_default()
            };
            let fraction = (self.position - index as f64) as f32;
            let sample = at(index) * (1. - fraction) + at(index + 1) * fraction;
            let noise = Complex32::new(
                self.rng.sample(StandardNormal),
                self.rng.sample(StandardNormal),
            );
            output.push(
                sample * Complex32::from_polar(self.settings.amplitude, self.phase)
                    + noise * self.sigma,
            );
            self.position += self.step;
            self.phase = (self.phase + self.phase_step).rem_euclid(TAU);
        }
        self.position -= input.len() as f64;
        output
    }
}

pub struct IqFile {
    file: File,
    pub rate: u32,
    pub center: f64,
}

impl IqFile {
    pub fn create(path: &Path, rate: u32, center: f64) -> io::Result<Self> {
        let mut file = File::create(path)?;
        file.write_all(b"RSDRIQ01")?;
        file.write_all(&rate.to_le_bytes())?;
        file.write_all(&center.to_le_bytes())?;
        Ok(Self { file, rate, center })
    }

    pub fn open(path: &Path) -> io::Result<Self> {
        let mut file = File::open(path)?;
        let mut header = [0; 20];
        file.read_exact(&mut header)?;
        let rate = u32::from_le_bytes(header[8..12].try_into().unwrap());
        let center = f64::from_le_bytes(header[12..20].try_into().unwrap());
        if &header[..8] != b"RSDRIQ01"
            || rate == 0
            || !center.is_finite()
            || !(file.metadata()?.len() - 20).is_multiple_of(8)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Invalid RSDRIQ01 IQ file",
            ));
        }
        Ok(Self { file, rate, center })
    }

    pub fn write(&mut self, samples: &[Complex32]) -> io::Result<()> {
        let mut bytes = Vec::with_capacity(samples.len() * 8);
        for sample in samples {
            bytes.extend_from_slice(&sample.re.to_le_bytes());
            bytes.extend_from_slice(&sample.im.to_le_bytes());
        }
        self.file.write_all(&bytes)
    }

    pub fn read(&mut self, samples: &mut Vec<Complex32>) -> io::Result<()> {
        let mut bytes = [0; 8 * 4096];
        let mut len = 0;
        while len < bytes.len() {
            let count = self.file.read(&mut bytes[len..])?;
            if count == 0 {
                break;
            }
            len += count;
        }
        samples.clear();
        for sample in bytes[..len].chunks(8) {
            if sample.len() != 8 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "Truncated IQ sample",
                ));
            }
            let re = f32::from_le_bytes(sample[..4].try_into().unwrap());
            let im = f32::from_le_bytes(sample[4..].try_into().unwrap());
            if !re.is_finite() || !im.is_finite() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Non-finite IQ sample",
                ));
            }
            samples.push(Complex32::new(re, im));
        }
        Ok(())
    }
}
