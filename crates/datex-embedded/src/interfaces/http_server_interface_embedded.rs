//! Embedded HTTP server interface

use alloc::{
    boxed::Box,
    collections::BTreeMap,
    rc::Rc,
    string::{String, ToString},
    vec,
    vec::Vec,
};
use core::{
    cell::{Cell, RefCell},
    net::{IpAddr, SocketAddr},
    ops::Deref,
    pin::pin,
    prelude::rust_2024::*,
    str::FromStr,
};

use datex_core::{
    channel::{
        mpsc::{UnboundedReceiver, UnboundedSender, create_unbounded_channel},
        oneshot,
    },
    macros::Datex,
    network::{
        com_hub::errors::ComInterfaceCreateError,
        com_interfaces::{
            com_interface::{
                factory::{
                    ComInterfaceAsyncFactory, ComInterfaceAsyncFactoryResult,
                    ComInterfaceConfiguration, SendCallback, SendFailure,
                    SendSuccess, SocketConfiguration, SocketProperties,
                },
                properties::{ComInterfaceProperties, InterfaceDirection},
            },
            default_setup_data::http::http_server::HTTPServerInterfaceSetupData,
        },
    },
};
use edge_http::{
    Method,
    io::{Error, server::Connection},
};
use embassy_futures::{
    join::join_array,
    select::{Either, select},
};
use embassy_net::{
    IpListenEndpoint, Stack,
    tcp::{Error as TcpError, TcpSocket},
};
use embassy_time::{Duration, Timer, with_timeout};
use embedded_io_async::{Read, Write};
use futures::FutureExt;
use log::{info, warn};

const DATEX_RECEIVE_HEADER: &str = "x-datex-receive";
const DATEX_SESSION_HEADER: &str = "x-datex-session";

/// Number of TCP connections that can be open at the same time.
pub const MAX_CONNECTIONS: usize = 6;
const MAX_STREAMS: usize = 3;

const TCP_RX_BUFFER_SIZE: usize = 2048;
const TCP_TX_BUFFER_SIZE: usize = 1024;
const HEADER_BUFFER_SIZE: usize = 2048;
const MAX_HEADERS: usize = 32;
const MAX_BODY_SIZE: usize = 64 * 1024;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);
const TCP_TIMEOUT: Duration = Duration::from_secs(30);
const TCP_KEEP_ALIVE: Duration = Duration::from_secs(10);

const CORS_HEADERS: [(&str, &str); 3] = [
    ("access-control-allow-origin", "*"),
    ("access-control-allow-methods", "POST, OPTIONS"),
    (
        "access-control-allow-headers",
        "content-type, x-datex-receive, x-datex-session",
    ),
];
const CONNECTION_CLOSE: (&str, &str) = ("connection", "close");

static mut GLOBAL_STATE: Option<HttpServerInterfaceEmbeddedGlobalState> = None;

/// Global state for the embedded HTTP server interface.
/// Must be set before creating any interfaces.
pub struct HttpServerInterfaceEmbeddedGlobalState {
    pub stack: Stack<'static>,
}
impl HttpServerInterfaceEmbeddedGlobalState {
    pub fn set_global_state(
        global_state: HttpServerInterfaceEmbeddedGlobalState,
    ) {
        unsafe { GLOBAL_STATE = Some(global_state) }
    }
}

type HttpResult<T> = Result<T, Error<TcpError>>;
type HttpConnection<'b, 's, 'd> =
    Connection<'b, &'s mut TcpSocket<'d>, MAX_HEADERS>;
type SessionSender = Rc<RefCell<UnboundedSender<Vec<u8>>>>;
type OutgoingBlock = (Rc<Vec<u8>>, oneshot::Sender<()>);

struct HttpRequest {
    is_options: bool,
    is_receive: bool,
    session: Option<String>,
    body: Option<Vec<u8>>,
}

struct HttpServer {
    stack: Stack<'static>,
    listen_endpoint: IpListenEndpoint,
    new_sockets: RefCell<UnboundedSender<SocketConfiguration>>,
    /// Open receive streams by session id
    sessions: RefCell<BTreeMap<String, SessionSender>>,
    stream_count: Cell<usize>,
}

impl HttpServer {
    async fn serve_connections(&self) {
        let mut rx_buffer = vec![0u8; TCP_RX_BUFFER_SIZE];
        let mut tx_buffer = vec![0u8; TCP_TX_BUFFER_SIZE];
        let mut socket =
            TcpSocket::new(self.stack, &mut rx_buffer, &mut tx_buffer);
        socket.set_timeout(Some(TCP_TIMEOUT));
        socket.set_keep_alive(Some(TCP_KEEP_ALIVE));
        socket.set_nagle_enabled(false);

        loop {
            match socket.accept(self.listen_endpoint).await {
                Ok(()) => {
                    match Box::pin(self.handle_connection(&mut socket)).await {
                        Ok(()) | Err(Error::ConnectionClosed) => {}
                        Err(e) => warn!("HTTP connection error: {e:?}"),
                    }
                }
                Err(e) => {
                    warn!("HTTP accept error: {e:?}");
                    Timer::after_millis(100).await;
                }
            }
            close_socket(&mut socket).await;
        }
    }

