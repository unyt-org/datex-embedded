use alloc::{rc::Rc, string::String};
use core::fmt::Debug;
use datex_core::{network::com_hub::ComHub, runtime::Runtime};
use embassy_executor::Spawner;
use embassy_net::Stack;
use log::warn;
use sntpc::NtpTimestampGenerator;

use embassy_time::Duration;

use crate::setup::{network::wait_for_ip, network_time::get_network_time};

/// How long startup waits for an IP before continuing without network time.
const NETWORK_WAIT_TIMEOUT: Duration = Duration::from_secs(120);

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
    pub apn: String,
}

pub trait WifiInitializer {
    #[cfg(feature = "wifi")]
    /// Initializes a new wifi connection with the provided credentials
    async fn init_wifi_stack(
        self,
        spawner: &Spawner,
        credentials: WifiCredentials,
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
                            .init_wifi_stack(&spawner, wifi_credentials)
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

        // 2. wait for IP
        let current_time_us = Self::get_time_once_online(
            setup_initializer.get_timestamp_generator(),
            &[maybe_wifi_stack, maybe_cellular_stack],
        )
        .await;

        // set current time
        setup_initializer.set_current_time(current_time_us).await;

        // register com interface factories
        setup_initializer.register_com_interface_factories(
            maybe_wifi_stack.clone(),
            maybe_cellular_stack,
            runtime.com_hub(),
        );

        CommonContext {
            stack: maybe_wifi_stack,
            spawner,
        }
    }

    /// Waits  for IP with timeout before getting time
    async fn get_time_once_online(
        timestamp_generator: impl NtpTimestampGenerator + Copy,
        stacks: &[Option<Stack<'static>>],
    ) -> u64 {
        if stacks.iter().all(Option::is_none) {
            return 0; // no network enabled
        }
        let Some(stack) = wait_for_ip(stacks, NETWORK_WAIT_TIMEOUT).await else {
            warn!("no network got an IP, continuing without network time");
            return 0;
        };
        get_network_time(stack, timestamp_generator)
            .await
            .unwrap_or_else(|| {
                warn!("could not get network time, continuing without it");
                0
            })
    }
}
