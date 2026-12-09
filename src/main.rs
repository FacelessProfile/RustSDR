#[cfg(feature = "hardware")]
mod hardware;
mod work;

use eframe::egui::{self, Color32, RichText};
use egui_plot::{Legend, Line, Plot, VLine};
use num_complex::Complex32;
use rust_sdr_lab::{
    modem::{Mode, RADIO_RATE},
    packet::{Kind, Message},
    signal::Channel,
};
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver},
    },
    thread::{self, JoinHandle},
    time::Duration,
};
use work::{Counts, DisplayMessage, Event, FFT_SIZE, Job, Radio, Trace, WATERFALL_HOP, Worker};

fn main() -> eframe::Result {
    eframe::run_native(
        "Rust SDR Lab",
        eframe::NativeOptions {
            viewport: egui::ViewportBuilder::default()
                .with_inner_size([1120., 800.])
                .with_min_inner_size([670., 530.]),
            ..Default::default()
        },
        Box::new(|cc| {
            let mut visuals = egui::Visuals::dark();
            visuals.panel_fill = Color32::from_rgb(19, 25, 34);
            visuals.window_fill = Color32::from_rgb(24, 33, 45);
            visuals.selection.bg_fill = Color32::from_rgb(30, 94, 103);
            cc.egui_ctx.set_visuals(visuals);
            Ok(Box::new(Lab::new()))
        }),
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Transceiver,
    Analysis,
    Simulation,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Source {
    Simulation,
    IqFile,
    Hardware,
}

struct Running {
    events: Receiver<Event>,
    stop: Arc<AtomicBool>,
    thread: JoinHandle<()>,
    stoppable: bool,
}

struct Preview {
    data: Message,
    texture: Option<egui::TextureHandle>,
}

impl Preview {
    fn new(ctx: &egui::Context, message: DisplayMessage) -> Self {
        Self {
            data: message.data,
            texture: message
                .image
                .map(|image| ctx.load_texture("message preview", image, Default::default())),
        }
    }

    fn show(&self, ui: &mut egui::Ui) {
        if let Some(texture) = &self.texture {
            let size = texture.size_vec2();
            let scale = (ui.available_width() / size.x).min(255. / size.y).min(1.);
            ui.image((texture.id(), size * scale));
        } else if self.data.kind == Kind::Text {
            let mut text = String::from_utf8_lossy(&self.data.bytes).into_owned();
            ui.add(
                egui::TextEdit::multiline(&mut text)
                    .interactive(false)
                    .desired_rows(4)
                    .desired_width(f32::INFINITY),
            );
        }
        ui.small(format!("{} bytes", self.data.bytes.len()));
    }
}

struct Lab {
    tab: Tab,
    source: Source,
    mode: Mode,
    channel: Channel,
    repeats: u8,
    text: String,
    from_file: bool,
    input: Option<(Preview, String)>,
    received: Option<Preview>,
    iq_path: Option<PathBuf>,
    record: Option<PathBuf>,
    devices: Vec<String>,
    rx: usize,
    tx: usize,
    center_mhz: f64,
    bandwidth_khz: f64,
    rx_gain: f64,
    armed: bool,
    status: String,
    running: Option<Running>,
    trace: Option<Box<Trace>>,
    counts: Counts,
    progress: (usize, usize),
    waterfall_image: Option<egui::TextureHandle>,
    waterfall_dirty: bool,
}

impl Lab {
    fn new() -> Self {
        Self {
            tab: Tab::Transceiver,
            source: Source::Simulation,
            mode: Mode::Fsk,
            channel: Channel::default(),
            repeats: 2,
            text: "Привет из Rust SDR Lab!".into(),
            from_file: false,
            input: None,
            received: None,
            iq_path: None,
            record: None,
            devices: Vec::new(),
            rx: 0,
            tx: 0,
            center_mhz: 433.92,
            bandwidth_khz: 300.,
            rx_gain: 25.,
            armed: false,
            status: "Ready".into(),
            running: None,
            trace: None,
            counts: Counts::default(),
            progress: (0, 0),
            waterfall_image: None,
            waterfall_dirty: false,
        }
    }

    fn start(&mut self, job: Job, reset: bool) {
        if reset {
            self.trace = None;
            self.waterfall_image = None;
            self.received = None;
            self.counts = Counts::default();
            self.progress = (0, 0);
        }
        let stoppable = matches!(
            job,
            Job::Simulate(..) | Job::Playback(_) | Job::Receive(..) | Job::Transmit(..)
        );
        self.status = match &job {
            Job::Simulate(..) => "Running simulation",
            Job::Playback(_) => "Reading IQ file",
            Job::Receive(..) => "Receiving from PlutoSDR",
            Job::Transmit(..) => "Starting PlutoSDR TX",
            Job::Discover => "Searching for PlutoSDR",
            _ => "Waiting for file dialog",
        }
        .into();
        let (sender, events) = mpsc::sync_channel(16);
        let stop = Arc::new(AtomicBool::new(false));
        let worker = Worker {
            mode: self.mode,
            stop: Arc::clone(&stop),
            events: sender,
        };
        let thread = thread::spawn(move || worker.run(job));
        self.running = Some(Running {
            events,
            stop,
            thread,
            stoppable,
        });
    }

    fn poll(&mut self, ctx: &egui::Context) {
        let Some(running) = &self.running else { return };
        let mut finished = false;
        for _ in 0..32 {
            let event = match running.events.try_recv() {
                Ok(event) => event,
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    finished = true;
                    self.status = "Worker ended before reporting its result".into();
                    break;
                }
            };
            match event {
                Event::Trace(trace, counts) => {
                    self.waterfall_dirty = true;
                    self.trace = Some(trace);
                    self.counts = counts;
                }
                Event::Received(message) => self.received = Some(Preview::new(ctx, message)),
                Event::Input(message, name) => {
                    self.input = Some((Preview::new(ctx, message), name));
                    self.from_file = true;
                }
                Event::Path(path, true) => self.record = Some(path),
                Event::Path(path, false) => self.iq_path = Some(path),
                #[cfg(feature = "hardware")]
                Event::Devices(devices) => {
                    self.devices = devices;
                    self.rx = 0;
                    self.tx = 0;
                }
                Event::Progress(sent, total) => self.progress = (sent, total),
                Event::Done(status) => {
                    self.status = status;
                    finished = true;
                    break;
                }
            }
        }
        if finished {
            if let Some(Running { thread, .. }) = self.running.take() {
                let _ = thread.join();
            }
        } else {
            ctx.request_repaint_after(Duration::from_millis(32));
        }
    }

    fn send_message(&self) -> Option<Message> {
        if self.from_file {
            return self.input.as_ref().map(|(preview, _)| preview.data.clone());
        }
        (!self.text.is_empty()).then(|| Message {
            kind: Kind::Text,
            bytes: self.text.as_bytes().to_vec(),
        })
    }

    fn radio(&self, tx: bool) -> Radio {
        let index = if tx { self.tx } else { self.rx };
        Radio {
            device: self.devices.get(index).cloned().unwrap_or_default(),
            center: self.center_mhz * 1e6,
            bandwidth: self.bandwidth_khz * 1000.,
            gain: self.rx_gain,
        }
    }

    fn transport(&mut self, ui: &mut egui::Ui) {
        let idle = self.running.is_none();
        ui.add_enabled_ui(idle, |ui| {
            let previous = (self.source, self.mode, self.repeats);
            ui.horizontal_wrapped(|ui| {
                egui::ComboBox::from_id_salt("source")
                    .selected_text(match self.source {
                        Source::Simulation => "Simulation",
                        Source::IqFile => "IQ File",
                        Source::Hardware => "Hardware",
                    })
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.source, Source::Simulation, "Simulation");
                        ui.selectable_value(&mut self.source, Source::IqFile, "IQ File");
                        ui.selectable_value(&mut self.source, Source::Hardware, "Hardware");
                    });
                egui::ComboBox::from_id_salt("mode")
                    .selected_text(self.mode.name())
                    .show_ui(ui, |ui| {
                        for mode in [Mode::Fsk, Mode::Css, Mode::Ook] {
                            ui.selectable_value(&mut self.mode, mode, mode.name());
                        }
                    });
                if self.source != Source::IqFile {
                    ui.add(
                        egui::DragValue::new(&mut self.repeats)
                            .range(1..=3)
                            .suffix(" passes"),
                    );
                }
            });
            if previous != (self.source, self.mode, self.repeats) {
                self.armed = false;
            }
            if self.mode == Mode::Css {
                ui.small("Custom CSS packets · separate from LoRa PHY");
            }
            match self.source {
                Source::Simulation => self.capture_picker(ui),
                Source::IqFile => {
                    ui.horizontal_wrapped(|ui| {
                        if ui.button("Open IQ…").clicked() {
                            self.start(Job::ChooseIq(false), false);
                        }
                        if let Some(path) = &self.iq_path {
                            ui.label(path.display().to_string());
                        }
                    });
                }
                Source::Hardware => self.hardware_controls(ui),
            }
        });
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            let has_payload = if self.from_file {
                self.input.is_some()
            } else {
                !self.text.is_empty()
            };
            let can_send = self.source == Source::Simulation
                || (self.source == Source::Hardware && self.armed && !self.devices.is_empty());
            if ui
                .add_enabled(idle && has_payload && can_send, egui::Button::new("Send"))
                .clicked()
                && let Some(message) = self.send_message()
            {
                let job = if self.source == Source::Simulation {
                    Job::Simulate(message, self.channel, self.repeats, self.record.take())
                } else {
                    self.armed = false;
                    Job::Transmit(self.radio(true), message, self.repeats)
                };
                self.start(job, true);
            }
            let can_receive = match self.source {
                Source::Simulation => false,
                Source::IqFile => self.iq_path.is_some(),
                Source::Hardware => !self.devices.is_empty(),
            };
            if ui
                .add_enabled(idle && can_receive, egui::Button::new("Receive"))
                .clicked()
            {
                let job = if self.source == Source::IqFile {
                    Job::Playback(self.iq_path.clone().unwrap())
                } else {
                    Job::Receive(self.radio(false), self.record.take())
                };
                self.armed = false;
                self.start(job, true);
            }
            self.stop_button(ui);
            ui.label(&self.status);
        });
    }

    fn stop_button(&mut self, ui: &mut egui::Ui) {
        if let Some(running) = &self.running
            && ui
                .add_enabled(
                    running.stoppable && !running.stop.load(Ordering::Relaxed),
                    egui::Button::new("Stop"),
                )
                .clicked()
        {
            running.stop.store(true, Ordering::Relaxed);
            self.status = "Stopping…".into();
        }
    }

    fn capture_picker(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            if ui.button("Record next RX IQ…").clicked() {
                self.start(Job::ChooseIq(true), false);
            }
            if let Some(path) = &self.record {
                ui.label(path.display().to_string());
                if ui.button("Clear").clicked() {
                    self.record = None;
                }
            }
        });
    }

    fn hardware_controls(&mut self, ui: &mut egui::Ui) {
        if !cfg!(feature = "hardware") {
            ui.label("Enable the backend with cargo run --features hardware.");
            return;
        }
        ui.horizontal_wrapped(|ui| {
            if ui.button("Find PlutoSDR").clicked() {
                self.armed = false;
                self.start(Job::Discover, false);
            }
            if !self.devices.is_empty() {
                device_picker(ui, "RX", &self.devices, &mut self.rx);
                let old_tx = self.tx;
                device_picker(ui, "TX", &self.devices, &mut self.tx);
                if old_tx != self.tx {
                    self.armed = false;
                }
            }
        });
        ui.horizontal_wrapped(|ui| {
            let center = ui.add(
                egui::DragValue::new(&mut self.center_mhz)
                    .speed(0.01)
                    .prefix("Center ")
                    .suffix(" MHz"),
            );
            let bandwidth = ui.add(
                egui::DragValue::new(&mut self.bandwidth_khz)
                    .speed(5.)
                    .prefix("BW ")
                    .suffix(" kHz"),
            );
            if center.changed() || bandwidth.changed() {
                self.armed = false;
            }
            ui.add(
                egui::DragValue::new(&mut self.rx_gain)
                    .prefix("RX gain ")
                    .suffix(" dB"),
            );
            ui.small(format!(
                "{} kS/s · TX at driver minimum gain",
                RADIO_RATE / 1000
            ));
        });
        ui.checkbox(
            &mut self.armed,
            "Authorize one RF send at the displayed settings",
        );
        self.capture_picker(ui);
    }

    fn transceiver(&mut self, ui: &mut egui::Ui) {
        self.transport(ui);
        ui.add_space(8.);
        let (sent, total) = self.progress;
        if total > 0 {
            ui.add(
                egui::ProgressBar::new(sent as f32 / total as f32)
                    .text(format!("TX packets {sent}/{total}")),
            );
        }
        let (parts, total) = self.counts.parts;
        if total > 0 {
            ui.add(
                egui::ProgressBar::new(parts as f32 / total as f32)
                    .text(format!("RX parts {parts}/{total}")),
            );
        }
        if self.trace.is_some() {
            ui.small(format!(
                "Packet CRC {} valid / {} failed · {} duplicates · {} message CRC failures · {} RX gaps",
                self.counts.crc_ok, self.counts.crc_bad, self.counts.duplicates,
                self.counts.bad_messages, self.counts.gaps
            ));
        }
        ui.add_space(12.);
        ui.columns(2, |cols| {
            let [input, output] = cols else { return };
            input.heading("Send");
            input.add_enabled_ui(self.running.is_none(), |ui| {
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut self.from_file, false, "Text");
                    if ui.button("Open file…").clicked() {
                        self.start(Job::OpenFile, false);
                    }
                    if self.input.is_some() {
                        ui.selectable_value(&mut self.from_file, true, "File");
                    }
                });
                if !self.from_file {
                    ui.add(
                        egui::TextEdit::multiline(&mut self.text)
                            .desired_rows(6)
                            .desired_width(f32::INFINITY),
                    );
                    ui.small(format!("{} bytes", self.text.len()));
                }
            });
            if self.from_file
                && let Some((preview, name)) = &self.input
            {
                input.label(name);
                preview.show(input);
            }
            if self.mode == Mode::Fsk
                && input
                    .add_enabled(
                        self.running.is_none(),
                        egui::Button::new("Export SX1278 commands…"),
                    )
                    .clicked()
                && let Some(message) = self.send_message()
            {
                self.start(Job::ExportFsk(message), false);
            }
            output.heading("Received");
            if let Some(message) = &self.received {
                output.label(
                    RichText::new("Complete message · CRC verified").color(Color32::LIGHT_GREEN),
                );
                message.show(output);
                if output
                    .add_enabled(self.running.is_none(), egui::Button::new("Save as…"))
                    .clicked()
                {
                    self.start(Job::Save(message.data.clone()), false);
                }
            } else {
                output.label("No complete message");
            }
        });
    }

    fn simulation(&mut self, ui: &mut egui::Ui) {
        ui.add_enabled_ui(self.running.is_none(), |ui| {
            ui.horizontal_wrapped(|ui| {
                if ui.button("Reference channel").clicked() {
                    self.channel = Channel {
                        snr: 100.,
                        amplitude: 1.,
                        random_phase: false,
                        cfo: 0.,
                        sro: 0.,
                        delay: 0,
                        ..Channel::default()
                    };
                }
                if ui.button("Oscillator mismatch").clicked() {
                    self.channel = Channel::default();
                }
                if ui.button("Weak signal").clicked() {
                    self.channel = Channel {
                        snr: 6.,
                        cfo: -30_000.,
                        sro: -100.,
                        ..Channel::default()
                    };
                }
            });
            egui::Grid::new("channel")
                .num_columns(2)
                .spacing([18., 10.])
                .show(ui, |ui| {
                    ui.label("SNR (on-symbol reference)");
                    ui.add(egui::Slider::new(&mut self.channel.snr, -10. ..=100.).suffix(" dB"));
                    ui.end_row();
                    ui.label("Carrier frequency offset");
                    ui.add(
                        egui::Slider::new(&mut self.channel.cfo, -40_000. ..=40_000.).suffix(" Hz"),
                    );
                    ui.end_row();
                    ui.label("Sampling rate offset");
                    ui.add(egui::Slider::new(&mut self.channel.sro, -200. ..=200.).suffix(" ppm"));
                    ui.end_row();
                    ui.label("Initial delay");
                    ui.add(
                        egui::DragValue::new(&mut self.channel.delay)
                            .range(0..=50_000)
                            .suffix(" samples"),
                    );
                    ui.end_row();
                    ui.label("Amplitude");
                    ui.add(egui::Slider::new(&mut self.channel.amplitude, 0.05..=1.));
                    ui.end_row();
                    ui.label("Initial phase");
                    ui.horizontal(|ui| {
                        ui.checkbox(&mut self.channel.random_phase, "Seeded random");
                        ui.add_enabled(
                            !self.channel.random_phase,
                            egui::Slider::new(&mut self.channel.phase, 0. ..=std::f32::consts::TAU)
                                .suffix(" rad"),
                        );
                    });
                    ui.end_row();
                    ui.label("Seed");
                    ui.add(egui::DragValue::new(&mut self.channel.seed));
                    ui.end_row();
                });
            ui.checkbox(
                &mut self.channel.compensate,
                "Apply FSK/CSS CFO compensation",
            );
            if ui.button("Run simulation").clicked() {
                if let Some(message) = self.send_message() {
                    self.source = Source::Simulation;
                    let record = self.record.take();
                    self.start(
                        Job::Simulate(message, self.channel, self.repeats, record),
                        true,
                    );
                } else {
                    self.status = "Enter text or open a file in Transceiver".into();
                }
            }
        });
        ui.horizontal_wrapped(|ui| {
            self.stop_button(ui);
            ui.label(&self.status);
        });
    }

    fn analysis(&mut self, ui: &mut egui::Ui) {
        let Some(trace) = &self.trace else {
            ui.label(
                "Send in Simulation or receive from IQ File or Hardware to inspect the signal.",
            );
            return;
        };
        ui.label(format!(
            "{:.6} MHz center · {} samples/s",
            trace.center / 1e6,
            trace.rate
        ));
        if let Some(cfo) = trace.diagnostics.cfo {
            ui.label(format!("Estimated carrier offset {cfo:+.0} Hz"));
        }
        let iq_limit = trace.iq.len().min(1024);
        let iq = &trace.iq[trace.iq.len() - iq_limit..];
        plot_iq(ui, "Recent I/Q", iq, true);

        ui.label("Windowed spectrum");
        let hz = f64::from(trace.rate) / FFT_SIZE as f64;
        Plot::new("fft")
            .height(145.)
            .x_axis_label("Offset (kHz)")
            .y_axis_label("dBFS")
            .show(ui, |plot| {
                let points: Vec<_> = trace
                    .spectrum
                    .iter()
                    .enumerate()
                    .map(|(i, v)| {
                        [
                            ((i as f64 - FFT_SIZE as f64 / 2.) * hz) / 1000.,
                            f64::from(*v),
                        ]
                    })
                    .collect();
                plot.line(Line::new("FFT", points).color(Color32::LIGHT_BLUE));
            });

        ui.label(format!(
            "Spectrogram · {:.2} ms per row · newest at the bottom",
            WATERFALL_HOP as f64 * 1000. / f64::from(trace.rate)
        ));
        if self.waterfall_dirty && !trace.waterfall.is_empty() {
            self.waterfall_dirty = false;
            let pixels = trace
                .waterfall
                .iter()
                .flatten()
                .map(|&db| heat(db))
                .collect();
            let image = egui::ColorImage::new([FFT_SIZE, trace.waterfall.len()], pixels);
            if let Some(texture) = &mut self.waterfall_image {
                texture.set(image, egui::TextureOptions::NEAREST);
            } else {
                self.waterfall_image = Some(ui.ctx().load_texture(
                    "spectrogram",
                    image,
                    egui::TextureOptions::NEAREST,
                ));
            }
        }
        if let Some(texture) = &self.waterfall_image {
            ui.image((texture.id(), egui::vec2(ui.available_width(), 128.)));
            ui.horizontal(|ui| {
                ui.small(format!("−{:.1} kHz", trace.rate as f32 / 2000.));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.small(format!("+{:.1} kHz", trace.rate as f32 / 2000.));
                });
            });
        }

        let diagnostics = &trace.diagnostics;
        if !diagnostics.frequency.is_empty() {
            ui.label("Instantaneous frequency · acquired preamble");
            Plot::new("frequency")
                .height(160.)
                .x_axis_label("Sample")
                .y_axis_label("kHz")
                .show(ui, |plot| {
                    let values = diagnostics.frequency.iter().map(|v| *v / 1000.);
                    plot.line(
                        Line::new("Discriminator", indexed(values)).color(Color32::LIGHT_BLUE),
                    );
                    for boundary in (0..diagnostics.iq.len()).step_by(diagnostics.period) {
                        plot.vline(
                            VLine::new("Symbol boundary", boundary as f64)
                                .color(Color32::DARK_GRAY),
                        );
                    }
                });
        }
        if !diagnostics.dechirped.is_empty() {
            let rate = if trace.css_baseband {
                " · 125 kS/s after decimation"
            } else {
                ""
            };
            plot_iq(
                ui,
                &format!("First CSS data chirp{rate}"),
                &diagnostics.iq,
                false,
            );
            plot_iq(ui, "Dechirped I/Q", &diagnostics.dechirped, false);
            ui.label(format!(
                "Dechirped FFT · peak bin {}",
                diagnostics.peak.unwrap_or_default()
            ));
            Plot::new("css fft")
                .height(125.)
                .x_axis_label("FFT bin")
                .y_axis_label("dBFS")
                .show(ui, |plot| {
                    plot.line(
                        Line::new("Dechirped FFT", indexed(diagnostics.bins.iter().copied()))
                            .color(Color32::LIGHT_BLUE),
                    );
                    if let Some(bin) = diagnostics.peak {
                        plot.vline(VLine::new("Peak bin", bin as f64).color(Color32::LIGHT_GREEN));
                    }
                });
            ui.label(format!(
                "CSS symbols (first 24)  {:?}",
                &diagnostics.symbols[..diagnostics.symbols.len().min(24)]
            ));
        }
    }
}

