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
    clock::CpuClock,
    peripherals::Peripherals,
    ram,
    rtc_cntl::Rtc,
    timer::timg::TimerGroup,
};
use super::env::{get_wifi_credentials_from_env, get_cellular_config_from_env};
use crate::setup::global_initializer::CellularConfig;

const MAX_HEAP_KIB: usize = cfg_select! {
    feature = "target_esp32" => 80,
    feature = "target_esp32s3" => 150,
    feature = "target_esp32c2" => 100,
    feature = "target_esp32c3" => 150,
    _ => 0
};

// TODO: determine actual available heap sizes
const MAX_RECLAMATION_HEAP_KIB: usize = cfg_select! {
    feature = "target_esp32" => 72,
    feature = "target_esp32s3" => 64,
    feature = "target_esp32c2" => 64,
    feature = "target_esp32c3" => 64,
    _ => 0
};

/// Initializes the logger, clocks, heap, etc.
/// Called by the `main` macro once
pub fn init_hardware() -> Peripherals {
    esp_println::logger::init_logger(log::LevelFilter::Info);

    let config = esp_hal::Config::default().with_cpu_clock(CpuClock::max());
    let peripherals = esp_hal::init(config);

    esp_alloc::heap_allocator!(#[ram(reclaimed)] size: MAX_RECLAMATION_HEAP_KIB * 1024);
    esp_alloc::heap_allocator!(size: MAX_HEAP_KIB * 1024); // TODO: more heap? (does not work on esp32 base model)
    // ESP32-C2 and ESP32-C3 have no PSRAM
    #[cfg(any(feature = "target_esp32", feature = "target_esp32s3"))]
    esp_alloc::psram_allocator!(unsafe { peripherals.PSRAM.clone_unchecked() }, esp_hal::psram);

    let timg0 = TimerGroup::new(unsafe { peripherals.TIMG0.clone_unchecked() });
    esp_rtos::start(timg0.timer0);
    init_flash(unsafe { peripherals.FLASH.clone_unchecked() });

    peripherals
}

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
            rtc: Rtc::new(unsafe {peripherals.RTC_TIMER.clone_unchecked()}),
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