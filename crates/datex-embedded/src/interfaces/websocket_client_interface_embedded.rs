//! Embedded WebSocket client interface (`ws://` and, with the
//! `websocket-client-tls` feature, `wss://`).
//!
//! Transport: embassy-net TCP socket, optionally wrapped in an
//! `embedded-tls` (TLS 1.3) session. The WebSocket protocol itself lives in
//! [`super::websocket_client_protocol`].

use alloc::{
    boxed::Box,
    format,
    rc::Rc,
    string::{String, ToString},
    vec,
    vec::Vec,
};
use core::{
    net::IpAddr, ops::Deref, pin::pin, prelude::rust_2024::*, result::Result,
    str::FromStr,
};

use datex_core::{
    channel::mpsc::UnboundedReceiver,
    macros::Datex,
    network::{
        com_hub::errors::ComInterfaceCreateError,
        com_interfaces::{
            com_interface::{
                factory::{
                    ComInterfaceAsyncFactory, ComInterfaceAsyncFactoryResult,
                    ComInterfaceConfiguration, SendFailure, SendSuccess,
                    SocketConfiguration, SocketProperties,
                },
                properties::{
                    ComInterfaceProperties, InterfaceDirection,
                    ReconnectionConfig,
                },
            },
            default_setup_data::{
                http_common::{WebSocketAddress, split_websocket_url},
                websocket::websocket_client::WebSocketClientInterfaceSetupData,
            },
        },
    },
};
use edge_nal_embassy::Dns as EmbassyDns;
use edge_net::{
    http::ws::NONCE_LEN,
    nal::{AddrType, Dns},
    ws::FrameType,
};
use embassy_futures::select::{Either, select};
use embassy_net::{Stack, tcp::TcpSocket};
use futures::channel::oneshot::Sender;
use log::{error, info, warn};

use super::websocket_client_protocol::{
    WsFrameReader, WsIncoming, client_handshake, write_frame,
};
use crate::hal::rng::RngHal;

/// TCP socket buffer sizes (heap allocated per connection)
const TCP_RX_BUFFER_SIZE: usize = 4096;
const TCP_TX_BUFFER_SIZE: usize = 4096;
/// Maximum size of a single incoming (reassembled) WebSocket message
const MAX_MESSAGE_LEN: usize = 64 * 1024;

/// TLS record buffers
#[cfg(feature = "websocket-client-tls")]
const TLS_READ_RECORD_BUFFER_SIZE: usize = 16640;
#[cfg(feature = "websocket-client-tls")]
const TLS_WRITE_RECORD_BUFFER_SIZE: usize = 4096;

static mut GLOBAL_STATE: Option<WebSocketClientInterfaceEmbeddedGlobalState> =
    None;

/// Global state for the embedded WebSocket client interface.
/// Must be set before creating any interfaces.
pub struct WebSocketClientInterfaceEmbeddedGlobalState {
    pub stack: Stack<'static>,
    pub rng: Rc<dyn RngHal>,
}
impl WebSocketClientInterfaceEmbeddedGlobalState {
    pub fn set_global_state(
        global_state: WebSocketClientInterfaceEmbeddedGlobalState,
    ) {
        unsafe { GLOBAL_STATE = Some(global_state) }
    }
}

