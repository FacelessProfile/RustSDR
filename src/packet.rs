//! Fixed-length wire frames and message reassembly
//!
//! A 64-byte frame matches the SX1278 fixed-length FSK setup and gives
//! all three modems the same payload size to encode
//! The little-endian header gives each fragment a position and identifies
//! its message so repeated passes can fill gaps in any order
//! Unused bytes in the last payload are zero-filled on transmit
//!
//! A frame CRC rejects damaged fragments before they enter the assembler
//! A second CRC checks the complete byte sequence before it is returned
//! Incomplete and recently completed messages are tracked in bounded
//! queues so retries and duplicates do not grow receiver state indefinitely

use std::collections::VecDeque;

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

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Key {
    kind: u8,
    id: u32,
    len: usize,
    crc: u32,
}

pub struct Fragment {
    key: Key,
    index: usize,
    parts: usize,
    bytes: Vec<u8>,
}

pub fn parse(frame: &[u8; FRAME]) -> Option<Fragment> {
    let u16_at =
        |offset| u16::from_le_bytes(frame[offset..offset + 2].try_into().unwrap()) as usize;
    let u32_at = |offset| u32::from_le_bytes(frame[offset..offset + 4].try_into().unwrap());
    let len = u32_at(9) as usize;
    let index = u16_at(5);
    let parts = u16_at(7);
    if !matches!(frame[0], 1 | 2)
        || !(1..=MAX_MESSAGE).contains(&len)
        || parts != len.div_ceil(PAYLOAD)
        || index >= parts
        || crc32fast::hash(&frame[..FRAME - 4]) != u32_at(FRAME - 4)
    {
        return None;
    }
    let size = (len - index * PAYLOAD).min(PAYLOAD);
    Some(Fragment {
        key: Key {
            kind: frame[0],
            id: u32_at(1),
            len,
            crc: u32_at(13),
        },
        index,
        parts,
        bytes: frame[HEADER..HEADER + size].to_vec(),
    })
}

struct Pending {
    key: Key,
    pieces: Vec<Option<Vec<u8>>>,
    received: usize,
}

#[derive(Default)]
pub struct Assembly {
    pending: VecDeque<Pending>,
    completed: VecDeque<Key>,
    pub duplicates: usize,
    pub progress: (usize, usize),
    pub bad_messages: usize,
}

impl Assembly {
    pub fn push(&mut self, fragment: Fragment) -> Option<Message> {
        if self.completed.contains(&fragment.key) {
            self.duplicates += 1;
            return None;
        }
        let mut pending = match self.pending.iter().position(|p| p.key == fragment.key) {
            Some(index) => self.pending.remove(index).unwrap(),
            None => Pending {
                key: fragment.key,
                pieces: vec![None; fragment.parts],
                received: 0,
            },
        };
        let entry = &mut pending.pieces[fragment.index];
        if entry.is_some() {
            self.duplicates += 1;
        } else {
            *entry = Some(fragment.bytes);
            pending.received += 1;
        }
        self.progress = (pending.received, fragment.parts);
        if pending.received != fragment.parts {
            self.pending.push_back(pending);
            if self.pending.len() > 8 {
                self.pending.pop_front();
            }
            return None;
        }
        let bytes: Vec<_> = pending.pieces.into_iter().flatten().flatten().collect();
        if crc32fast::hash(&bytes) != pending.key.crc {
            self.bad_messages += 1;
            return None;
        }
        self.completed.push_back(pending.key);
        if self.completed.len() > 64 {
            self.completed.pop_front();
        }
        let kind = if pending.key.kind == 1 {
            Kind::Text
        } else {
            Kind::File
        };
        Some(Message { kind, bytes })
    }
}
