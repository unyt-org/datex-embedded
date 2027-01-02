use crate::setup::global_initializer::{WifiCredentials, WifiInitializer};
use embassy_executor::Spawner;
use embassy_net::{Runner, Stack, StackResources};
use embassy_time::{Duration, Timer};
use esp_hal::{peripherals, rng::Rng};
use esp_radio::wifi::{
    AuthenticationMethodConfig, Config, ControllerConfig, Interface, Password, Ssid,
    WifiController, sta::StationConfig,
};
use log::{error, info};
use super::global_initializer::EspWifiInitializer;
use alloc::string::String;

// When you are okay with using a nightly compiler it's better to use https://docs.rs/static_cell/2.1.0/static_cell/macro.make_static.html
macro_rules! mk_static {
    ($t:ty,$val:expr) => {{
        static STATIC_CELL: static_cell::StaticCell<$t> =
            static_cell::StaticCell::new();
        #[deny(unused_attributes)]
        let x = STATIC_CELL.uninit().write(($val));
        x
    }};
}

/**
  let mut client_config = ClientConfig::default()
                   .with_ssid(credentials.ssid.clone())
                   .with_password(credentials.password.clone());

           match &credentials.auth_method {
               Some(val) => {
                   let auth_method = parse_auth_method(val);
                   match auth_method {
                       Some(auth_method) => {
                           client_config = client_config.with_auth_method(auth_method);
                       },
                       None => {
                           error!("Invalid auth method provided: {val}, defaulting to None");
                           client_config = client_config.with_auth_method(AuthMethod::None);
                       }
                   }
               }
               None => {} // default
           }

           let client_config = ModeConfig::Client(client_config);
           controller.set_config(&client_config).unwrap();
*/

/// Connects to Wifi with the provided credentials and spawns the network tasks
pub async fn init_wifi_stack(
    spawner: &Spawner,
    wifi_peripheral: peripherals::WIFI<'static>,
    credentials: WifiCredentials,
    endpoint_hostname: String,
) -> Stack<'static> {
    let station_config = Config::Station(
        StationConfig::default()
            .with_ssid(
                Ssid::try_from(credentials.ssid.as_str()).expect("Wifi SSID is too long"),
            )
            .with_authentication(get_authentication(&credentials))
    );

    let controller = WifiController::new(
        wifi_peripheral,
        ControllerConfig::default()
            .with_initial_config(station_config)
            // Smaller Wifi buffer pools to free some RAM
            .with_static_rx_buf_num(6)
            .with_dynamic_rx_buf_num(16)
            .with_dynamic_tx_buf_num(16)
            .with_rx_ba_win(4),
    )
    .unwrap();
    info!("Wifi configured and started!");

    let wifi_interface = Interface::station();

    let mut dhcp = embassy_net::DhcpConfig::default();
    dhcp.hostname = Some(
        endpoint_hostname
            .trim_start_matches('@')
            .trim_start_matches('+')
            .chars()
            .take(32)
            .collect(),
    );
    let config = embassy_net::Config::dhcpv4(dhcp);

    let rng = Rng::new();
    let seed = (rng.random() as u64) << 32 | rng.random() as u64;

    // Init network stack
    let (stack, runner) = embassy_net::new(
        wifi_interface,
        config,
        mk_static!(StackResources<16>, StackResources::<16>::new()),
        seed,
    );

    spawner.spawn(connection(controller).unwrap());
    spawner.spawn(net_task(runner).unwrap());

    stack
}

fn get_authentication(credentials: &WifiCredentials) -> AuthenticationMethodConfig {
    if credentials.password.is_empty() {
        return AuthenticationMethodConfig::Open;
    }
    let password = Password::try_from(credentials.password.as_str())
        .expect("Wifi password is too long");

    match credentials.auth_method.as_deref() {
        None | Some("None") => AuthenticationMethodConfig::Wpa(password),
        Some("Wep") => AuthenticationMethodConfig::Wep(password),
        Some("Wpa") => AuthenticationMethodConfig::Wpa(password),
        Some("Wpa2Personal") => AuthenticationMethodConfig::Wpa2Personal(password),
        Some("WpaWpa2Personal") => AuthenticationMethodConfig::WpaWpa2Personal(password),
        Some(val) => {
            error!("Unsupported auth method provided: {val}, using default");
            AuthenticationMethodConfig::Wpa(password)
        }
    }
}

#[embassy_executor::task]
async fn connection(mut controller: WifiController<'static>) {
    loop {
        match controller.connect_async().await {
            Ok(info) => {
                info!("Wifi connected to {:?}", info);

                // wait until we're no longer connected
                let info = controller.wait_for_disconnect_async().await.ok();
                info!("Disconnected: {:?}", info);
            }
            Err(e) => {
                info!("Failed to connect to wifi: {e:?}");
            }
        }

        Timer::after(Duration::from_millis(5000)).await;
    }
}

#[embassy_executor::task]
async fn net_task(mut runner: Runner<'static, Interface>) {
    runner.run().await
}
