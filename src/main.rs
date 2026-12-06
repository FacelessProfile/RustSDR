mod work;

use eframe::egui::{self, Color32, RichText};
use rust_sdr_lab::{
    modem::Mode,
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
use work::{Counts, DisplayMessage, Event, Job, Worker};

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
    Simulation,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Source {
    Simulation,
    IqFile,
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
    status: String,
    running: Option<Running>,
    counts: Counts,
    progress: (usize, usize),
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
            status: "Ready".into(),
            running: None,
            counts: Counts::default(),
            progress: (0, 0),
        }
    }

    fn start(&mut self, job: Job, reset: bool) {
        if reset {
            self.received = None;
            self.counts = Counts::default();
            self.progress = (0, 0);
        }
        let stoppable = matches!(job, Job::Simulate(..) | Job::Playback(_));
        self.status = match &job {
            Job::Simulate(..) => "Running simulation",
            Job::Playback(_) => "Reading IQ file",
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
                Event::Counts(counts) => self.counts = counts,
                Event::Received(message) => self.received = Some(Preview::new(ctx, message)),
                Event::Input(message, name) => {
                    self.input = Some((Preview::new(ctx, message), name));
                    self.from_file = true;
                }
                Event::Path(path, true) => self.record = Some(path),
                Event::Path(path, false) => self.iq_path = Some(path),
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

    fn transport(&mut self, ui: &mut egui::Ui) {
        let idle = self.running.is_none();
        ui.add_enabled_ui(idle, |ui| {
            ui.horizontal_wrapped(|ui| {
                egui::ComboBox::from_id_salt("source")
                    .selected_text(match self.source {
                        Source::Simulation => "Simulation",
                        Source::IqFile => "IQ File",
                    })
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.source, Source::Simulation, "Simulation");
                        ui.selectable_value(&mut self.source, Source::IqFile, "IQ File");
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
            }
        });
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            let has_payload = if self.from_file {
                self.input.is_some()
            } else {
                !self.text.is_empty()
            };
            let can_send = self.source == Source::Simulation;
            if ui
                .add_enabled(idle && has_payload && can_send, egui::Button::new("Send"))
                .clicked()
                && let Some(message) = self.send_message()
            {
                let job = Job::Simulate(message, self.channel, self.repeats, self.record.take());
                self.start(job, true);
            }
            if self.source == Source::IqFile
                && ui
                    .add_enabled(idle && self.iq_path.is_some(), egui::Button::new("Receive"))
                    .clicked()
                && let Some(path) = self.iq_path.clone()
            {
                self.start(Job::Playback(path), true);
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
        if self.counts.crc_ok + self.counts.crc_bad > 0 {
            ui.small(format!(
                "Packet CRC {} valid / {} failed · {} duplicates · {} message CRC failures",
                self.counts.crc_ok,
                self.counts.crc_bad,
                self.counts.duplicates,
                self.counts.bad_messages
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
