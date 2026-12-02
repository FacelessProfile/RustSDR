use num_complex::Complex32;
use rand::{Rng, SeedableRng, rngs::StdRng};
use rand_distr::StandardNormal;
use std::f32::consts::TAU;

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
