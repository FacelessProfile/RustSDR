//! Background jobs and the common receive pipeline
//!
//! File dialogs, payload I/O and radio or simulation work run on a worker
//! thread so the desktop event loop stays responsive
//! Simulation, capture replay and the radio backend all feed IQ blocks
//! to the same pipeline for recording, spectral analysis and packet recovery
//!
//! Capture files and Hann-window spectrum rows use the input sample rate
//! Only the demodulator branch decimates oversampled CSS
//! A radio gap clears sample-based state while keeping assembled fragments
//! from earlier valid frames available for later repeats
//!
//! The event queue can skip intermediate traces and transmit progress updates
//! when the UI falls behind
//! Completed messages and job results use the normal blocking event path

use eframe::egui;
use num_complex::Complex32;
use rust_sdr_lab::{
    modem::{self, Diagnostics, Mode, Receiver},
    packet::{self, Assembly, Message},
    signal::{Channel, IqFile, Simulation},
};
use rustfft::{Fft, FftPlanner};
use std::{
    collections::VecDeque,
    io::Cursor,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::SyncSender,
    },
    time::{Duration, Instant},
};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Clone)]
pub struct Radio {
    pub device: String,
    pub center: f64,
    pub bandwidth: f64,
    pub gain: f64,
}

pub enum Job {
    Simulate(Message, Channel, u8, Option<PathBuf>),
    Playback(PathBuf),
    Discover,
    Receive(Radio, Option<PathBuf>),
    Transmit(Radio, Message, u8),
    OpenFile,
    ChooseIq(bool),
    Save(Message),
    ExportFsk(Message),
}

pub struct DisplayMessage {
    pub data: Message,
    pub image: Option<egui::ColorImage>,
}

impl DisplayMessage {
    fn new(data: Message) -> Self {
        let image = (|| {
            let mut reader = image::ImageReader::new(Cursor::new(&data.bytes))
                .with_guessed_format()
                .ok()?;
            let mut limits = image::Limits::default();
            limits.max_image_width = Some(4096);
            limits.max_image_height = Some(4096);
            limits.max_alloc = Some(32 * 1024 * 1024);
            reader.limits(limits);
            let preview = reader.decode().ok()?.thumbnail(600, 400).into_rgba8();
            Some(egui::ColorImage::from_rgba_unmultiplied(
                [preview.width() as usize, preview.height() as usize],
                preview.as_raw(),
            ))
        })();
        Self { data, image }
    }
}

pub const FFT_SIZE: usize = 256;
pub const WATERFALL_HOP: usize = 1024;

pub struct Trace {
    pub iq: Vec<Complex32>,
    pub rate: u32,
    pub center: f64,
    pub spectrum: Vec<f32>,
    pub waterfall: VecDeque<Vec<f32>>,
    pub diagnostics: Diagnostics,
    pub css_baseband: bool,
}

#[derive(Default, Clone, Copy)]
pub struct Counts {
    pub crc_ok: usize,
    pub crc_bad: usize,
    pub duplicates: usize,
    pub bad_messages: usize,
    pub parts: (usize, usize),
    pub gaps: usize,
}

pub enum Event {
    Trace(Box<Trace>, Counts),
    Received(DisplayMessage),
    Input(DisplayMessage, String),
    Path(PathBuf, bool),
    #[cfg(feature = "hardware")]
    Devices(Vec<String>),
    Progress(usize, usize),
    Done(String),
}

pub struct Worker {
    pub stop: Arc<AtomicBool>,
    pub events: SyncSender<Event>,
    pub mode: Mode,
}

impl Worker {
    pub fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    pub fn run(&self, job: Job) {
        let status = match self.execute(job) {
            Ok(_) if self.stopped() => "Stopped".into(),
            Ok(text) => text,
            Err(error) => format!("Error: {error}"),
        };
        let _ = self.events.send(Event::Done(status));
    }

