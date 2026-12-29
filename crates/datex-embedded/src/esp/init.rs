use alloc::boxed::Box;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use datex_core::indexmap::IndexMap;
use datex_core::random::RandomState;
use crate::{
    esp::{
        context::{Esp32Context},
        global_initializer::{EspSetupInitializer, EspWifiInitializer, EspCellularInitializer},
    },
    setup::global_initializer::{GlobalInitializer},
};
use datex_core::runtime::{RuntimeStats, HeapStats, Runtime};
pub use datex_impls_esp32::vault::init_flash;
use embassy_executor::Spawner;
use esp_hal::{
    peripherals::Peripherals,
    rtc_cntl::Rtc,
};
use super::env::{get_wifi_credentials_from_env, get_cellular_config_from_env};
use crate::setup::global_initializer::CellularConfig;

/// Connects to wifi with the provided credentials and
/// initializes a new DATEX runtime with the provided config
pub async fn init_runtime(
    spawner: Spawner,
    peripherals: Peripherals,
    runtime: Runtime,
) -> Esp32Context {
    runtime.set_stats_provider(get_stats);

    let wifi_credentials = get_wifi_credentials_from_env(runtime.env());
    let cellular_config = get_cellular_config_from_env(runtime.env());

    let common_context = GlobalInitializer::init_datex_runtime(
        runtime.clone(),
        wifi_credentials,
        cellular_config,
        EspWifiInitializer {
            // NOTE: this cloned instance is safe to use, but later access
            // by the user via the peripherals is not allowed
            wifi: unsafe {peripherals.WIFI.clone_unchecked()},
        },
        EspCellularInitializer,
        EspSetupInitializer {
            // NOTE: this cloned instance is safe to use, but later access
            // by the user via the peripherals is not allowed
            rtc: Rtc::new(unsafe {peripherals.LPWR.clone_unchecked()}),
        },
        spawner,
    )
    .await;
    let common_context = Rc::new(common_context);

    runtime.set_target_context(Box::new(common_context.clone()));
    
    Esp32Context {
        peripherals,
        common: common_context,
    }
}


pub fn get_stats() -> RuntimeStats {
    let heap_stats = esp_alloc::HEAP.stats();

    RuntimeStats {
        heap: Some(HeapStats {
            total: heap_stats.size,
            used: heap_stats.current_usage,
            max_used: heap_stats.max_usage,
        }),
    }
}