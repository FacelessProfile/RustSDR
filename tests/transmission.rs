use rand::{Rng, SeedableRng, rngs::StdRng};
use rust_sdr_lab::{
    modem::{Mode, Receiver, modulate},
    packet::{self, Assembly, Kind, Message},
    signal::{Channel, Simulation},
};

fn transfer(mode: Mode, message: Message, channel: Channel) {
    let frames = packet::frames(&message, 7342).unwrap();
    let mut simulation = Simulation::new(channel, mode.rate());
    let mut rx = Receiver::new(mode, channel.compensate);
    let mut assembly = Assembly::default();
    let mut random = StdRng::seed_from_u64(101);
    let mut recovered = None;
    for frame in &frames {
        let signal = simulation.apply(&modulate(mode, frame));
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
    for mode in [Mode::Fsk, Mode::Ook] {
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
    for mode in [Mode::Fsk, Mode::Ook] {
        let wave = modulate(mode, &frame);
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