    fn execute(&self, job: Job) -> Result<String> {
        use std::{fs::File, io::Read};
        match job {
            Job::OpenFile => {
                if let Some(path) = rfd::FileDialog::new().pick_file() {
                    let mut bytes = Vec::new();
                    File::open(&path)?
                        .take((packet::MAX_MESSAGE + 1) as u64)
                        .read_to_end(&mut bytes)?;
                    if !(1..=packet::MAX_MESSAGE).contains(&bytes.len()) {
                        return Err("File must contain 1–262144 bytes".into());
                    }
                    let data = DisplayMessage::new(Message {
                        kind: packet::Kind::File,
                        bytes,
                    });
                    self.events.send(Event::Input(
                        data,
                        path.file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .into(),
                    ))?;
                    return Ok("File loaded".into());
                }
            }
            Job::ChooseIq(record) => {
                let dialog = rfd::FileDialog::new().add_filter("Rust SDR IQ", &["cf32"]);
                let path = if record {
                    dialog.set_file_name("capture.cf32").save_file()
                } else {
                    dialog.pick_file()
                };
                if let Some(path) = path {
                    self.events.send(Event::Path(path, record))?;
                    return Ok("IQ path selected".into());
                }
            }
            Job::Save(message) => {
                let name = match image::guess_format(&message.bytes) {
                    Ok(image::ImageFormat::Png) => "received.png",
                    Ok(image::ImageFormat::Jpeg) => "received.jpg",
                    _ if message.kind == packet::Kind::Text => "received.txt",
                    _ => "received.bin",
                };
                if let Some(path) = rfd::FileDialog::new().set_file_name(name).save_file() {
                    std::fs::write(path, message.bytes)?;
                    return Ok("Message saved".into());
                }
            }
            Job::ExportFsk(message) => {
                let frames = packet::frames(&message, rand::random())?;
                if let Some(path) = rfd::FileDialog::new()
                    .set_file_name("sx1278-frames.txt")
                    .save_file()
                {
                    use std::io::{BufWriter, Write};
                    let mut file = BufWriter::new(File::create(path)?);
                    for frame in frames {
                        write!(file, "TX ")?;
                        for byte in frame {
                            write!(file, "{byte:02x}")?;
                        }
                        writeln!(file)?;
                    }
                    file.flush()?;
                    return Ok("SX1278 FSK commands saved".into());
                }
            }
            Job::Discover => return self.discover(),
            Job::Receive(radio, record) => return self.receive(radio, record),
            Job::Transmit(radio, message, repeats) => {
                return self.transmit(radio, message, repeats);
            }
            Job::Playback(path) => {
                let mut file = IqFile::open(&path)?;
                let mut pipeline = Pipeline::new(self, file.rate, file.center, true, None)?;
                let mut chunk = Vec::new();
                while !self.stopped() {
                    file.read(&mut chunk)?;
                    if chunk.is_empty() {
                        break;
                    }
                    pipeline.push(&chunk)?;
                }
                pipeline.finish()?;
                return Ok("Reached end of IQ file".into());
            }
            Job::Simulate(message, channel, repeats, record) => {
                let frames = packet::frames(&message, channel.seed as u32)?;
                let rate = self.mode.rate();
                let mut pipeline = Pipeline::new(self, rate, 433.92e6, channel.compensate, record)?;
                let mut simulation = Simulation::new(channel, rate);
                let mut sent = 0;
                let mut random = rand::rngs::StdRng::seed_from_u64(channel.seed ^ 0x4abc_3811);
                use rand::{Rng, SeedableRng};
                for _ in 0..repeats {
                    for frame in &frames {
                        if self.stopped() {
                            break;
                        }
                        let burst = modem::modulate(self.mode, frame, rate);
                        let samples = simulation.apply(&burst);
                        let mut rest = samples.as_slice();
                        while !rest.is_empty() && !self.stopped() {
                            let (chunk, tail) =
                                rest.split_at(random.random_range(100..4097).min(rest.len()));
                            pipeline.push(chunk)?;
                            rest = tail;
                        }
                        if rest.is_empty() {
                            sent += 1;
                            let _ = self.events.try_send(Event::Progress(
                                sent,
                                frames.len() * usize::from(repeats),
                            ));
                        }
                    }
                }
                self.events
                    .send(Event::Progress(sent, frames.len() * usize::from(repeats)))?;
                pipeline.finish()?;
                let outcome = match pipeline.matches(&message) {
                    Some(true) => "received bytes match",
                    Some(false) => "received message differs",
                    None => "no complete message",
                };
                let errors = sent.saturating_sub(pipeline.receiver.crc_ok);
                let per = 100. * errors as f64 / sent.max(1) as f64;
                return Ok(format!(
                    "Simulation complete · {outcome} · PER {per:.1}% ({errors}/{sent})"
                ));
            }
        }
        Ok("Dialog closed".into())
    }

    #[cfg(not(feature = "hardware"))]
    fn discover(&self) -> Result<String> {
        Err(missing_hardware())
    }
    #[cfg(not(feature = "hardware"))]
    fn receive(&self, radio: Radio, record: Option<PathBuf>) -> Result<String> {
        let _ = (
            radio.device,
            radio.center,
            radio.bandwidth,
            radio.gain,
            record,
        );
        Err(missing_hardware())
    }
    #[cfg(not(feature = "hardware"))]
    fn transmit(&self, _: Radio, _: Message, _: u8) -> Result<String> {
        Err(missing_hardware())
    }
}

#[cfg(not(feature = "hardware"))]
fn missing_hardware() -> Box<dyn std::error::Error> {
    "This build has no SoapySDR backend. Start with cargo run --features hardware.".into()
}

pub struct Pipeline<'a> {
    worker: &'a Worker,
    receiver: Receiver,
    assembly: Assembly,
    record: Option<IqFile>,
    decimator: Option<modem::CssDecimator>,
    rate: u32,
    center: f64,
    last_update: Option<Instant>,
    fft: Arc<dyn Fft<f32>>,
    window: Vec<Complex32>,
    recent: Vec<Complex32>,
    waterfall: VecDeque<Vec<f32>>,
    downsampled: Vec<Complex32>,
    last_received: Option<Message>,
    pub gaps: usize,
}

