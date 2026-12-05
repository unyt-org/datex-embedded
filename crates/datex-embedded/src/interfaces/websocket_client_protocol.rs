//! Transport-agnostic WebSocket client protocol helpers (RFC 6455)
//!
//! This can be used for plain TCP sockets (`ws://`) and over a TLS session (`wss://`).

use alloc::{format, rc::Rc, string::String, vec::Vec};
use core::cell::RefCell;

use edge_net::{
    http::{
        RequestHeaders, ResponseHeaders,
        ws::{MAX_BASE64_KEY_LEN, MAX_BASE64_KEY_RESPONSE_LEN, NONCE_LEN},
    },
    ws::{FrameHeader, FrameType},
};
use embedded_io_async::{Error as _, ErrorKind, ErrorType, Read, Write};

/// Maximum accepted size of the HTTP upgrade response header block.
const MAX_HANDSHAKE_RESPONSE_LEN: usize = 2048;
/// Maximum number of headers in the upgrade request/response.
const MAX_HEADERS: usize = 16;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WsError {
    /// Underlying transport (TCP/TLS) error
    Io(ErrorKind),
    /// Connection closed by peer while reading
    ConnectionClosed,
    /// HTTP upgrade response was not "101 Switching Protocols" or invalid
    HandshakeRejected(String),
    /// Invalid frame received
    Protocol(&'static str),
    /// Message exceeds the configured maximum length
    MessageTooLarge(u64),
}

impl<E: embedded_io_async::Error> From<edge_net::ws::Error<E>> for WsError {
    fn from(e: edge_net::ws::Error<E>) -> Self {
        match e {
            edge_net::ws::Error::Io(e) => WsError::Io(e.kind()),
            edge_net::ws::Error::Incomplete(_) => WsError::ConnectionClosed,
            edge_net::ws::Error::Invalid => WsError::Protocol("invalid frame"),
            edge_net::ws::Error::BufferOverflow => {
                WsError::Protocol("buffer overflow")
            }
            edge_net::ws::Error::InvalidLen => {
                WsError::Protocol("invalid length")
            }
        }
    }
}

fn io_err<E: embedded_io_async::Error>(e: E) -> WsError {
    WsError::Io(e.kind())
}

/// Performs the HTTP/1.1 WebSocket upgrade handshake on an already connected stream,
/// using edge-http's request/response header helpers.
///
/// `host_header` should be `host` or `host:port` (port only if non-default).
/// The response headers are read in "exact" mode, so no WebSocket frame data
/// that might directly follow the header block is consumed.
pub async fn client_handshake<S: Read + Write>(
    stream: &mut S,
    host_header: &str,
    path: &str,
    nonce: &[u8; NONCE_LEN],
) -> Result<(), WsError> {
    let mut key_buf = [0u8; MAX_BASE64_KEY_LEN];
    let mut request = RequestHeaders::<'_, MAX_HEADERS>::new();
    request.path = path;
    request.headers.set_ws_upgrade_request_headers(
        Some(host_header),
        None,
        None,
        nonce,
        &mut key_buf,
    );
    request.send(false, &mut *stream).await.map_err(http_err)?;
    stream.flush().await.map_err(io_err)?;

    let mut buf = [0u8; MAX_HANDSHAKE_RESPONSE_LEN];
    let mut response = ResponseHeaders::<'_, MAX_HEADERS>::new();
    response
        .receive(&mut buf, &mut *stream, true)
        .await
        .map_err(http_err)?;

    let mut accept_buf = [0u8; MAX_BASE64_KEY_RESPONSE_LEN];
    if !response.is_ws_upgrade_accepted(nonce, &mut accept_buf) {
        return Err(WsError::HandshakeRejected(format!(
            "HTTP {} {}",
            response.code,
            response.reason.unwrap_or("")
        )));
    }
    Ok(())
}

fn http_err<E: embedded_io_async::Error>(e: edge_net::http::io::Error<E>) -> WsError {
    match e {
        edge_net::http::io::Error::Io(e) => WsError::Io(e.kind()),
        edge_net::http::io::Error::ConnectionClosed => WsError::ConnectionClosed,
        other => WsError::HandshakeRejected(format!("{other:?}")),
    }
}

/// Chunk size used to mask outgoing payloads without copying the whole message.
const MASK_CHUNK_LEN: usize = 512;

/// Writes a single (final, masked) client frame and flushes the stream.
/// The payload is masked chunk-wise in a small stack buffer, so no copy of the
/// full message is allocated. Both TCP and TLS writers buffer until `flush`,
/// so the frame still goes out as few segments / TLS records as possible.
pub async fn write_frame<W: Write>(
    writer: &mut W,
    frame_type: FrameType,
    payload: &[u8],
    mask_key: u32,
) -> Result<(), WsError> {
    let header = FrameHeader {
        frame_type,
        payload_len: payload.len() as u64,
        mask_key: Some(mask_key),
    };
    let mut header_buf = [0u8; FrameHeader::MAX_LEN];
    let header_len = header
        .serialize(&mut header_buf)
        .map_err(|_| WsError::Protocol("header serialization failed"))?;
    writer
        .write_all(&header_buf[..header_len])
        .await
        .map_err(io_err)?;

    let mut chunk = [0u8; MASK_CHUNK_LEN];
    for (i, part) in payload.chunks(MASK_CHUNK_LEN).enumerate() {
        let chunk = &mut chunk[..part.len()];
        chunk.copy_from_slice(part);
        header.mask(chunk, i * MASK_CHUNK_LEN);
        writer.write_all(chunk).await.map_err(io_err)?;
    }
    writer.flush().await.map_err(io_err)?;
    Ok(())
}

/// A complete incoming WebSocket message (fragments already reassembled).
#[derive(Debug)]
pub enum WsIncoming {
    Binary(Vec<u8>),
    Text(Vec<u8>),
    Ping(Vec<u8>),
    Pong,
    Close,
}

/// Owns the read half of a WebSocket connection.
///
/// [`WsFrameReader::next_message`] takes `self` by value and gives it back
/// together with the result, so the in-flight read future can be kept alive
/// (and never cancelled mid-frame) while the caller concurrently waits for
/// outgoing data with `select`.
pub struct WsFrameReader<R> {
    reader: R,
    max_message_len: usize,
}

impl<R: Read> WsFrameReader<R> {
    pub fn new(reader: R, max_message_len: usize) -> Self {
        Self {
            reader,
            max_message_len,
        }
    }

    pub async fn next_message(mut self) -> (Self, Result<WsIncoming, WsError>) {
        let res = self.read_message().await;
        (self, res)
    }

    async fn read_payload(
        &mut self,
        header: &FrameHeader,
        out: &mut Vec<u8>,
    ) -> Result<(), WsError> {
        let new_len = out.len() as u64 + header.payload_len;
        if new_len > self.max_message_len as u64 {
            return Err(WsError::MessageTooLarge(new_len));
        }
        let start = out.len();
        out.resize(new_len as usize, 0);
        header
            .recv_payload(&mut self.reader, &mut out[start..])
            .await?;
        Ok(())
    }

    async fn read_message(&mut self) -> Result<WsIncoming, WsError> {
        // reassembly buffer for fragmented data messages
        let mut message: Vec<u8> = Vec::new();
        let mut message_is_text: Option<bool> = None;

        loop {
            let header = FrameHeader::recv(&mut self.reader).await?;
            match header.frame_type {
                FrameType::Ping => {
                    let mut payload = Vec::new();
                    self.read_payload(&header, &mut payload).await?;
                    return Ok(WsIncoming::Ping(payload));
                }
                FrameType::Pong => {
                    let mut payload = Vec::new();
                    self.read_payload(&header, &mut payload).await?;
                    return Ok(WsIncoming::Pong);
                }
                FrameType::Close => {
                    let mut payload = Vec::new();
                    self.read_payload(&header, &mut payload).await?;
                    return Ok(WsIncoming::Close);
                }
                FrameType::Binary(fragmented) | FrameType::Text(fragmented) => {
                    if message_is_text.is_some() {
                        return Err(WsError::Protocol(
                            "new data frame inside fragmented message",
                        ));
                    }
                    let is_text =
                        matches!(header.frame_type, FrameType::Text(_));
                    self.read_payload(&header, &mut message).await?;
                    if !fragmented {
                        return Ok(if is_text {
                            WsIncoming::Text(message)
                        } else {
                            WsIncoming::Binary(message)
                        });
                    }
                    message_is_text = Some(is_text);
                }
                FrameType::Continue(is_final) => {
                    let Some(is_text) = message_is_text else {
                        return Err(WsError::Protocol(
                            "unexpected continuation frame",
                        ));
                    };
                    self.read_payload(&header, &mut message).await?;
                    if is_final {
                        return Ok(if is_text {
                            WsIncoming::Text(message)
                        } else {
                            WsIncoming::Binary(message)
                        });
                    }
                }
            }
        }
    }
}

/// Makes the two halves of a split TCP socket look like a single cloneable
/// `Read + Write` stream. This is what `embedded_tls::TlsConnection::split`
/// requires (`Socket: Clone`).
///
/// Reads only ever borrow the read half and writes only the write half, and the
/// TLS reader/writer halves only use reads resp. writes, so the `RefCell`s are
/// never borrowed concurrently.
pub struct SharedSplitStream<R, W> {
    reader: Rc<RefCell<R>>,
    writer: Rc<RefCell<W>>,
}

impl<R, W> Clone for SharedSplitStream<R, W> {
    fn clone(&self) -> Self {
        Self {
            reader: self.reader.clone(),
            writer: self.writer.clone(),
        }
    }
}

impl<R, W> SharedSplitStream<R, W> {
    pub fn new(reader: R, writer: W) -> Self {
        Self {
            reader: Rc::new(RefCell::new(reader)),
            writer: Rc::new(RefCell::new(writer)),
        }
    }
}

impl<R, W> ErrorType for SharedSplitStream<R, W> {
    type Error = ErrorKind;
}

#[allow(clippy::await_holding_refcell_ref)]
impl<R: Read, W> Read for SharedSplitStream<R, W> {
    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, Self::Error> {
        let mut reader = self.reader.borrow_mut();
        reader.read(buf).await.map_err(|e| e.kind())
    }
}

#[allow(clippy::await_holding_refcell_ref)]
impl<R, W: Write> Write for SharedSplitStream<R, W> {
    async fn write(&mut self, buf: &[u8]) -> Result<usize, Self::Error> {
        let mut writer = self.writer.borrow_mut();
        writer.write(buf).await.map_err(|e| e.kind())
    }

    async fn flush(&mut self) -> Result<(), Self::Error> {
        let mut writer = self.writer.borrow_mut();
        writer.flush().await.map_err(|e| e.kind())
    }
}
