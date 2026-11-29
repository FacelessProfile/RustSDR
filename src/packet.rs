pub const PAYLOAD: usize = 43;
pub const MAX_MESSAGE: usize = 256 * 1024;
const HEADER: usize = 17;
pub const FRAME: usize = HEADER + PAYLOAD + 4;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Text,
    File,
}

#[derive(Clone)]
pub struct Message {
    pub kind: Kind,
    pub bytes: Vec<u8>,
}

pub fn frames(message: &Message, id: u32) -> Result<Vec<[u8; FRAME]>, &'static str> {
    let len = message.bytes.len();
    if len == 0 || len > MAX_MESSAGE {
        return Err("Message must contain 1–262144 bytes");
    }
    let count = len.div_ceil(PAYLOAD) as u16;
    let checksum = crc32fast::hash(&message.bytes);
    Ok(message
        .bytes
        .chunks(PAYLOAD)
        .enumerate()
        .map(|(index, bytes)| {
            let mut frame = [0; FRAME];
            frame[0] = match message.kind {
                Kind::Text => 1,
                Kind::File => 2,
            };
            frame[1..5].copy_from_slice(&id.to_le_bytes());
            frame[5..7].copy_from_slice(&(index as u16).to_le_bytes());
            frame[7..9].copy_from_slice(&count.to_le_bytes());
            frame[9..13].copy_from_slice(&(len as u32).to_le_bytes());
            frame[13..17].copy_from_slice(&checksum.to_le_bytes());
            frame[HEADER..HEADER + bytes.len()].copy_from_slice(bytes);
            let crc = crc32fast::hash(&frame[..FRAME - 4]);
            frame[FRAME - 4..].copy_from_slice(&crc.to_le_bytes());
            frame
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_crc_covers_header_and_payload() {
        let message = Message {
            kind: Kind::File,
            bytes: vec![0x5a; PAYLOAD + 1],
        };
        let frames = frames(&message, 42).unwrap();
        assert_eq!(frames.len(), 2);
        assert_eq!(
            &frames[0][HEADER..HEADER + PAYLOAD],
            &message.bytes[..PAYLOAD]
        );
        assert_eq!(frames[1][HEADER], 0x5a);
        for frame in frames {
            let end = FRAME - 4;
            assert_eq!(frame[end..], crc32fast::hash(&frame[..end]).to_le_bytes());
        }
    }
}