impl<'a> Pipeline<'a> {
    pub fn new(
        worker: &'a Worker,
        rate: u32,
        center: f64,
        compensate: bool,
        record: Option<PathBuf>,
    ) -> Result<Self> {
        let decimator = if worker.mode == Mode::Css && rate == modem::RADIO_RATE {
            Some(modem::CssDecimator::new())
        } else if rate == worker.mode.rate() {
            None
        } else {
            return Err(format!(
                "Unsupported sample rate {rate} Hz for {}",
                worker.mode.name()
            )
            .into());
        };
        let record = record
            .map(|path| IqFile::create(&path, rate, center))
            .transpose()?;
        Ok(Self {
            worker,
            rate,
            center,
            record,
            decimator,
            receiver: Receiver::new(worker.mode, compensate),
            assembly: Assembly::default(),
            fft: FftPlanner::new().plan_fft_forward(FFT_SIZE),
            last_update: None,
            window: Vec::with_capacity(WATERFALL_HOP),
            recent: Vec::new(),
            waterfall: VecDeque::new(),
            downsampled: Vec::new(),
            last_received: None,
            gaps: 0,
        })
    }

    pub fn push(&mut self, samples: &[Complex32]) -> Result<()> {
        if let Some(file) = &mut self.record {
            file.write(samples)?;
        }
        let mut rest = samples;
        while !rest.is_empty() {
            let count = (WATERFALL_HOP - self.window.len()).min(rest.len());
            let (block, tail) = rest.split_at(count);
            self.window.extend_from_slice(block);
            rest = tail;
            if self.window.len() == WATERFALL_HOP {
                let row = self.spectrum(&self.window[..FFT_SIZE]);
                self.waterfall.push_back(row);
                if self.waterfall.len() > 72 {
                    self.waterfall.pop_front();
                }
                std::mem::swap(&mut self.recent, &mut self.window);
                self.window.clear();
            }
        }
        let baseband = if let Some(filter) = &mut self.decimator {
            filter.push(samples, &mut self.downsampled);
            &self.downsampled
        } else {
            samples
        };
        for fragment in self.receiver.push(baseband) {
            if let Some(message) = self.assembly.push(fragment) {
                self.last_received = Some(message.clone());
                self.worker
                    .events
                    .send(Event::Received(DisplayMessage::new(message)))?;
            }
        }
        if self
            .last_update
            .is_none_or(|last| last.elapsed() >= Duration::from_millis(70))
        {
            self.last_update = Some(Instant::now());
            let _ = self.worker.events.try_send(self.trace());
        }
        Ok(())
    }

    #[cfg(feature = "hardware")]
    pub fn discontinuity(&mut self) {
        self.gaps += 1;
        self.receiver.discontinuity();
        self.window.clear();
        self.recent.clear();
        self.waterfall.clear();
        if self.decimator.is_some() {
            self.decimator = Some(modem::CssDecimator::new());
        }
    }

    fn spectrum(&self, samples: &[Complex32]) -> Vec<f32> {
        let mut data = [Complex32::default(); FFT_SIZE];
        for (i, &sample) in samples.iter().take(FFT_SIZE).enumerate() {
            let window = 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / FFT_SIZE as f32).cos();
            data[i] = sample * window;
        }
        self.fft.process(&mut data);
        (0..FFT_SIZE)
            .map(|i| {
                20. * (data[(i + FFT_SIZE / 2) % FFT_SIZE].norm() / (FFT_SIZE / 2) as f32)
                    .max(1e-8)
                    .log10()
            })
            .collect()
    }

    fn trace(&self) -> Event {
        let samples = if self.recent.is_empty() {
            &self.window
        } else {
            &self.recent
        };
        let energy = |slice: &[Complex32]| slice.iter().map(Complex32::norm_sqr).sum::<f32>();
        let fft_input = samples
            .chunks(FFT_SIZE)
            .max_by(|a, b| energy(a).total_cmp(&energy(b)))
            .unwrap_or_default();
        Event::Trace(
            Box::new(Trace {
                iq: samples.to_vec(),
                rate: self.rate,
                center: self.center,
                spectrum: self.spectrum(fft_input),
                waterfall: self.waterfall.clone(),
                diagnostics: self.receiver.diagnostics.clone(),
                css_baseband: self.decimator.is_some(),
            }),
            Counts {
                crc_ok: self.receiver.crc_ok,
                crc_bad: self.receiver.crc_bad,
                duplicates: self.assembly.duplicates,
                bad_messages: self.assembly.bad_messages,
                parts: self.assembly.progress,
                gaps: self.gaps,
            },
        )
    }

    pub fn finish(&mut self) -> Result<()> {
        self.worker.events.send(self.trace())?;
        Ok(())
    }

    fn matches(&self, expected: &Message) -> Option<bool> {
        self.last_received
            .as_ref()
            .map(|message| message.kind == expected.kind && message.bytes == expected.bytes)
    }
}