fn indexed(values: impl Iterator<Item = f32>) -> Vec<[f64; 2]> {
    values
        .enumerate()
        .map(|(i, v)| [i as f64, f64::from(v)])
        .collect()
}

fn plot_iq(ui: &mut egui::Ui, name: &str, data: &[Complex32], amplitude: bool) {
    ui.label(name);
    Plot::new(name)
        .height(140.)
        .legend(Legend::default())
        .x_axis_label("Sample")
        .show(ui, |plot| {
            plot.line(
                Line::new("I", indexed(data.iter().map(|v| v.re))).color(Color32::LIGHT_BLUE),
            );
            plot.line(
                Line::new("Q", indexed(data.iter().map(|v| v.im))).color(Color32::LIGHT_GREEN),
            );
            if amplitude {
                plot.line(
                    Line::new("|IQ|", indexed(data.iter().map(|value| value.norm())))
                        .color(Color32::GOLD),
                );
            }
        });
}

fn heat(db: f32) -> Color32 {
    let x = ((db + 82.) / 82.).clamp(0., 1.);
    Color32::from_rgb(
        (18. + 237. * x.powi(3)) as u8,
        (25. + 221. * x.powi(2)) as u8,
        (44. + 160. * x) as u8,
    )
}

fn device_picker(ui: &mut egui::Ui, name: &str, devices: &[String], index: &mut usize) {
    egui::ComboBox::from_id_salt(name)
        .selected_text(format!("{name} · Pluto {}", *index + 1))
        .show_ui(ui, |ui| {
            for (i, device) in devices.iter().enumerate() {
                ui.selectable_value(index, i, format!("Pluto {} · {device}", i + 1));
            }
        });
}

