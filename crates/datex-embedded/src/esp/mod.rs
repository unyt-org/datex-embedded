pub mod context;
pub mod global_initializer;
pub mod init;
pub mod rng;
pub mod timestamp_generator;
#[cfg(feature = "wifi")]
pub mod wifi;
#[cfg(feature = "cellular")]
pub mod cellular;
pub mod env;

/// Called by esp-backtrace after a panic and auto restarts the esp
#[unsafe(no_mangle)]
pub extern "Rust" fn custom_halt() -> ! {
    esp_println::println!("Panic: resetting device...");
    esp_hal::system::software_reset()
}
