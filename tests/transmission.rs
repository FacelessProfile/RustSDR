//! Hardware-free integration tests for the modem and packet path
//!
//! Pass known payloads through modulation, a seeded channel and streaming
//! reception, then compare the assembled bytes with the input
//! Irregular IQ block boundaries exercise receiver state across reads
//! Packet-level cases verify recovery after missing or duplicated fragments
//! and rejection by both CRC checks
//!
//! Separate cases cover IQ file metadata and replay, and CSS reception
//! after decimation from the radio sample rate
//! The SNR sweep reports packet errors for a fixed set of seeds and checks
//! the high-SNR reference point

use image::{DynamicImage, ImageFormat, Rgb, RgbImage};
use rand::{Rng, SeedableRng, rngs::StdRng};
use rust_sdr_lab::{
    modem::{Mode, Receiver, modulate},
    packet::{self, Assembly, Kind, Message},
    signal::{Channel, IqFile, Simulation},
};
use std::io::Cursor;

fn transfer(mode: Mode, message: Message, channel: Channel) {
    let frames = packet::frames(&message, 7342).unwrap();
    let mut simulation = Simulation::new(channel, mode.rate());
    let mut rx = Receiver::new(mode, channel.compensate);
    let mut assembly = Assembly::default();
    let mut random = StdRng::seed_from_u64(101);
    let mut recovered = None;
    for frame in &frames {
        let signal = simulation.apply(&modulate(mode, frame, mode.rate()));
        let mut rest = signal.as_slice();
        while !rest.is_empty() {
            let (block, tail) = rest.split_at(random.random_range(1..1400).min(rest.len()));
            for fragment in rx.push(block) {
                if let Some(message) = assembly.push(fragment) {
                    assert!(recovered.replace(message).is_none());
                }
            }
            rest = tail;
        }
    }
    let recovered = recovered.unwrap_or_else(|| {
        panic!(
            "{mode:?}, CFO {}, SRO {}, SNR {}, frame CRC {}/{}, expected {} frames",
            channel.cfo,
            channel.sro,
            channel.snr,
            rx.crc_ok,
            rx.crc_bad,
            frames.len()
        )
    });
    assert_eq!(recovered.kind, message.kind);
    assert_eq!(recovered.bytes, message.bytes);
    let estimate = rx.diagnostics.cfo.unwrap();
    let tolerance = if mode == Mode::Fsk { 3800. } else { 350. };
    assert!(
        (estimate - channel.cfo).abs() < tolerance,
        "{mode:?}: {estimate}"
    );
}

#[test]
fn utf8_and_binary_at_frequency_and_clock_limits() {
    for mode in [Mode::Fsk, Mode::Css, Mode::Ook] {
        for (cfo, sro) in [(-30_000., 100.), (30_000., -100.), (0., 0.)] {
            let message = Message {
                kind: Kind::Text,
                bytes: "Проверка связи • café 🌍".repeat(4).into_bytes(),
            };
            transfer(
                mode,
                message,
                Channel {
                    cfo,
                    sro,
                    snr: 19.,
                    delay: 373,
                    ..Channel::default()
                },
            );
        }
        let bytes = (0..256).map(|i| (149_u16 * i) as u8).collect();
        transfer(
            mode,
            Message {
                kind: Kind::File,
                bytes,
            },
            Channel::default(),
        );
    }
}

#[test]
fn real_png_and_jpeg() {
    let image = DynamicImage::ImageRgb8(RgbImage::from_fn(11, 13, |x, y| {
        Rgb([(x * 19) as u8, (y * 17) as u8, ((x + y) * 11) as u8])
    }));
    for format in [ImageFormat::Png, ImageFormat::Jpeg] {
        let mut encoded = Cursor::new(Vec::new());
        image.write_to(&mut encoded, format).unwrap();
        let bytes = encoded.into_inner();
        for mode in [Mode::Fsk, Mode::Css, Mode::Ook] {
            transfer(
                mode,
                Message {
                    kind: Kind::File,
                    bytes: bytes.clone(),
                },
                Channel::default(),
            );
        }
    }
}

