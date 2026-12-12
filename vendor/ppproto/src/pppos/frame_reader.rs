use core::ops::Range;

use super::crc::crc16;

#[derive(Copy, Clone, Debug)]
enum State {
    Start,
    Address,
    Data,
    Complete,
}

pub struct FrameReader {
    state: State,
    escape: bool,
    len: usize,
}

impl FrameReader {
    pub fn new() -> Self {
        Self {
            state: State::Start,
            escape: false,
            len: 0,
        }
    }

    pub fn receive(&mut self) -> Option<Range<usize>> {
        match self.state {
            State::Complete => {
                let len = self.len;
                self.len = 0;
                self.state = State::Address;
                Some(1..len - 2)
            }
            _ => None,
        }
    }

    pub fn consume(&mut self, buf: &mut [u8], data: &[u8]) -> usize {
        for (i, &b) in data.iter().enumerate() {
            match (self.state, b) {
                (State::Start, 0x7e) => {
                    self.len = 0;
                    self.escape = false;
                    self.state = State::Address;
                }
                (State::Start, _) => {}
                (State::Address, 0xff) => self.state = State::Data,
                (State::Address, 0x7e) => self.state = State::Address,
                (State::Address, _) => self.state = State::Start,
                (State::Data, 0x7e) => {
                    // End of packet
                    let ok = self.len >= 3
                        && buf[0] == 0x03
                        && crc16(0x00FF, &buf[..self.len]) == 0xf0b8;
                    if ok {
                        self.state = State::Complete;
                    } else {
                        // Corrupted or aborted frame: drop it. The buffer must be
                        // reset, otherwise the next frames are appended to the
                        // stale data and all fail the CRC check until the buffer
                        // overflows (~rx buffer size of incoming data is lost).
                        if self.len > 0 {
                            warn!("PPP: dropping frame with bad CRC ({} bytes)", self.len);
                        }
                        self.len = 0;
                        self.escape = false;
                        self.state = State::Address;
                    }
                }
                (State::Data, 0x7d) => self.escape = true,
                (State::Data, mut b) => {
                    if self.escape {
                        self.escape = false;
                        b ^= 0x20;
                    }
                    if self.len == usize::MAX || self.len >= buf.len() {
                        warn!("PPP: dropping oversized frame");
                        self.state = State::Start;
                        self.len = 0;
                        self.escape = false;
                    } else {
                        buf[self.len as usize] = b;
                        self.len += 1;
                    }
                }
                // When we have received a frame, do not consume more data until it's processed with receive()
                (State::Complete, _) => return i,
            }
        }

        // All consumed
        data.len()
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec::Vec;
    use crate::pppos::frame_writer::FrameWriter;

    /// Encodes `payload` as a complete PPP frame (flags, escaping, CRC).
    fn frame(payload: &[u8]) -> ([u8; 256], usize) {
        let mut out = [0u8; 256];
        let mut w = FrameWriter::new(&mut out);
        w.start().unwrap();
        w.append(payload).unwrap();
        w.finish().unwrap();
        let len = w.len();
        (out, len)
    }

    fn read_all(reader: &mut FrameReader, buf: &mut [u8], mut data: &[u8]) -> Vec<Vec<u8>> {
        let mut frames = Vec::new();
        while !data.is_empty() {
            let n = reader.consume(buf, data);
            data = &data[n..];
            if let Some(range) = reader.receive() {
                frames.push(buf[range].to_vec());
            }
        }
        if let Some(range) = reader.receive() {
            frames.push(buf[range].to_vec());
        }
        frames
    }

    #[test]
    fn valid_frame_after_corrupted_frame_is_received() {
        let (good, good_len) = frame(&[0xc0, 0x21, 1, 2, 3, 4]);
        let mut corrupted = good;
        corrupted[5] ^= 0x01; // flip a payload bit -> bad CRC

        let mut stream = Vec::new();
        stream.extend_from_slice(&corrupted[..good_len]);
        stream.extend_from_slice(&good[..good_len]);

        let mut reader = FrameReader::new();
        let mut buf = [0u8; 2048];
        let frames = read_all(&mut reader, &mut buf, &stream);

        assert_eq!(frames.len(), 1, "the valid frame after a bad one must be received");
        assert_eq!(frames[0], [0xc0, 0x21, 1, 2, 3, 4]);
    }

    #[test]
    fn consecutive_valid_frames_are_received() {
        let (a, a_len) = frame(&[0xc0, 0x21, 9]);
        let (b, b_len) = frame(&[0xc0, 0x21, 8, 7]);
        let mut stream = Vec::new();
        stream.extend_from_slice(&a[..a_len]);
        stream.extend_from_slice(&b[..b_len]);

        let mut reader = FrameReader::new();
        let mut buf = [0u8; 2048];
        let frames = read_all(&mut reader, &mut buf, &stream);
        assert_eq!(frames.len(), 2);
    }
}
