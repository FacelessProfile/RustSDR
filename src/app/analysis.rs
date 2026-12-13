//! Plots for captured IQ and modem diagnostics
//!
//! The signal overview shows recent IQ, a centered spectrum and a scrolling
//! spectrogram built from the input-rate samples
//! Frequency is relative to the tuned center and spectrum levels use dBFS
//! The texture is cached between worker updates to avoid uploading it on
//! every redraw
//!
//! The discriminator plot marks symbol boundaries in the acquired preamble
//! CSS shows a data chirp, its dechirped IQ, the FFT peak and recovered symbols
//! The CSS diagnostics use the modem sample rate after decimation of
//! radio-rate input

use super::Lab;
use crate::work::{FFT_SIZE, WATERFALL_HOP};
use eframe::egui::{self, Color32};
use egui_plot::{Legend, Line, Plot, VLine};
use num_complex::Complex32;

impl Lab {
    pub(super) fn analysis(&mut self, ui: &mut egui::Ui) {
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
