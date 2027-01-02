use alloc::{rc::Rc, string::String};
use core::{
    net::{IpAddr, SocketAddr},
    prelude::rust_2024::*,
    result::Result,
    str::FromStr,
};
use datex_core::macros::Datex;
use core::cell::Cell;
use edge_nal_embassy::Dns as EmbassyDns;
use edge_net::nal::{AddrType, Dns};
use embassy_futures::select::{Either4, select4};
use embassy_net::{Stack, tcp::TcpSocket};
use embassy_sync::blocking_mutex::{Mutex, raw::CriticalSectionRawMutex};
use embassy_time::{Duration, Instant, Timer};
use embedded_io_async::Write;

use crate::hal::rng::RngHal;
use crate::setup::network::CELLULAR_RESET;
use alloc::{boxed::Box, string::ToString};
use core::ops::Deref;
use datex_core::{
    channel::mpsc::UnboundedReceiver,
    network::{
        com_hub::errors::ComInterfaceCreateError,
        com_interfaces::{
            com_interface::{
                factory::{
                    ComInterfaceAsyncFactory, ComInterfaceAsyncFactoryResult,
                    ComInterfaceConfiguration, SendFailure, SendSuccess,
                    SocketConfiguration, SocketProperties,
                },
                properties::{ComInterfaceProperties, InterfaceDirection},
            },
            default_setup_data::{
                http_common::split_address_into_host_and_port,
                tcp::tcp_client::TCPClientInterfaceSetupData,
            },
        },
    },
};
use alloc::vec::Vec;
use datex_core::network::com_interfaces::com_interface::properties::ReconnectionConfig;
use datex_core::channel::oneshot::Sender;
use log::{error, info};

static mut GLOBAL_STATE: Option<TcpClientInterfaceEmbeddedGlobalState> = None;

/// TCP buffer sizes for each connection
const TCP_RX_BUF: usize = 2048;
const TCP_TX_BUF: usize = 2048;

/// How long a new TCP interface waits for WiFi/cellular to get an IP.
const STACK_WAIT_TIMEOUT: Duration = Duration::from_secs(120);

/// A connection that receives nothing (no data, no ACKs) for this long is
/// reset. LTE-M with weak reception has round-trip times of 5-10 s and more
/// (measured: up to 10 s at CSQ 6), so this must stay well above that.
const TCP_TIMEOUT: Duration = Duration::from_secs(90);
/// Keep-alive probes on idle connections; also keeps carrier NAT mappings open.
const TCP_KEEP_ALIVE: Duration = Duration::from_secs(30);
/// The server greets every new connection immediately (hello block). If
/// nothing arrives within this time after connecting, the path is broken
/// although the TCP handshake went through: reconnect instead of waiting.
/// Generous because of the cellular round-trip times.
const FIRST_DATA_TIMEOUT: Duration = Duration::from_secs(60);
/// After this many unhealthy connections in a row over cellular (connect
/// failed, no server hello, or stalled), request a modem re-dial: a fresh
/// PPP session / bearer usually restores a stalled cellular path.
const CELLULAR_FAILURES_BEFORE_RESET: u8 = 3;

static CELLULAR_CONNECT_FAILURES: Mutex<CriticalSectionRawMutex, Cell<u8>> =
    Mutex::new(Cell::new(0));

#[derive(Clone, Copy, PartialEq, Debug)]
enum Link {
    Wifi,
    Cellular,
}

fn note_connection_health(link: Link, ok: bool) {
    if link != Link::Cellular {
        return;
    }
    CELLULAR_CONNECT_FAILURES.lock(|failures| {
        if ok {
            failures.set(0);
            return;
        }
        let n = failures.get() + 1;
        if n >= CELLULAR_FAILURES_BEFORE_RESET {
            error!("TCP: {n} unhealthy connections over cellular in a row, requesting re-dial");
            CELLULAR_RESET.signal(());
            failures.set(0);
        } else {
            failures.set(n);
        }
    });
}

pub struct TcpClientInterfaceEmbeddedGlobalState {
    /// WiFi stack, if WiFi is enabled.
    pub wifi_stack: Option<Stack<'static>>,
    /// Cellular stack (PPP), if the modem is enabled.
    pub cell_stack: Option<Stack<'static>>,
    pub rng: Rc<dyn RngHal>,
}