impl eframe::App for Lab {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        self.poll(ctx);
        egui::TopBottomPanel::top("navigation").show(ctx, |ui| {
            ui.add_space(8.);
            ui.horizontal_wrapped(|ui| {
                ui.heading(RichText::new("Rust SDR Lab").color(Color32::from_rgb(113, 227, 213)));
                ui.separator();
                ui.selectable_value(&mut self.tab, Tab::Transceiver, "Transceiver");
                ui.selectable_value(&mut self.tab, Tab::Analysis, "Signal Analysis");
                ui.selectable_value(&mut self.tab, Tab::Simulation, "Simulation");
            });
            ui.add_space(8.);
        });
        egui::CentralPanel::default().show(ctx, |ui| {
            egui::ScrollArea::vertical()
                .id_salt(self.tab as u8)
                .show(ui, |ui| {
                    ui.add_space(8.);
                    match self.tab {
                        Tab::Transceiver => self.transceiver(ui),
                        Tab::Analysis => self.analysis(ui),
                        Tab::Simulation => self.simulation(ui),
                    }
                });
        });
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        if let Some(Running {
            events,
            stop,
            thread,
            stoppable,
        }) = self.running.take()
        {
            stop.store(true, Ordering::Relaxed);
            drop(events);
            if stoppable {
                let _ = thread.join();
            }
        }
    }
}