    async fn handle_connection(
        &self,
        socket: &mut TcpSocket<'_>,
    ) -> HttpResult<()> {
        let mut header_buffer = vec![0u8; HEADER_BUFFER_SIZE];
        let (mut connection, request) = with_timeout(
            REQUEST_TIMEOUT,
            read_request(&mut header_buffer, socket),
        )
        .await
        .map_err(|_| Error::IncompleteBody)??;

        // Handle CORS preflight
        if request.is_options {
            return respond(&mut connection, 204).await;
        }

        let Some(body) = request.body else {
            return respond(&mut connection, 413).await;
        };

        if request.is_receive {
            if self.stream_count.get() >= MAX_STREAMS {
                warn!("Rejected HTTP stream, too many clients");
                return respond(&mut connection, 503).await;
            }
            self.stream_count.update(|count| count + 1);
            let result = self
                .handle_receive_request(connection, request.session, body)
                .await;
            self.stream_count.update(|count| count - 1);
            return result;
        }

        let status = if let Some(session) = &request.session {
            if self.send_to_session(session, body) {
                200
            } else {
                warn!("Rejected HTTP request for closed session {session}");
                410
            }
        } else {
            self.add_socket(SocketConfiguration::new_in(
                SocketProperties::new(InterfaceDirection::In, 1),
                async gen move {
                    yield Ok(body);
                },
            ));
            200
        };
        respond(&mut connection, status).await
    }

    /// Opens a new socket and sends its blocks to the client
    async fn handle_receive_request(
        &self,
        mut connection: HttpConnection<'_, '_, '_>,
        session: Option<String>,
        body: Vec<u8>,
    ) -> HttpResult<()> {
        let (mut incoming_sender, incoming) = create_unbounded_channel();
        let (outgoing_sender, mut outgoing) = create_unbounded_channel();
        if !body.is_empty() {
            let _ = incoming_sender.start_send(body);
        }

        let incoming_sender = Rc::new(RefCell::new(incoming_sender));
        if let Some(session) = &session {
            self.sessions
                .borrow_mut()
                .insert(session.clone(), incoming_sender.clone());
        }
        self.add_socket(create_stream_socket(incoming, outgoing_sender));

        let result = send_blocks(&mut connection, &mut outgoing).await;

        if let Some(session) = &session {
            let mut sessions = self.sessions.borrow_mut();
            if sessions
                .get(session)
                .is_some_and(|sender| Rc::ptr_eq(sender, &incoming_sender))
            {
                sessions.remove(session);
            }
        }
        while let Some(Some(_)) = outgoing.next().now_or_never() {}

        result
    }

    fn send_to_session(&self, session: &str, body: Vec<u8>) -> bool {
        self.sessions
            .borrow()
            .get(session)
            .is_some_and(|sender| sender.borrow_mut().start_send(body).is_ok())
    }

    fn add_socket(&self, socket: SocketConfiguration) {
        let _ = self.new_sockets.borrow_mut().start_send(socket);
    }
}

async fn read_request<'b, 's, 'd>(
    header_buffer: &'b mut [u8],
    socket: &'s mut TcpSocket<'d>,
) -> HttpResult<(HttpConnection<'b, 's, 'd>, HttpRequest)> {
    let mut connection: HttpConnection =
        Connection::new(header_buffer, socket).await?;

    let request = connection.headers()?;
    let is_options = request.method == Method::Options;
    let is_receive = request.headers.get(DATEX_RECEIVE_HEADER).is_some();
    let session = request
        .headers
        .get(DATEX_SESSION_HEADER)
        .map(ToString::to_string);

    let mut body = Some(Vec::new());
    let mut buffer = vec![0u8; 512];
    while let Some(data) = &mut body {
        let size = connection.read(&mut buffer).await?;
        if size == 0 {
            break;
        }
        if data.len() + size > MAX_BODY_SIZE {
            body = None;
        } else {
            data.extend_from_slice(&buffer[..size]);
        }
    }

    Ok((
        connection,
        HttpRequest {
            is_options,
            is_receive,
            session,
            body,
        },
    ))
}

async fn respond(
    connection: &mut HttpConnection<'_, '_, '_>,
    status: u16,
) -> HttpResult<()> {
    let [origin, methods, headers] = CORS_HEADERS;
    let headers = [
        origin,
        methods,
        headers,
        CONNECTION_CLOSE,
        ("content-length", "0"),
    ];
    let count = headers.len() - (status == 204) as usize;
    with_timeout(REQUEST_TIMEOUT, async {
        connection
            .initiate_response(status, None, &headers[..count])
            .await?;
        connection.complete().await
    })
    .await
    .unwrap_or(Err(Error::IncompleteBody))
}