impl TcpClientInterfaceEmbeddedGlobalState {
    pub fn set_global_state(
        global_state: TcpClientInterfaceEmbeddedGlobalState,
    ) {
        unsafe { GLOBAL_STATE = Some(global_state) }
    }

    /// Returns WiFi if it has an IP, else cellular if that has an IP.
    fn stack_with_ip(&self) -> Option<(Stack<'static>, Link)> {
        let up = |s: Option<Stack<'static>>| s.filter(|s| s.is_config_up());
        if let Some(wifi) = up(self.wifi_stack) {
            return Some((wifi, Link::Wifi));
        }
        let cell = up(self.cell_stack)?;
        info!("TCP: using cellular");
        Some((cell, Link::Cellular))
    }

    /// Waits until WiFi or cellular has an IP.
    /// Returns None if no network is enabled or timeout
    async fn wait_for_stack(
        &self,
        timeout: Duration,
    ) -> Option<(Stack<'static>, Link)> {
        if self.wifi_stack.is_none() && self.cell_stack.is_none() {
            return None;
        }
        let start = Instant::now();
        let mut logged = false;
        loop {
            if let Some(found) = self.stack_with_ip() {
                return Some(found);
            }
            if start.elapsed() >= timeout {
                return None;
            }
            if !logged {
                info!("TCP: waiting for WiFi/cellular to get an IP...");
                logged = true;
            }
            Timer::after_millis(500).await;
        }
    }
}

