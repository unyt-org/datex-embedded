use alloc::string::String;
use alloc::vec::Vec;
use datex_core::runtime::CustomRuntimeInfo;

pub mod global_initializer;
pub mod network;
pub mod network_time;
use crate::alloc::string::ToString;


/// Returns device specific runtime information for the embedded target.
pub fn custom_runtime_info(
    vault_location: Option<String>,
    initial_env: Vec<(String, String)>,
) -> CustomRuntimeInfo {
    let env = {
        #[cfg(feature = "esp_shared")]
        {
            crate::esp::env::load_env_from_vault(
                vault_location,
                initial_env,
            )
        }
        #[cfg(not(feature = "esp_shared"))]
        {
            IndexMap::default()
        }
    };

    CustomRuntimeInfo {
        device_type: Some(esp_hal::chip!().to_string()),
        other_versions: Default::default(),
        env,
    }
}