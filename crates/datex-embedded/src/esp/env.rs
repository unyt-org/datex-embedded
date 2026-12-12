use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use datex_core::indexmap::IndexMap;
use datex_core::random::RandomState;
use datex_core::vault::{VaultImpl, Vault};
use crate::setup::global_initializer::{CellularConfig, WifiCredentials};
use itertools::Itertools;

const ENDPOINT_LOCAL: &str = "@@local";

/// Loads the env from the DATEX vault, if already initialized.
/// If not already initialized, or if ENV_OVERRIDE is set, use initial_env and store it in the vault.
/// If vault_location is None, does not store anything and just returns the initial env
pub fn load_env_from_vault(
    vault_location: Option<String>,
    initial_env: Vec<(String, String)>
) -> IndexMap<String, String, RandomState> {

    let vault = vault_location
        .as_ref()
        .map(|vault_location| VaultImpl::new(vault_location));

    if let Some(vault) = vault {
        let has_override = initial_env.iter().any(|(k, v)| k == "ENV_OVERRIDE" && v == "1");

        let is_initialized = vault.get(ENDPOINT_LOCAL, "_env_initialized").is_some();

        // store env in vault (initially)
        if has_override || !is_initialized {
            store_env_in_vault(
                vault,
                initial_env,
            )
        }
        // get from vault
        else {
            let keys = vault.get(ENDPOINT_LOCAL, "_env_keys");
            if let Some(keys) = keys {
                let mut env = IndexMap::default();
                let keys = keys.split(',');
                for key in keys {
                    if let Some(val) = vault.get(ENDPOINT_LOCAL, key) {
                        env.insert(key.to_string(), val);
                    }
                    // invalid state, store new
                    else {
                        return store_env_in_vault(
                            vault,
                            initial_env,
                        )
                    }
                }
                env
            }
            // if keys not found, store again
            else {
                store_env_in_vault(
                    vault,
                    initial_env,
                )
            }
        }
    }
    // skip vault
    else {
        IndexMap::from_iter(initial_env.into_iter())
    }
}

/// Adds a new env entry to the vault or updates an existing one.
/// The env is only reloaded after a reboot
pub fn set_env_entry(
    vault_location: &str,
    key: &str,
    value: &str
) {
    let vault = VaultImpl::new(vault_location);

    // update keys
    let keys = vault.get(ENDPOINT_LOCAL, "_env_keys");
    let keys = if let Some(keys) = keys {
        let existing_keys = keys.split(',').collect::<Vec<_>>();
        if !existing_keys.contains(&key) {
            let mut new_keys = existing_keys.clone();
            new_keys.push(key);
            new_keys.join(",")
        } else {
            keys
        }
    } else {
        key.to_string()
    };
    vault.store(ENDPOINT_LOCAL, "_env_keys", &keys);

    // store actual value
    vault.store(ENDPOINT_LOCAL, &format!("_env_entry_{}", key), value);
}

/// Deletes an env entry from the vault.
/// The env is only reloaded after a reboot
pub fn delete_env_entry(
    vault_location: &str,
    key: &str,
) {
    let vault = VaultImpl::new(vault_location);

    // update keys
    let keys = vault.get(ENDPOINT_LOCAL, "_env_keys");
    if let Some(keys) = keys {
        let keys = keys.split(',').collect::<Vec<_>>();
        let keys = keys.into_iter().filter(|k| *k != key).collect::<Vec<_>>().join(",");
        vault.store(ENDPOINT_LOCAL, "_env_keys", &keys);
    }

    vault.delete(ENDPOINT_LOCAL, &format!("_env_entry_{}", key));
}

pub fn store_env_in_vault(
    vault: VaultImpl,
    initial_env: Vec<(String, String)>
) -> IndexMap<String, String, RandomState> {
    let env = IndexMap::from_iter(initial_env.into_iter());
    let keys_joined = env.keys().join(",");
    vault.store(ENDPOINT_LOCAL, "_env_keys", &keys_joined);
    for (k, v) in env.iter() {
        vault.store(ENDPOINT_LOCAL, &format!("_env_entry_{}", k), v);
    }
    env
}
pub fn get_wifi_credentials_from_env(
    env: &IndexMap<String, String, RandomState>,
) -> Option<WifiCredentials> {
    let ssid = env.get("WIFI_SSID").cloned();
    let password = env.get("WIFI_PASSWORD").cloned();
    let auth_method = env.get("WIFI_AUTH_METHOD").cloned();
    if let Some(ssid) = ssid
        && let Some(password) = password
    {
        Some(WifiCredentials{
            password,
            ssid,
            auth_method,
        })
    }
    else {
        None
    }
}
pub fn get_cellular_config_from_env(
    env: &IndexMap<String, String, RandomState>,
) -> Option<CellularConfig> {
    let uart = env.get("CELLULAR_SIM7080_UART");
    let tx_pin = env.get("CELLULAR_SIM7080_TX_PIN");
    let rx_pin = env.get("CELLULAR_SIM7080_RX_PIN");
    let apn = env.get("CELLULAR_APN").cloned();
    let uart = uart.map(|s| s.parse::<u8>().expect("CELLULAR_SIM7080_UART must be a valid u8"));
    let tx_pin = tx_pin.map(|s| s.parse::<u8>().expect("CELLULAR_SIM7080_TX_PIN must be a valid u8"));
    let rx_pin = rx_pin.map(|s| s.parse::<u8>().expect("CELLULAR_SIM7080_RX_PIN must be a valid u8"));
    // if one of the env variables is missing, we consider the cellular config as not provided
    if let (Some(uart), Some(tx_pin), Some(rx_pin), Some(apn)) = (uart, tx_pin, rx_pin, &apn) {
        return Some(CellularConfig {
            uart,
            rx_pin,
            tx_pin,
            apn: apn.clone(),
        });
    }
    else if uart.is_some() || tx_pin.is_some() || rx_pin.is_some() || apn.is_some() {
        panic!("If one of the cellular config env variables is provided, all of them must be provided: CELLULAR_SIM7080_UART, CELLULAR_SIM7080_TX_PIN, CELLULAR_SIM7080_RX_PIN, CELLULAR_APN");
    }
    None
}