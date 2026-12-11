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

pub struct EspSetupInitializer {
    pub rtc: Rtc<'static>,
}

pub struct EspCellularInitializer;
impl CellularInitializer for EspCellularInitializer {
    #[cfg(feature = "cellular")]
    fn init_cellular(
        &self,
        spawner: &Spawner,
        config: CellularConfig,
    ) -> Stack<'static> {
        crate::esp::cellular::start_cellular(
            spawner,
            config.uart,
            config.tx,
            config.rx,
            config.apn,
            seed(),
        )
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
    ) -> Stack<'static> {
        crate::esp::wifi::init_wifi_stack(spawner, self.wifi, credentials).await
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
    }

    async fn set_current_time(&self, current_time_us: u64) {
        self.rtc.set_current_time_us(current_time_us);
    }

    fn get_timestamp_generator(&self) -> impl NtpTimestampGenerator + Copy {
        TimestampGenerator::new(&self.rtc)
    }
}
