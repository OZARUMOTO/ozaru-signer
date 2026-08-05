//! Deterministic BLE framing test double.
//!
//! This is deliberately not a hardware or cryptographic transport. Quantum-Link
//! GSTP authentication remains responsible for authenticating the payload. This
//! module only models the byte-level fragmentation/reassembly and a paired
//! request/response link so the higher layers can be tested without a Passport.

use serde::{de::DeserializeOwned, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use thiserror::Error;

const VERSION: u8 = 1;
const HEADER_LEN: usize = 11;
const MAX_PAYLOAD: usize = 180;
const MAX_FRAMES: u16 = 4096;
const MAX_MESSAGE: usize = MAX_PAYLOAD * MAX_FRAMES as usize;
const MAX_PENDING_MESSAGES: usize = 128;
const MAX_COMPLETED_MESSAGES: usize = 256;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum MockBleError {
    #[error("frame is truncated")]
    Truncated,
    #[error("unsupported frame version")]
    Version,
    #[error("invalid frame metadata")]
    Metadata,
    #[error("frame checksum mismatch")]
    Checksum,
    #[error("message exceeds test transport limit")]
    TooLarge,
    #[error("message is incomplete")]
    Incomplete,
    #[error("JSON payload error: {0}")]
    Payload(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FrameHeader {
    message_id: u32,
    index: u16,
    total: u16,
    payload_len: u16,
}

impl FrameHeader {
    fn encode(self, payload: &[u8]) -> Vec<u8> {
        let mut frame = Vec::with_capacity(HEADER_LEN + payload.len() + 4);
        frame.push(VERSION);
        frame.extend(self.message_id.to_be_bytes());
        frame.extend(self.index.to_be_bytes());
        frame.extend(self.total.to_be_bytes());
        frame.extend(self.payload_len.to_be_bytes());
        frame.extend(payload);
        frame.extend(checksum(&frame).to_be_bytes());
        frame
    }

    fn decode(frame: &[u8]) -> Result<(Self, &[u8]), MockBleError> {
        if frame.len() < HEADER_LEN + 4 {
            return Err(MockBleError::Truncated);
        }
        if frame[0] != VERSION {
            return Err(MockBleError::Version);
        }
        let header = Self {
            message_id: u32::from_be_bytes(frame[1..5].try_into().unwrap()),
            index: u16::from_be_bytes(frame[5..7].try_into().unwrap()),
            total: u16::from_be_bytes(frame[7..9].try_into().unwrap()),
            payload_len: u16::from_be_bytes(frame[9..11].try_into().unwrap()),
        };
        if header.total == 0
            || header.total > MAX_FRAMES
            || header.index >= header.total
            || header.payload_len as usize > MAX_PAYLOAD
            || frame.len() != HEADER_LEN + header.payload_len as usize + 4
        {
            return Err(MockBleError::Metadata);
        }
        let payload_end = HEADER_LEN + header.payload_len as usize;
        let expected = u32::from_be_bytes(frame[payload_end..].try_into().unwrap());
        if checksum(&frame[..payload_end]) != expected {
            return Err(MockBleError::Checksum);
        }
        Ok((header, &frame[HEADER_LEN..payload_end]))
    }
}

#[derive(Debug, Default)]
pub struct MockBleFramer {
    next_message_id: u32,
    pending: BTreeMap<u32, PendingMessage>,
    completed: BTreeSet<u32>,
}

#[derive(Debug)]
struct PendingMessage {
    total: u16,
    frames: Vec<Option<Vec<u8>>>,
    received: usize,
}

impl MockBleFramer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn encode(&mut self, payload: &[u8]) -> Result<Vec<Vec<u8>>, MockBleError> {
        if payload.is_empty() || payload.len() > MAX_MESSAGE {
            return Err(MockBleError::TooLarge);
        }
        let total = payload.len().div_ceil(MAX_PAYLOAD);
        let total = u16::try_from(total).map_err(|_| MockBleError::TooLarge)?;
        let message_id = self.next_message_id;
        self.next_message_id = self.next_message_id.wrapping_add(1);
        Ok(payload
            .chunks(MAX_PAYLOAD)
            .enumerate()
            .map(|(index, chunk)| {
                FrameHeader {
                    message_id,
                    index: index as u16,
                    total,
                    payload_len: chunk.len() as u16,
                }
                .encode(chunk)
            })
            .collect())
    }

    pub fn push(&mut self, frame: &[u8]) -> Result<Option<Vec<u8>>, MockBleError> {
        let (header, payload) = FrameHeader::decode(frame)?;
        if self.completed.contains(&header.message_id) {
            return Ok(None);
        }
        if !self.pending.contains_key(&header.message_id)
            && self.pending.len() >= MAX_PENDING_MESSAGES
        {
            return Err(MockBleError::TooLarge);
        }
        let entry = self
            .pending
            .entry(header.message_id)
            .or_insert_with(|| PendingMessage {
                total: header.total,
                frames: vec![None; header.total as usize],
                received: 0,
            });
        if entry.total != header.total {
            return Err(MockBleError::Metadata);
        }
        if entry.frames[header.index as usize].is_none() {
            entry.frames[header.index as usize] = Some(payload.to_vec());
            entry.received += 1;
        }
        if entry.received != entry.total as usize {
            return Ok(None);
        }
        let pending = self
            .pending
            .remove(&header.message_id)
            .ok_or(MockBleError::Incomplete)?;
        if self.completed.len() >= MAX_COMPLETED_MESSAGES {
            if let Some(oldest) = self.completed.iter().next().copied() {
                self.completed.remove(&oldest);
            }
        }
        self.completed.insert(header.message_id);
        let mut message = Vec::new();
        for part in pending.frames {
            message.extend(part.ok_or(MockBleError::Incomplete)?);
        }
        Ok(Some(message))
    }

    pub fn encode_json<T: Serialize>(&mut self, value: &T) -> Result<Vec<Vec<u8>>, MockBleError> {
        serde_json::to_vec(value)
            .map_err(|error| MockBleError::Payload(error.to_string()))
            .and_then(|payload| self.encode(&payload))
    }

    pub fn push_json<T: DeserializeOwned>(
        &mut self,
        frame: &[u8],
    ) -> Result<Option<T>, MockBleError> {
        self.push(frame)?.map_or(Ok(None), |payload| {
            serde_json::from_slice(&payload)
                .map(Some)
                .map_err(|error| MockBleError::Payload(error.to_string()))
        })
    }
}

/// A paired in-memory link used by integration tests to model BLE notifications.
#[derive(Debug, Default)]
pub struct MockBleLink {
    phone_tx: MockBleFramer,
    passport_rx: MockBleFramer,
    passport_tx: MockBleFramer,
    phone_rx: MockBleFramer,
}

impl MockBleLink {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn phone_send<T: Serialize>(&mut self, value: &T) -> Result<Vec<Vec<u8>>, MockBleError> {
        self.phone_tx.encode_json(value)
    }

    pub fn passport_receive<T: DeserializeOwned>(
        &mut self,
        frame: &[u8],
    ) -> Result<Option<T>, MockBleError> {
        self.passport_rx.push_json(frame)
    }

    pub fn passport_send<T: Serialize>(&mut self, value: &T) -> Result<Vec<Vec<u8>>, MockBleError> {
        self.passport_tx.encode_json(value)
    }

    pub fn phone_receive<T: DeserializeOwned>(
        &mut self,
        frame: &[u8],
    ) -> Result<Option<T>, MockBleError> {
        self.phone_rx.push_json(frame)
    }
}

fn checksum(bytes: &[u8]) -> u32 {
    // FNV-1a is only an accidental-corruption detector here; GSTP supplies
    // authentication and integrity for real Quantum-Link payloads.
    bytes.iter().fold(0x811c9dc5_u32, |hash, byte| {
        (hash ^ u32::from(*byte)).wrapping_mul(0x01000193)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::{Deserialize, Serialize};

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    struct Message {
        request_id: [u8; 16],
        body: String,
    }

    #[test]
    fn fragments_and_reassembles_out_of_order_with_duplicate_frames() {
        let message = Message {
            request_id: [7; 16],
            body: "a".repeat(700),
        };
        let mut sender = MockBleFramer::new();
        let frames = sender.encode_json(&message).unwrap();
        let mut receiver = MockBleFramer::new();
        let mut result = None;
        for frame in frames.iter().rev() {
            result = receiver.push_json(frame).unwrap().or(result);
        }
        assert_eq!(receiver.push(&frames[0]).unwrap(), None);
        assert_eq!(result, Some(message));
    }

    #[test]
    fn corrupt_frame_is_rejected() {
        let mut sender = MockBleFramer::new();
        let mut frames = sender.encode(b"payload").unwrap();
        frames[0][12] ^= 1;
        let mut receiver = MockBleFramer::new();
        assert_eq!(receiver.push(&frames[0]), Err(MockBleError::Checksum));
    }

    #[test]
    fn paired_request_response_round_trip() {
        let request = Message {
            request_id: [1; 16],
            body: "request".into(),
        };
        let response = Message {
            request_id: [1; 16],
            body: "rejected".into(),
        };
        let mut link = MockBleLink::new();
        let request_frames = link.phone_send(&request).unwrap();
        let mut decoded_request = None;
        for frame in request_frames {
            decoded_request = link.passport_receive(&frame).unwrap().or(decoded_request);
        }
        assert_eq!(decoded_request, Some(request));
        let response_frames = link.passport_send(&response).unwrap();
        let mut decoded_response = None;
        for frame in response_frames {
            decoded_response = link.phone_receive(&frame).unwrap().or(decoded_response);
        }
        assert_eq!(decoded_response, Some(response));
    }
}
