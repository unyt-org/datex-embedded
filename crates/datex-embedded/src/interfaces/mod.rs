#[cfg(feature = "tcp-client")]
pub mod tcp_client_interface_embedded;
#[cfg(feature = "websocket-client")]
pub mod websocket_client_interface_embedded;
#[cfg(feature = "websocket-client")]
pub mod websocket_client_protocol;
#[cfg(feature = "serial-device")]
pub mod serial_device_interface;