#[derive(Datex, Clone)]
#[datex(structural)]
pub struct TCPClientInterfaceSetupDataEmbedded(pub TCPClientInterfaceSetupData);
impl Deref for TCPClientInterfaceSetupDataEmbedded {
    type Target = TCPClientInterfaceSetupData;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl TCPClientInterfaceSetupDataEmbedded {
    async fn create_interface(
        self,
    ) -> Result<ComInterfaceConfiguration, ComInterfaceCreateError> {
        let global_state = unsafe {GLOBAL_STATE.as_ref()}.ok_or_else(|| {
            ComInterfaceCreateError::invalid_setup_data("tcp-client cannot be created via factory, missing global state")
        })?;

        let (host, port) = split_address_into_host_and_port(&self.address)
            .map_err(ComInterfaceCreateError::invalid_setup_data)?;

        // wait for WiFi or cellular to have an IP
        let (stack, link) = global_state
            .wait_for_stack(STACK_WAIT_TIMEOUT)
            .await
            .ok_or_else(|| {
                ComInterfaceCreateError::invalid_setup_data(
                    "tcp-client: no network with an IP (WiFi/cellular disabled or not connected)",
                )
            })?;

        let connection_data = ConnectionData {
            host: host.clone(),
            port,
            ip: {
                // if host is already an IP address, parse it directly, otherwise resolve it via DNS
                if let Ok(ip) = IpAddr::from_str(&host) {
                    ip
                } else {
                    let dns = EmbassyDns::new(stack);
                    dns.get_host_by_name(&host, AddrType::IPv4)
                        .await
                        .map_err(|_| {
                            note_connection_health(link, false);
                            ComInterfaceCreateError::invalid_setup_data(
                                "tcp-client: DNS lookup failed",
                            )
                        })?
                }
            },
        };

        Ok(ComInterfaceConfiguration::new_single_socket(
            ComInterfaceProperties {
                name: Some(self.address.to_string()),
                ..Self::get_default_properties()
            },
            SocketConfiguration::new_combined(
                SocketProperties::new(InterfaceDirection::InOut, 1),
                |mut out_receiver: UnboundedReceiver<(
                    Vec<u8>,
                    Sender<Result<SendSuccess, SendFailure>>,
                )>| {
                    async gen move {
                        let mut rx_buf = [0u8; TCP_RX_BUF];
                        let mut tx_buf = [0u8; TCP_TX_BUF];
                        let mut socket =
                            TcpSocket::new(stack, &mut rx_buf, &mut tx_buf);
                        // detect dead connections instead of hanging
                        socket.set_timeout(Some(TCP_TIMEOUT));
                        socket.set_keep_alive(Some(TCP_KEEP_ALIVE));

                        info!(
                            "Connecting to TCP server at {}:{} (IP: {}) via {:?}",
                            connection_data.host,
                            connection_data.port,
                            connection_data.ip,
                            link
                        );

                        let IpAddr::V4(ipv4) = connection_data.ip else {
                            error!(
                                "TCP: {} resolved to an IPv6 address, not supported",
                                connection_data.host
                            );
                            note_connection_health(link, false);
                            return yield Err(());
                        };

                        if let Err(e) = socket.connect((ipv4, connection_data.port)).await {
                            error!(
                                "Failed to connect to TCP server at {}:{}: {e:?}",
                                connection_data.host, connection_data.port
                            );
                            note_connection_health(link, false);
                            return yield Err(());
                        }
                        let first_data_deadline = Instant::now() + FIRST_DATA_TIMEOUT;
                        let mut got_data = false;

                        let (mut read, mut write) = socket.split();

                        let mut buf = [0_u8; 1024];

                        loop {
                            let waiting_for_first_data = !got_data;
                            match select4(
                                read.read(&mut buf),
                                out_receiver.next(),
                                // the link lost its IP (WiFi down, PPP down/re-dial):
                                // -> trigger full reconnect
                                stack.wait_config_down(),
                                // no data from the server shortly after connecting
                                async move {
                                    if waiting_for_first_data {
                                        Timer::at(first_data_deadline).await
                                    } else {
                                        core::future::pending::<()>().await
                                    }
                                },
                            )
                                .await
                            {
                                Either4::First(read_result) => {
                                    match read_result {
                                        Err(e) => {
                                            error!(
                                                "Failed to read from TCP socket: {e:?}"
                                            );
                                            note_connection_health(link, false);
                                            return yield Err(());
                                        }
                                        Ok(size) => {
                                            // size 0 indicates that the connection was closed by the peer
                                            if size == 0 {
                                                info!(
                                                    "TCP connection closed by peer"
                                                );
                                                return yield Err(());
                                            } else {
                                                if !got_data {
                                                    got_data = true;
                                                    note_connection_health(link, true);
                                                }
                                                let data =
                                                    buf[0..size].to_vec();
                                                yield Ok(data);
                                            }
                                        }
                                    }
                                }

                                Either4::Second(outgoing) => {
                                    // write to socket
                                    if let Some((outgoing, sender)) = outgoing {
                                        if let Err(_e) = write
                                            .write_all(&outgoing)
                                            .await
                                        {
                                            error!(
                                                "Failed to write to TCP socket"
                                            );
                                            sender
                                                .send(Err(SendFailure::new(outgoing)))
                                                .unwrap();
                                        } else {
                                            sender.send(Ok(SendSuccess::Sent)).unwrap();
                                        }
                                    }
                                }

                                Either4::Third(()) => {
                                    info!(
                                        "TCP: {:?} lost its IP, closing connection to {}:{}",
                                        link, connection_data.host, connection_data.port
                                    );
                                    return yield Err(());
                                }

                                Either4::Fourth(()) => {
                                    error!(
                                        "TCP: no data from {}:{} within {}s after connecting via {:?} (server hello missing), reconnecting",
                                        connection_data.host,
                                        connection_data.port,
                                        FIRST_DATA_TIMEOUT.as_secs(),
                                        link
                                    );
                                    note_connection_health(link, false);
                                    return yield Err(());
                                }
                            }
                        }
                    }
                },
            ),
        ))
    }
}

struct ConnectionData {
    host: String,
    port: u16,
    ip: IpAddr,
}

impl ComInterfaceAsyncFactory for TCPClientInterfaceSetupDataEmbedded {
    fn create_interface(self) -> ComInterfaceAsyncFactoryResult {
        Box::pin(self.create_interface())
    }

    fn get_default_properties() -> ComInterfaceProperties {
        TCPClientInterfaceSetupData::get_default_properties()
    }
    fn get_reconnection_config() -> ReconnectionConfig {
        TCPClientInterfaceSetupData::get_reconnection_config()
    }
}
