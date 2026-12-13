//! Transceiver controls and payload previews
//!
//! The source determines which actions are available and which worker job
//! handles a send or receive request
//! Simulation runs a local round trip, IQ files replay saved samples and the
//! hardware source exposes PlutoSDR settings
//! Hardware transmission requires authorization for each send
//! Changes to transmit settings clear the current authorization
//!
//! Text and image previews are views of the original payload
//! The received bytes stay with the preview so saving a file keeps its
//! original encoding and contents

use super::Lab;
use crate::work::{DisplayMessage, Job, Radio};
use eframe::egui::{self, Color32, RichText};
use rust_sdr_lab::{
    modem::{Mode, RADIO_RATE},
    packet::{Kind, Message},
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Source {
    Simulation,
    IqFile,
    Hardware,
}

pub(super) struct Preview {
    data: Message,
    texture: Option<egui::TextureHandle>,
}

impl Preview {
    pub(super) fn new(ctx: &egui::Context, message: DisplayMessage) -> Self {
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

impl Lab {
    pub(super) fn send_message(&self) -> Option<Message> {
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

    pub(super) fn transceiver(&mut self, ui: &mut egui::Ui) {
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