#[test]
fn packet_loss_duplicate_corruption_and_recovery() {
    let bytes = vec![29; 116];
    let mut frames = packet::frames(
        &Message {
            kind: Kind::File,
            bytes: bytes.clone(),
        },
        3,
    )
    .unwrap();
    let mut assembly = Assembly::default();
    let mut corrupt = frames[0];
    corrupt[21] ^= 0x40;
    assert!(packet::parse(&corrupt).is_none());
    assert!(assembly.push(packet::parse(&frames[2]).unwrap()).is_none());
    assert!(assembly.push(packet::parse(&frames[2]).unwrap()).is_none());
    assert!(assembly.push(packet::parse(&frames[0]).unwrap()).is_none());
    assert_eq!(assembly.duplicates, 1);
    assert_eq!(assembly.progress, (2, 3));
    assert_eq!(
        assembly
            .push(packet::parse(&frames[1]).unwrap())
            .unwrap()
            .bytes,
        bytes
    );
    assert!(assembly.push(packet::parse(&frames[1]).unwrap()).is_none());

    frames[1][21] ^= 0x40;
    let offset = packet::FRAME - 4;
    let crc = crc32fast::hash(&frames[1][..offset]);
    frames[1][offset..].copy_from_slice(&crc.to_le_bytes());
    let mut assembly = Assembly::default();
    for frame in frames {
        assert!(assembly.push(packet::parse(&frame).unwrap()).is_none());
    }
    assert_eq!(assembly.bad_messages, 1);
}

#[test]
fn iq_round_trip_without_hardware() {
    let path = std::env::temp_dir().join(format!("rust-sdr-test-{}.cf32", std::process::id()));
    let message = Message {
        kind: Kind::Text,
        bytes: b"Portable IQ".to_vec(),
    };
    let mode = Mode::Fsk;
    let samples = modulate(mode, &packet::frames(&message, 1).unwrap()[0], mode.rate());
    IqFile::create(&path, mode.rate(), 433.92e6)
        .unwrap()
        .write(&samples)
        .unwrap();
    let mut file = IqFile::open(&path).unwrap();
    assert_eq!((file.rate, file.center), (mode.rate(), 433.92e6));
    let mut recovered = None;
    let mut rx = Receiver::new(mode, true);
    let mut assembly = Assembly::default();
    let mut chunk = Vec::new();
    loop {
        file.read(&mut chunk).unwrap();
        if chunk.is_empty() {
            break;
        }
        for fragment in rx.push(&chunk) {
            recovered = assembly.push(fragment);
        }
    }
    std::fs::remove_file(path).unwrap();
    assert_eq!(recovered.unwrap().bytes, message.bytes);
}

#[test]
fn oversampled_css_front_end() {
    use rust_sdr_lab::modem::{CssDecimator, RADIO_RATE};
    let message = Message {
        kind: Kind::Text,
        bytes: "Проверка 4× CSS".as_bytes().to_vec(),
    };
    for cfo in [-30_000., 30_000.] {
        let mut simulation = Simulation::new(
            Channel {
                cfo,
                snr: 19.,
                delay: 511,
                ..Channel::default()
            },
            RADIO_RATE,
        );
        let mut rx = Receiver::new(Mode::Css, true);
        let mut filter = CssDecimator::new();
        let mut assembly = Assembly::default();
        let mut recovered = None;
        let mut downsampled = Vec::new();
        for frame in packet::frames(&message, 9).unwrap() {
            let tx = modulate(Mode::Css, &frame, RADIO_RATE);
            for chunk in simulation.apply(&tx).chunks(379) {
                filter.push(chunk, &mut downsampled);
                for fragment in rx.push(&downsampled) {
                    recovered = assembly.push(fragment);
                }
            }
        }
        assert_eq!(recovered.unwrap().bytes, message.bytes);
    }
}

#[test]
fn measured_packet_errors_at_several_snr_values() {
    let bytes: Vec<_> = (0..packet::PAYLOAD).map(|i| (19 * i) as u8).collect();
    let frame = packet::frames(
        &Message {
            kind: Kind::File,
            bytes,
        },
        42,
    )
    .unwrap()[0];
    for mode in [Mode::Fsk, Mode::Css, Mode::Ook] {
        let wave = modulate(mode, &frame, mode.rate());
        let mut results = Vec::new();
        for snr in [19., 12., 6., 0.] {
            let mut ok = 0;
            for seed in 0..8 {
                let cfo = if seed % 2 == 0 { -30_000. } else { 30_000. };
                let sro = if seed % 4 < 2 { 100. } else { -100. };
                let settings = Channel {
                    snr,
                    cfo,
                    sro,
                    seed,
                    delay: 17 + 61 * seed as usize,
                    ..Channel::default()
                };
                let mut rx = Receiver::new(mode, true);
                let mut simulation = Simulation::new(settings, mode.rate());
                for chunk in simulation.apply(&wave).chunks(773) {
                    rx.push(chunk);
                }
                // One burst per trial, so success requires exactly one CRC-valid frame
                ok += usize::from(rx.crc_ok == 1);
            }
            results.push(8 - ok);
        }
        println!("{mode:?} packet errors out of 8 at 19/12/6/0 dB: {results:?}");
        assert_eq!(results[0], 0);
    }
}
