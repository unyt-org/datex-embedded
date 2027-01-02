use alloc::{rc::Rc, string::{String, ToString}};
use core::fmt::Debug;
use datex_core::{network::com_hub::ComHub, runtime::Runtime};
use embassy_executor::Spawner;
use embassy_net::Stack;
use log::{info, warn};
use sntpc::NtpTimestampGenerator;
use esp_hal::peripherals::USB_DEVICE;
use embassy_time::Timer;

use crate::setup::{
    network::wait_for_ip,
    network_time::{cellular_network_time_now, get_network_time},
};

/// Upper bound for the pause between NTP retry rounds during startup.
const NTP_RETRY_MAX_SECS: u64 = 30;

pub struct CommonContext {
    pub spawner: Spawner,
    pub stack: Option<Stack<'static>>,
}

impl Debug for CommonContext {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("CommonContext").finish()
    }
}

#[derive(Debug, Clone)]
pub struct WifiCredentials {
    pub ssid: String,
    pub password: String,
    pub auth_method: Option<String>,
}

#[derive(Debug, Clone)]
pub struct CellularConfig {
    pub uart: u8,
    pub rx_pin: u8,
    pub tx_pin: u8,
    /// RTS/CTS pins for hardware flow control
    pub rts_pin: Option<u8>,
    pub cts_pin: Option<u8>,
    /// Baud rate for the modem link, None = 921600 with flow control, 115200 without flow control
    pub baud: Option<u32>,
    pub apn: String,
}

pub trait WifiInitializer {
    #[cfg(feature = "wifi")]
    /// Initializes a new wifi connection with the provided credentials
    async fn init_wifi_stack(
        self,
        spawner: &Spawner,
        credentials: WifiCredentials,
        endpoint_hostname: String,
    ) -> Stack<'static>;
}

pub trait CellularInitializer {
    #[cfg(feature = "cellular")]
    /// Initializes a new cellular connection with the provided pins
    async fn init_cellular_stack(
        self,
        spawner: &Spawner,
        pins: CellularConfig,
    ) -> Stack<'static>;
}


/// The SetupInitializer trait defines the interface for initializing the com interface
/// factories and the setting the current global time.
pub trait SetupInitializer {
    /// Register all available com interface factories,
    /// passing the wifi and cellular stacks if available
    fn register_com_interface_factories(
        &self,
        wifi_stack: Option<Stack<'static>>,
        cell_stack: Option<Stack<'static>>,
        usb_device: USB_DEVICE<'static>,
        com_hub: Rc<ComHub>,
    );

    /// Returns a timestamp generator that can be used to generate timestamps for the current platform
    fn get_timestamp_generator(&self) -> impl NtpTimestampGenerator + Copy;

    /// Initializes the DATEX global context using the provided current time
    async fn set_current_time(&self, current_time: u64);
}

pub struct GlobalInitializer;

/// The GlobalInitializer can be used to initialize a new DATEX runtime on an embedded target.
/// The trait can be implemented for different embedded targets.
/// It provides an interface for the Wifi stack and other hardware-related interfaces
impl GlobalInitializer {
    /// Initializes a new DATEX runtime instance, running the base initialization before
    /// If wifi_credentials are provided:
    /// - the Wifi stack will be initialized
    /// - the current network time will be set
    /// - The Wifi stack will be returned
    pub async fn init_datex_runtime(
        runtime: Runtime,
        wifi_credentials: Option<WifiCredentials>,
        cellular_config: Option<CellularConfig>,
        wifi_initializer: impl WifiInitializer,
        cellular_initializer: impl CellularInitializer,
        setup_initializer: impl SetupInitializer,
        spawner: Spawner,
    ) -> CommonContext {
        // 1. start all enabled connections (WIFI/Cellular) (in the background)
        let maybe_wifi_stack = match wifi_credentials {
            Some(wifi_credentials) => {
                #[cfg(feature = "wifi")]
                {
                    Some(
                        wifi_initializer
                            .init_wifi_stack(
                                &spawner,
                                wifi_credentials,
                                runtime.config().name.clone().unwrap_or_else(||runtime.endpoint().to_string())
                            )
                            .await,
                    )
                }
                #[cfg(not(feature = "wifi"))]
                {
                    panic!(
                        "Cannot initialize DATEX runtime with WIFI, 'wifi' feature is disabled"
                    )
                }
            }
            None => None,
        };

        let maybe_cellular_stack = match cellular_config {
            Some(sim7080_config) => {
                #[cfg(feature = "cellular")]
                {
                    Some(
                        cellular_initializer
                            .init_cellular_stack(&spawner, sim7080_config)
                            .await,
                    )
                }
                #[cfg(not(feature = "cellular"))]
                {
                    panic!(
                        "Cannot initialize DATEX runtime with Cellular, 'cellular' feature is disabled"
                    )
                }
            }
            None => None,
        };

        // 2. if any link is configured, the runtime only starts once a link
        //    is online with an IP AND the network time was fetched over it.
        let current_time_us = Self::wait_until_online_with_time(
            setup_initializer.get_timestamp_generator(),
            &[maybe_wifi_stack, maybe_cellular_stack],
        )
        .await;

        // set current time
        setup_initializer.set_current_time(current_time_us).await;

        // TODO: don't steal, propagate from peripherals
        let usb_device = unsafe { USB_DEVICE::steal() };

        // register com interface factories
        setup_initializer.register_com_interface_factories(
            maybe_wifi_stack.clone(),
            maybe_cellular_stack,
            usb_device,
            runtime.com_hub(),
        );

        CommonContext {
            stack: maybe_wifi_stack,
            spawner,
        }
    }

    /// If no link is configured, returns 0 immediately (offline runtime).
    /// Otherwise blocks until one of the stacks (WiFi preferred) has an IP and
    /// the network time could be fetched over it.
    async fn wait_until_online_with_time(
        timestamp_generator: impl NtpTimestampGenerator + Copy,
        stacks: &[Option<Stack<'static>>],
    ) -> u64 {
        let mut round: u64 = 0;
        loop {
            let Some(stack) = wait_for_ip(stacks).await else {
                info!("no network link configured, starting runtime offline");
                return 0;
            };

            let wifi_up = stacks.first().copied().flatten().is_some_and(|wifi| wifi.config_v4().is_some());
            if !wifi_up && let Some(time_us) = cellular_network_time_now() {
                info!("using cellular network time from the modem, network is ready");
                return time_us;
            }

            if let Some(time_us) = get_network_time(stack, timestamp_generator).await {
                info!("network time synced, network is ready");
                return time_us;
            }

            round += 1;
            let pause = (5 * round).min(NTP_RETRY_MAX_SECS);
            warn!("could not get network time (round {round}), retrying in {pause}s");
            Timer::after_secs(pause).await;
        }
    }
}
