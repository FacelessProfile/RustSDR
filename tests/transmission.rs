use rust_sdr_lab::packet::{self, Assembly, Kind, Message};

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
fn fsk_round_trip() {
    use rust_sdr_lab::modem::{Receiver, modulate};

    let message = Message {
        kind: Kind::Text,
        bytes: b"FSK test".to_vec(),
    };
    let frame = packet::frames(&message, 1).unwrap()[0];
    let mut receiver = Receiver::new(true);
    let mut assembly = Assembly::default();
    for chunk in modulate(&frame).chunks(317) {
        for fragment in receiver.push(chunk) {
            if let Some(received) = assembly.push(fragment) {
                assert_eq!(received.bytes, message.bytes);
            }
        }
    }
    assert_eq!(receiver.crc_ok, 1);
}