#[derive(Datex, Clone)]
#[datex(structural)]
pub struct WebSocketClientInterfaceSetupDataEmbedded(
    pub WebSocketClientInterfaceSetupData,
);
impl Deref for WebSocketClientInterfaceSetupDataEmbedded {
    type Target = WebSocketClientInterfaceSetupData;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

struct ConnectionData {
    host: String,
    host_header: String,
    port: u16,
    ip: IpAddr,
    path: String,
    secure: bool,
}

#[cfg(feature = "websocket-client-tls")]
struct TlsRng(Rc<dyn RngHal>);
#[cfg(feature = "websocket-client-tls")]
impl rand_core::RngCore for TlsRng {
    fn next_u32(&mut self) -> u32 {
        self.0.random()
    }
    fn next_u64(&mut self) -> u64 {
        ((self.0.random() as u64) << 32) | self.0.random() as u64
    }
    fn fill_bytes(&mut self, dest: &mut [u8]) {
        self.0.fill(dest)
    }
    fn try_fill_bytes(
        &mut self,
        dest: &mut [u8],
    ) -> Result<(), rand_core::Error> {
        self.0.fill(dest);
        Ok(())
    }
}
#[cfg(feature = "websocket-client-tls")]
impl rand_core::CryptoRng for TlsRng {}

/// Runs the WebSocket handshake + message loop on a connected stream.
/// `$stream` must be `Read + Write`, `$split` must split it into (reader, writer).
/// This is a macro (not a fn) because it `yield`s from the surrounding `async gen` block.
macro_rules! run_websocket {
    ($stream:expr, $split:expr, $cd:expr, $rng:expr, $out_receiver:expr) => {{
        let mut nonce = [0_u8; NONCE_LEN];
        $rng.fill(&mut nonce);
        if let Err(e) =
            client_handshake(&mut $stream, &$cd.host_header, &$cd.path, &nonce)
                .await
        {
            error!("WebSocket upgrade failed: {e:?}");
            return yield Err(());
        }
        info!("WebSocket connection established");

        let (reader, mut writer) = $split;
        let mut recv =
            pin!(WsFrameReader::new(reader, MAX_MESSAGE_LEN).next_message());

        loop {
            match select(recv.as_mut(), $out_receiver.next()).await {
                Either::First((reader, result)) => {
                    match result {
                        Ok(WsIncoming::Binary(data)) => {
                            yield Ok(data);
                        }
                        Ok(WsIncoming::Ping(payload)) => {
                            if let Err(e) = write_frame(
                                &mut writer,
                                FrameType::Pong,
                                &payload,
                                $rng.random(),
                            )
                            .await
                            {
                                error!("Failed to send WebSocket pong: {e:?}");
                                return yield Err(());
                            }
                        }
                        Ok(WsIncoming::Pong) => {}
                        Ok(WsIncoming::Text(_)) => {
                            warn!("Ignoring unexpected WebSocket text message");
                        }
                        Ok(WsIncoming::Close) => {
                            info!("WebSocket connection closed by peer");
                            let _ = write_frame(
                                &mut writer,
                                FrameType::Close,
                                &[],
                                $rng.random(),
                            )
                            .await;
                            return yield Err(());
                        }
                        Err(e) => {
                            error!("WebSocket read error: {e:?}");
                            return yield Err(());
                        }
                    }
                    recv.set(reader.next_message());
                }
                Either::Second(Some((block, sender))) => {
                    let block: Vec<u8> = block;
                    let sender: Sender<Result<SendSuccess, SendFailure>> =
                        sender;
                    match write_frame(
                        &mut writer,
                        FrameType::Binary(false),
                        &block,
                        $rng.random(),
                    )
                    .await
                    {
                        Ok(()) => {
                            let _ = sender.send(Ok(SendSuccess::Sent));
                        }
                        Err(e) => {
                            error!("WebSocket write error: {e:?}");
                            let _ =
                                sender.send(Err(SendFailure(Box::new(block))));
                            return yield Err(());
                        }
                    }
                }
                Either::Second(None) => {
                    info!("WebSocket send channel closed, stopping");
                    return;
                }
            }
        }
    }};
}

impl WebSocketClientInterfaceSetupDataEmbedded {
    async fn create_interface(
        self,
    ) -> Result<ComInterfaceConfiguration, ComInterfaceCreateError> {
        let global_state = unsafe { GLOBAL_STATE.as_ref() }.ok_or_else(|| {
            ComInterfaceCreateError::invalid_setup_data(
                "websocket-client cannot be created via factory, missing global state",
            )
        })?;

        let url = split_websocket_url(&self.url).map_err(|e| {
            ComInterfaceCreateError::invalid_setup_data(format!(
                "Invalid WebSocket URL {}: {e}",
                self.url
            ))
        })?;
        if url.secure && !cfg!(feature = "websocket-client-tls") {
            return Err(ComInterfaceCreateError::invalid_setup_data(
                "wss:// requires the datex-embedded feature `websocket-client-tls`",
            ));
        }
        let host_header = url.host_header();
        let WebSocketAddress {
            secure,
            host,
            port,
            path,
        } = url;

        // if host is already an IP address, parse it directly, otherwise resolve it via DNS
        let ip = match IpAddr::from_str(&host) {
            Ok(ip) => ip,
            Err(_) => EmbassyDns::new(global_state.stack)
                .get_host_by_name(&host, AddrType::IPv4)
                .await
                .map_err(|e| {
                    ComInterfaceCreateError::connection_error_with_details(
                        format!("DNS lookup for {host} failed: {e:?}"),
                    )
                })?,
        };

        let connection_data = ConnectionData {
            host,
            host_header,
            port,
            ip,
            path,
            secure,
        };

        Ok(ComInterfaceConfiguration::new_single_socket(
            ComInterfaceProperties {
                name: Some(self.url.to_string()),
                ..Self::get_default_properties()
            },
            SocketConfiguration::new_combined(
                SocketProperties::new(InterfaceDirection::InOut, 1),
                move |mut out_receiver: UnboundedReceiver<(
                    Vec<u8>,
                    Sender<Result<SendSuccess, SendFailure>>,
                )>| {
                    async gen move {
                        let cd = connection_data;
                        let rng = global_state.rng.clone();

                        let mut rx_buffer = vec![0u8; TCP_RX_BUFFER_SIZE];
                        let mut tx_buffer = vec![0u8; TCP_TX_BUFFER_SIZE];
                        let mut socket = TcpSocket::new(
                            global_state.stack,
                            &mut rx_buffer,
                            &mut tx_buffer,
                        );

                        info!(
                            "Connecting to WebSocket server {}://{}:{}{} (IP: {})",
                            if cd.secure { "wss" } else { "ws" },
                            cd.host,
                            cd.port,
                            cd.path,
                            cd.ip
                        );

                        // embassy-net is built with proto-ipv4 only
                        let IpAddr::V4(ipv4) = cd.ip else {
                            error!("IPv6 is not supported: {}", cd.ip);
                            return yield Err(());
                        };
                        if let Err(e) = socket.connect((ipv4, cd.port)).await {
                            error!(
                                "Failed to connect to {}:{}: {e:?}",
                                cd.host, cd.port
                            );
                            return yield Err(());
                        }

                        if !cd.secure {
                            run_websocket!(
                                socket,
                                socket.split(),
                                cd,
                                rng,
                                out_receiver
                            );
                        }

                        #[cfg(feature = "websocket-client-tls")]
                        {
                            use super::websocket_client_protocol::SharedSplitStream;
                            use embedded_tls::{
                                Aes128GcmSha256, TlsConfig, TlsConnection,
                                TlsContext, UnsecureProvider,
                            };

                            let (tcp_read, tcp_write) = socket.split();
                            let mut read_record_buffer =
                                vec![0u8; TLS_READ_RECORD_BUFFER_SIZE];
                            let mut write_record_buffer =
                                vec![0u8; TLS_WRITE_RECORD_BUFFER_SIZE];
                            let mut tls: TlsConnection<'_, _, Aes128GcmSha256> =
                                TlsConnection::new(
                                    SharedSplitStream::new(tcp_read, tcp_write),
                                    &mut read_record_buffer,
                                    &mut write_record_buffer,
                                );

                            // SNI only for DNS names, not for IP addresses
                            let mut tls_config =
                                TlsConfig::new().enable_rsa_signatures();
                            if IpAddr::from_str(&cd.host).is_err() {
                                tls_config =
                                    tls_config.with_server_name(&cd.host);
                            }

                            // NOTE: no certificate verification (UnsecureProvider).
                            // The connection is encrypted but not authenticated.
                            if let Err(e) = tls
                                .open(TlsContext::new(
                                    &tls_config,
                                    UnsecureProvider::new::<Aes128GcmSha256>(
                                        TlsRng(rng.clone()),
                                    ),
                                ))
                                .await
                            {
                                error!("TLS handshake failed: {e:?}");
                                return yield Err(());
                            }
                            info!("TLS session established");

                            run_websocket!(
                                tls,
                                tls.split(),
                                cd,
                                rng,
                                out_receiver
                            );
                        }
                    }
                },
            ),
        ))
    }
}

impl ComInterfaceAsyncFactory for WebSocketClientInterfaceSetupDataEmbedded {
    fn create_interface(self) -> ComInterfaceAsyncFactoryResult {
        Box::pin(self.create_interface())
    }

    fn get_default_properties() -> ComInterfaceProperties {
        WebSocketClientInterfaceSetupData::get_default_properties()
    }

    fn get_reconnection_config() -> ReconnectionConfig {
        WebSocketClientInterfaceSetupData::get_reconnection_config()
    }
}
