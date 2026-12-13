//! Controls for reproducible baseband channel experiments
//!
//! Presets give a reference channel, a typical oscillator mismatch and a
//! weak-signal case
//! The controls expose on-symbol SNR, carrier offset and sampling clock error
//! separately so each impairment can be varied on its own
//! Keep the same seed and payload when comparing receiver settings
//!
//! A run uses the payload and modem already selected in Transceiver and
//! can save the received IQ for replay
//! The FSK and CSS carrier compensation switch controls receiver correction
//! while leaving the configured channel offset in place

use super::{Lab, Source};
use crate::work::Job;
use eframe::egui;
use rust_sdr_lab::signal::Channel;

impl Lab {
    pub(super) fn simulation(&mut self, ui: &mut egui::Ui) {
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
