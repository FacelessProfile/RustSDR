//! Desktop application state and worker lifecycle
//!
//! The tabs share one lab state so changes to the payload, radio settings
//! and channel are visible wherever a job can be started
//! The UI runs one worker at a time and applies results from its bounded
//! event channel
//!
//! Each update drains only a limited number of worker events to leave time
//! for input and rendering during a busy stream
//! Stoppable jobs observe a shared flag and closing the application drops
//! the event receiver before waiting for a stoppable worker to finish

mod analysis;
mod simulation;
mod transceiver;

use crate::work::{Counts, Event, Job, Trace, Worker};
use eframe::egui::{self, Color32, RichText};
use rust_sdr_lab::{modem::Mode, signal::Channel};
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
use transceiver::{Preview, Source};

const TITLE: &str = "Rust SDR Lab";

pub(crate) fn run() -> eframe::Result {
    eframe::run_native(
        TITLE,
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

struct Running {
    events: Receiver<Event>,
    stop: Arc<AtomicBool>,
    thread: JoinHandle<()>,
    stoppable: bool,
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
}

impl eframe::App for Lab {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        self.poll(ctx);
        egui::TopBottomPanel::top("navigation").show(ctx, |ui| {
            ui.add_space(8.);
            ui.horizontal_wrapped(|ui| {
                ui.heading(RichText::new(TITLE).color(Color32::from_rgb(113, 227, 213)));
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
