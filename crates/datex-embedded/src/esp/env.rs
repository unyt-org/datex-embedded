use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use datex_core::indexmap::IndexMap;
use datex_core::random::RandomState;
use datex_core::vault::{VaultImpl, Vault};
use crate::setup::global_initializer::{CellularConfig, WifiCredentials};
use itertools::Itertools;

const ENDPOINT_LOCAL: &str = "@@local";
const ENV_INITIALIZED_KEY: &str = "_env_initialized";
const ENV_KEYS_KEY: &str = "_env_keys";
const ENV_OVERRIDE: &str = "ENV_OVERRIDE";

/// Vault key under which the value of env entry `key` is stored
fn entry_key(key: &str) -> String {
    format!("_env_entry_{}", key)
}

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

    let Some(vault) = vault else {
        // skip vault
        return IndexMap::from_iter(initial_env);
    };

    let has_override = initial_env.iter().any(|(k, v)| k == ENV_OVERRIDE && v == "1");
    let is_initialized = vault.get(ENDPOINT_LOCAL, ENV_INITIALIZED_KEY).is_some();

    if has_override || !is_initialized {
        log::info!(
            "env: storing build env in vault ({})",
            if has_override { "ENV_OVERRIDE=1" } else { "first boot" }
        );
        return store_env_in_vault(vault, initial_env);
    }

    match read_env_from_vault(&vault) {
        Some(env) => {
            log::info!("env: loaded {} entries from vault", env.len());
            env
        }
        // inconsistent vault content: start over with the build env
        None => {
            log::warn!("env: vault content incomplete, storing build env again");
            store_env_in_vault(vault, initial_env)
        }
    }
}

/// Reads all env entries listed in `_env_keys`. None if an entry is missing.
fn read_env_from_vault(vault: &VaultImpl) -> Option<IndexMap<String, String, RandomState>> {
    let keys = vault.get(ENDPOINT_LOCAL, ENV_KEYS_KEY)?;
    let mut env = IndexMap::default();
    for key in keys.split(',').filter(|k| !k.is_empty()) {
        let value = vault.get(ENDPOINT_LOCAL, &entry_key(key))?;
        env.insert(key.to_string(), value);
    }
    Some(env)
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
    let keys = vault.get(ENDPOINT_LOCAL, ENV_KEYS_KEY);
    let keys = if let Some(keys) = keys.filter(|k| !k.is_empty()) {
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
    vault.store(ENDPOINT_LOCAL, ENV_KEYS_KEY, &keys);

    // store actual value
    vault.store(ENDPOINT_LOCAL, &entry_key(key), value);
}

/// Deletes an env entry from the vault.
/// The env is only reloaded after a reboot
pub fn delete_env_entry(
    vault_location: &str,
    key: &str,
) {
    let vault = VaultImpl::new(vault_location);

    // update keys
    let keys = vault.get(ENDPOINT_LOCAL, ENV_KEYS_KEY);
    if let Some(keys) = keys {
        let keys = keys.split(',').filter(|k| !k.is_empty() && *k != key).join(",");
        vault.store(ENDPOINT_LOCAL, ENV_KEYS_KEY, &keys);
    }

    vault.delete(ENDPOINT_LOCAL, &entry_key(key));
}

pub fn store_env_in_vault(
    vault: VaultImpl,
    initial_env: Vec<(String, String)>
) -> IndexMap<String, String, RandomState> {
    // get ENV_OVERRIDE from build-time env
    let env: IndexMap<String, String, RandomState> = IndexMap::from_iter(
        initial_env.into_iter().filter(|(k, _)| k != ENV_OVERRIDE),
    );
    // remove entries of the previous env that no longer exist
    if let Some(old_keys) = vault.get(ENDPOINT_LOCAL, ENV_KEYS_KEY) {
        for old in old_keys.split(',').filter(|k| !k.is_empty() && !env.contains_key(*k)) {
            vault.delete(ENDPOINT_LOCAL, &entry_key(old));
        }
    }
    for (k, v) in env.iter() {
        vault.store(ENDPOINT_LOCAL, &entry_key(k), v);
    }
    vault.store(ENDPOINT_LOCAL, ENV_KEYS_KEY, &env.keys().join(","));
    vault.store(ENDPOINT_LOCAL, ENV_INITIALIZED_KEY, "1");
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
    let rts_pin = env
        .get("CELLULAR_SIM7080_RTS_PIN")
        .map(|s| s.parse::<u8>().expect("CELLULAR_SIM7080_RTS_PIN must be a valid u8"));
    let cts_pin = env
        .get("CELLULAR_SIM7080_CTS_PIN")
        .map(|s| s.parse::<u8>().expect("CELLULAR_SIM7080_CTS_PIN must be a valid u8"));
    if rts_pin.is_some() != cts_pin.is_some() {
        panic!("CELLULAR_SIM7080_RTS_PIN and CELLULAR_SIM7080_CTS_PIN must be set together");
    }
    let baud = env
        .get("CELLULAR_SIM7080_BAUD")
        .map(|s| s.parse::<u32>().expect("CELLULAR_SIM7080_BAUD must be a valid u32"));
    // if one of the env variables is missing, we consider the cellular config as not provided
    if let (Some(uart), Some(tx_pin), Some(rx_pin), Some(apn)) = (uart, tx_pin, rx_pin, &apn) {
        return Some(CellularConfig {
            uart,
            rx_pin,
            tx_pin,
            rts_pin,
            cts_pin,
            baud,
            apn: apn.clone(),
        });
    }
    else if uart.is_some() || tx_pin.is_some() || rx_pin.is_some() || apn.is_some() {
        panic!("If one of the cellular config env variables is provided, all of them must be provided: CELLULAR_SIM7080_UART, CELLULAR_SIM7080_TX_PIN, CELLULAR_SIM7080_RX_PIN, CELLULAR_APN");
    }
    None
}