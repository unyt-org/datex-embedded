use esp_idf_hal::peripherals::Peripherals;
use esp_idf_svc::eventloop::EspSystemEventLoop;
use esp_idf_svc::nvs::{EspCustomNvs, EspCustomNvsPartition, EspDefaultNvsPartition};
use esp_idf_svc::wifi::EspWifi;
use gsm::GsmState;
use log::info;
use mqtt::handle_mqtt;
use operation_mode::OperationMode;
use sensors::store::SensorStore;
use std::sync::Mutex;
use std::time::Instant;
use std::{
    sync::Arc,
    thread::{sleep, JoinHandle},
    time::Duration,
};
use wifi::{credentials_manager, KnownNetworks, NetworkStatus, WifiStatus};

mod gsm;
mod sim7080;
mod mqtt;
mod operation_mode;
mod sensors;
mod wifi;

fn main() -> ! {
    // It is necessary to call this function once. Otherwise some patches to the runtime
    // implemented by esp-idf-sys might not link properly. See https://github.com/esp-rs/esp-idf-template/issues/71
    esp_idf_svc::sys::link_patches();

    // Bind the log crate to the ESP Logging facilities
    esp_idf_svc::log::EspLogger::initialize_default();
    let peripherals = Peripherals::take().unwrap();

    let sysloop = EspSystemEventLoop::take().unwrap();
    let nvs = EspDefaultNvsPartition::take().unwrap();
    let wifi_storage_partition = EspCustomNvsPartition::take("storage").unwrap();
    let mut wifi_storage = EspCustomNvs::new(wifi_storage_partition, "storage", true).unwrap();

    let mut wifi = EspWifi::new(peripherals.modem, sysloop.clone(), Some(nvs)).unwrap();

    let sensor_store = Arc::new(SensorStore::default());
    let operaton_mode: Arc<Mutex<OperationMode>> = Default::default();

    sensors::init_sensors(
        peripherals.i2c0,
        peripherals.pins.gpio6.into(), // gpio10 ESP32 RUST; GPIO 6 Supermini
        peripherals.pins.gpio7.into(), // gpio8 ESP32 RUST; GPIO 7 Supermini
        sensor_store.clone(),
        operaton_mode.clone(),
    );

    let networks_status = Arc::new(NetworkStatus::default());
    let known_networks = Arc::new(KnownNetworks::default());
    let gsm_state: Arc<Mutex<GsmState>> = Default::default();
    wifi::credentials_manager::load_credentials(known_networks.clone(), &mut wifi_storage);

    wifi::initialize_wifi(&mut wifi);
    let (_httpserver, _mdns) = wifi::website::start_http_server(
        networks_status.clone(),
        known_networks.clone(),
        sensor_store.clone(),
        gsm_state.clone(),
    )
    .unwrap();

    let mut mqtt_handle: Option<JoinHandle<()>> = None;

    operation_mode::init_status_interface(
        peripherals.pins.gpio8.into(), //PIN8 Supermini, Pin 7 RUST Devboard
        peripherals.pins.gpio9.into(), //
        operaton_mode.clone(),
        networks_status.clone(),
    );

    // gsm::init_gsm(
    //     peripherals.uart1,
    //     peripherals.pins.gpio20.into(),
    //     peripherals.pins.gpio21.into(),
    //     sensor_store.clone(),
    //     gsm_state.clone(),
    // );
    sim7080::init7080(
        peripherals.uart1,
        peripherals.pins.gpio20.into(),
        peripherals.pins.gpio21.into(),
        sensor_store.clone(),
        gsm_state.clone(),
    );
    let mut lastRssi = Instant::now();
    loop {
        let current_status = *networks_status.wifi.lock().unwrap();
        match current_status {
            WifiStatus::NotConnected => {
                // Scan if not connected to a network
                let _ =
                    wifi::scan_networks(&mut wifi, networks_status.clone(), known_networks.clone());
            }
            WifiStatus::Connecting(start) => {
                if let Ok(connected) = wifi::handle_connecting(&mut wifi, networks_status.clone()) {
                    // trying again every 20s of unsuccessful connection attempts. Only if not successful in last iteration
                    if start.elapsed().as_secs() % 20 == 0 && !connected {
                        info!("Trying again to connect!!!!");
                        let _ = wifi.stop();
                        let _ = wifi.start();
                        let _ = wifi.connect();
                    }
                }
                wifi::credentials_manager::persist_credentials(
                    known_networks.clone(),
                    &mut wifi_storage,
                );
            }
            WifiStatus::Connected => {
                let _ = wifi::monitor_status(&mut wifi, networks_status.clone());
                if lastRssi.elapsed().as_secs() > 15 * 60 {
                    let signal_strength = networks_status
                        .available_networks
                        .try_lock()
                        .unwrap()
                        .first()
                        .unwrap()
                        .signal_strength;
                    sensor_store.add_meta_reading(signal_strength);
                    sensor_store.add_connected_sensors_reading();
                    lastRssi = Instant::now();
                }

                if *operaton_mode.lock().unwrap() == OperationMode::Configuring {
                    if let Ok(connected_single) = wifi::drop_access_point(&mut wifi) {
                        if connected_single {
                            *operaton_mode.lock().unwrap() = OperationMode::Operation;
                        }
                    }
                }
            }
            _ => {}
        }

        // If connection via lte is established, drop the wifi connection
        if *gsm_state.lock().unwrap() == GsmState::Connected {
            *operaton_mode.lock().unwrap() = OperationMode::Operation;
            *networks_status.wifi.lock().unwrap() = WifiStatus::Disabled;
            let _ = wifi.stop();
        }

        // Connect to mqtt if the mode is in Operation (So only single client connected)
        // And it has not been previously connected (checking the handle)
        if mqtt_handle.is_none()
            && *operaton_mode.lock().unwrap() == OperationMode::Operation
            && *networks_status.wifi.lock().unwrap() == WifiStatus::Connected
        {
            mqtt_handle = handle_mqtt(&current_status, sensor_store.clone());
        }

        // If the MQTT thread has finished (disconnect or error), clear the handle so it
        // will be restarted on the next loop iteration once WiFi is Connected again.
        if let Some(ref handle) = mqtt_handle {
            if handle.is_finished() {
                info!("MQTT thread finished – will reconnect on next loop iteration.");
                mqtt_handle = None;
            }
        }

        if *operaton_mode.lock().unwrap() == OperationMode::Resetting {
            credentials_manager::reset_all(&mut wifi_storage);
            panic!("We want to reset!");
        }

        // Remove exess readings to not run into memory issues
        sensor_store.clear_readings();

        sleep(Duration::from_secs(10));
    }
}