/// Starts the response and sends all outgoing blocks to the client.
async fn send_blocks(
    connection: &mut HttpConnection<'_, '_, '_>,
    outgoing: &mut UnboundedReceiver<OutgoingBlock>,
) -> HttpResult<()> {
    let [origin, methods, headers] = CORS_HEADERS;
    connection
        .initiate_response(
            200,
            None,
            &[
                origin,
                methods,
                headers,
                ("content-type", "application/datex"),
                ("x-content-type-options", "nosniff"),
                ("cache-control", "no-cache"),
                ("x-accel-buffering", "no"),
                CONNECTION_CLOSE,
            ],
        )
        .await?;

    let (mut reader, mut writer) = connection.unbind()?.split();
    let mut buffer = [0u8; 16];
    loop {
        match select(reader.read(&mut buffer), outgoing.next()).await {
            Either::First(Ok(0) | Err(_)) => {
                info!("HTTP client disconnected");
                return Ok(());
            }
            Either::First(Ok(_)) => {}
            Either::Second(Some((block, sent))) => {
                writer.write_all(&block).await.map_err(Error::Io)?;
                let _ = sent.send(());
            }
            Either::Second(None) => return Ok(()),
        }
    }
}

fn create_stream_socket(
    mut incoming: UnboundedReceiver<Vec<u8>>,
    outgoing: UnboundedSender<OutgoingBlock>,
) -> SocketConfiguration {
    SocketConfiguration::new_in_out(
        SocketProperties::new(InterfaceDirection::InOut, 1),
        async gen move {
            while let Some(block) = incoming.next().await {
                yield Ok(block);
            }
        },
        SendCallback::new_async(move |block: Vec<u8>| {
            let mut outgoing = outgoing.clone();
            async move {
                let block = Rc::new(block);
                let (sender, sent) = oneshot::channel();
                if outgoing.start_send((block.clone(), sender)).is_ok()
                    && sent.await.is_ok()
                {
                    return Ok(SendSuccess::Sent);
                }
                warn!("HTTP response send error: client disconnected");
                Err(SendFailure::new(Rc::unwrap_or_clone(block)))
            }
        }),
    )
}

async fn close_socket(socket: &mut TcpSocket<'_>) {
    socket.close();
    let _ = with_timeout(CLOSE_TIMEOUT, async {
        let _ = socket.flush().await;
        let mut buffer = [0u8; 64];
        while matches!(socket.read(&mut buffer).await, Ok(1..)) {}
    })
    .await;
    socket.abort();
    let _ = with_timeout(CLOSE_TIMEOUT, socket.flush()).await;
}

#[derive(Datex, Clone)]
#[datex(structural)]
pub struct HTTPServerInterfaceSetupDataEmbedded(
    pub HTTPServerInterfaceSetupData,
);
impl Deref for HTTPServerInterfaceSetupDataEmbedded {
    type Target = HTTPServerInterfaceSetupData;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl HTTPServerInterfaceSetupDataEmbedded {
    async fn create_interface(
        self,
    ) -> Result<ComInterfaceConfiguration, ComInterfaceCreateError> {
        let stack = unsafe { GLOBAL_STATE.as_ref() }
            .ok_or_else(|| {
                ComInterfaceCreateError::invalid_setup_data(
                    "http-server cannot be created via factory, missing global state",
                )
            })?
            .stack;

        let address = SocketAddr::from_str(&self.bind_address)
            .map_err(ComInterfaceCreateError::invalid_setup_data)?;
        let endpoint = IpListenEndpoint {
            addr: match address.ip() {
                IpAddr::V4(ip) if ip.is_unspecified() => None,
                IpAddr::V4(ip) => Some(ip.into()),
                // embassy-net is built with proto-ipv4 only
                IpAddr::V6(_) => {
                    return Err(ComInterfaceCreateError::invalid_setup_data(
                        "http-server: IPv6 is not supported",
                    ));
                }
            },
            port: address.port(),
        };
        if endpoint.port == 0 {
            return Err(ComInterfaceCreateError::invalid_setup_data(
                "http-server: port must not be 0",
            ));
        }

        Ok(ComInterfaceConfiguration::new_multi_socket(
            ComInterfaceProperties {
                name: Some(address.to_string()),
                connectable_interfaces:
                    HTTPServerInterfaceSetupData::get_clients_setup_data(
                        self.0.accept_addresses,
                    )?,
                ..Self::get_default_properties()
            },
            async gen move {
                let (sender, mut new_sockets) = create_unbounded_channel();
                let server = HttpServer {
                    stack,
                    listen_endpoint: endpoint,
                    new_sockets: RefCell::new(sender),
                    sessions: RefCell::default(),
                    stream_count: Cell::new(0),
                };
                info!("HTTP server listening on {address}");

                let mut connections = pin!(join_array::<_, MAX_CONNECTIONS>(
                    core::array::from_fn(|_| {
                        Box::pin(server.serve_connections())
                    })
                ));
                while let Either::Second(Some(socket)) =
                    select(connections.as_mut(), new_sockets.next()).await
                {
                    yield Ok(socket);
                }
            },
        ))
    }
}

impl ComInterfaceAsyncFactory for HTTPServerInterfaceSetupDataEmbedded {
    fn create_interface(self) -> ComInterfaceAsyncFactoryResult {
        Box::pin(self.create_interface())
    }

    fn get_default_properties() -> ComInterfaceProperties {
        HTTPServerInterfaceSetupData::get_default_properties()
    }
}
