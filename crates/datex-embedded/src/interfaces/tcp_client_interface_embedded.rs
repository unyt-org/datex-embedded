use alloc::{rc::Rc, string::String};
use core::{
    net::{IpAddr, SocketAddr},
    prelude::rust_2024::*,
    result::Result,
    str::FromStr,
};
use datex_core::macros::Datex;
use edge_nal_embassy::{Dns as EmbassyDns, Tcp as EmbassyTcp, TcpBuffers};
use edge_net::nal::{
    AddrType, Dns, TcpConnect, TcpSplit,
    io::{Read, Write},
};
use embassy_futures::select::{Either, select};
use embassy_net::Stack;
use embassy_time::{Duration, Instant, Timer};

use crate::hal::rng::RngHal;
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
    fn stack_with_ip(&self) -> Option<Stack<'static>> {
        let up = |s: Option<Stack<'static>>| s.filter(|s| s.is_config_up());
        up(self.wifi_stack).or_else(|| {
            let cell = up(self.cell_stack);
            if cell.is_some() {
                info!("TCP: using cellular");
            }
            cell
        })
    }

    /// Waits until WiFi or cellular has an IP.
    /// Returns None if no network is enabled or timeout
    async fn wait_for_stack(
        &self,
        timeout: Duration,
    ) -> Option<Stack<'static>> {
        if self.wifi_stack.is_none() && self.cell_stack.is_none() {
            return None;
        }
        let start = Instant::now();
        let mut logged = false;
        loop {
            if let Some(stack) = self.stack_with_ip() {
                return Some(stack);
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
        let stack = global_state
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
                        let buffers =
                            TcpBuffers::<1, TCP_TX_BUF, TCP_RX_BUF>::new();
                        let tcp = EmbassyTcp::new(stack, &buffers);

                        info!(
                            "Connecting to TCP server at {}:{} (IP: {})",
                            connection_data.host,
                            connection_data.port,
                            connection_data.ip
                        );

                        let socket = tcp
                            .connect(SocketAddr::new(
                                connection_data.ip,
                                connection_data.port,
                            ))
                            .await;
                        let mut socket = match socket {
                            Ok(socket) => socket,
                            Err(e) => {
                                error!(
                                    "Failed to connect to TCP server at {}:{}: {e:?}",
                                    connection_data.host, connection_data.port
                                );
                                return yield Err(());
                            }
                        };

                        let (mut read, mut write) = socket.split();

                        let mut buf = [0_u8; 1024];

                        loop {
                            match select(
                                read.read(&mut buf),
                                out_receiver.next(),
                            )
                                .await
                            {
                                Either::First(read_result) => {
                                    match read_result {
                                        Err(e) => {
                                            error!(
                                                "Failed to read from TCP socket: {e:?}"
                                            );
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
                                                let data =
                                                    buf[0..size].to_vec();
                                                yield Ok(data);
                                            }
                                        }
                                    }
                                }

                                Either::Second(outgoing) => {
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
