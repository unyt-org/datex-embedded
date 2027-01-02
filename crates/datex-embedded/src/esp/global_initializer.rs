use crate::{
    esp::timestamp_generator::TimestampGenerator,
    setup::global_initializer::{
        SetupInitializer, WifiCredentials, WifiInitializer,
    },
};
use alloc::rc::Rc;
use datex_core::network::com_hub::ComHub;
use embassy_executor::Spawner;
use embassy_net::Stack;
use esp_hal::{peripherals, rtc_cntl::Rtc};
use sntpc::NtpTimestampGenerator;
use crate::setup::global_initializer::{CellularConfig, CellularInitializer};
use esp_hal::{gpio::AnyPin, rng::Rng};
use alloc::string::String;
use crate::interfaces::serial_device_interface::SerialDeviceInterfaceEmbeddedGlobalState;
use esp_hal::peripherals::USB_DEVICE;

pub struct EspSetupInitializer {
    pub rtc: Rtc<'static>,
}

pub struct EspCellularInitializer;
impl CellularInitializer for EspCellularInitializer {
    #[cfg(feature = "cellular")]
    async fn init_cellular_stack(
        self,
        spawner: &Spawner,
        config: CellularConfig,
    ) -> Stack<'static> {
        use crate::esp::cellular::start_cellular;

        // SAFETY: numbers come from the build config and must not be used by other drivers!
        let tx = unsafe { AnyPin::steal(config.tx_pin) };
        let rx = unsafe { AnyPin::steal(config.rx_pin) };
        let flow_pins = match (config.rts_pin, config.cts_pin) {
            (Some(rts), Some(cts)) => Some(unsafe { (AnyPin::steal(rts), AnyPin::steal(cts)) }),
            _ => None,
        };
        
        let baud = config.baud.unwrap_or(if flow_pins.is_some() {
            crate::esp::cellular::DEFAULT_FLOW_CONTROL_BAUD
        } else {
            crate::esp::cellular::DEFAULT_BAUD
        });
        let apn: &'static str = config.apn.leak();

        let rng = Rng::new();
        let seed = (rng.random() as u64) << 32 | rng.random() as u64;

        // FIXME: handle other uarts
        match config.uart {
            // 0 => start_cellular(spawner, unsafe { esp_hal::peripherals::UART0::steal() }, tx, rx, apn, seed),
            1 => start_cellular(
                spawner,
                unsafe { esp_hal::peripherals::UART1::steal() },
                tx,
                rx,
                flow_pins,
                baud,
                apn,
                seed,
            ),
            // #[cfg(any(feature = "target_esp32", feature = "target_esp32s3"))]
            // 2 => start_cellular(spawner, unsafe { esp_hal::peripherals::UART2::steal() }, tx, rx, apn, seed),
            n => panic!("cellular: UART{n} does not exist on this chip"),
        }
    }
}
pub struct EspWifiInitializer {
    pub wifi: peripherals::WIFI<'static>,
}

impl WifiInitializer for EspWifiInitializer {
    #[cfg(feature = "wifi")]
    async fn init_wifi_stack(
        self,
        spawner: &Spawner,
        credentials: WifiCredentials,
        endpoint_hostname: String,
    ) -> Stack<'static> {
        crate::esp::wifi::init_wifi_stack(spawner, self.wifi, credentials, endpoint_hostname).await
    }
}

impl SetupInitializer for EspSetupInitializer {
    fn register_com_interface_factories(
        &self,
        #[allow(unused_variables)]
        wifi_stack: Option<Stack<'static>>,
        #[allow(unused_variables)]
        cell_stack: Option<Stack<'static>>,
        #[allow(unused_variables)]
        usb_device: USB_DEVICE<'static>,
        #[allow(unused_variables)]
        com_hub: Rc<ComHub>,
    ) {
        #[cfg(feature = "websocket-client")]
        {
            use crate::interfaces::websocket_client_interface_embedded::{
                WebSocketClientInterfaceEmbeddedGlobalState,
                WebSocketClientInterfaceSetupDataEmbedded,
            };
            if let Some(wifi_stack) = wifi_stack {
                use esp_hal::rng::Rng;

                WebSocketClientInterfaceEmbeddedGlobalState::set_global_state(
                    WebSocketClientInterfaceEmbeddedGlobalState {
                        stack: wifi_stack.clone(),
                        rng: Rc::new(Rng::new()),
                    },
                );
                com_hub.register_async_interface_factory::<WebSocketClientInterfaceSetupDataEmbedded>();
            }
        }
        #[cfg(feature = "tcp-client")]
        {
            use crate::interfaces::tcp_client_interface_embedded::{
                TCPClientInterfaceSetupDataEmbedded,
                TcpClientInterfaceEmbeddedGlobalState,
            };

            use esp_hal::rng::Rng;

            TcpClientInterfaceEmbeddedGlobalState::set_global_state(
                TcpClientInterfaceEmbeddedGlobalState {
                    wifi_stack,
                    cell_stack,
                    rng: Rc::new(Rng::new()),
                },
            );
            com_hub.register_async_interface_factory::<TCPClientInterfaceSetupDataEmbedded>();
        }

        #[cfg(feature = "http-server")]
        {
            use crate::interfaces::http_server_interface_embedded::{
                HTTPServerInterfaceSetupDataEmbedded,
                HttpServerInterfaceEmbeddedGlobalState,
            };
            if let Some(stack) = wifi_stack {
                HttpServerInterfaceEmbeddedGlobalState::set_global_state(
                    HttpServerInterfaceEmbeddedGlobalState { stack },
                );
                com_hub.register_async_interface_factory::<HTTPServerInterfaceSetupDataEmbedded>();
            }
        }

        #[cfg(feature = "serial-device")]
        {
            use crate::interfaces::serial_device_interface::{SerialDeviceInterfaceSetupDataEmbedded, SerialDeviceInterfaceEmbeddedGlobalState};

            SerialDeviceInterfaceEmbeddedGlobalState::set_global_state(
                SerialDeviceInterfaceEmbeddedGlobalState {
                    usb_device,
                }
            );

            com_hub.register_async_interface_factory::<SerialDeviceInterfaceSetupDataEmbedded>();
        }
    }

    async fn set_current_time(&self, current_time_us: u64) {
        self.rtc.set_current_time_us(current_time_us);
    }

    fn get_timestamp_generator(&self) -> impl NtpTimestampGenerator + Copy {
        TimestampGenerator::new(&self.rtc)
    }
}
