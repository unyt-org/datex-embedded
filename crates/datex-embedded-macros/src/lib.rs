#![feature(cfg_select)]

use datex_core::runtime::RuntimeConfig;
use datex_macro_utils::entrypoint::{
    DatexMainInput, ParsedAttributes, datex_main_impl_with_config, get_config,
};
use proc_macro::TokenStream;
use proc_macro2::TokenStream as TokenStream2;
use quote::quote;
use syn::{FnArg, ItemFn, Pat, Signature, parse_macro_input, parse_quote};

const MAX_HEAP_KIB: usize = cfg_select! {
    feature  = "target_esp32" => 80,
    feature  = "target_esp32s3" => 180,
    feature  = "target_esp32c2" => 100,
    feature  = "target_esp32c3" => 180,
    _ => 0
};


// TODO: determine actual available heap sizes
const MAX_RECLAMATION_HEAP_KIB: usize = cfg_select! {
    feature  = "target_esp32" => 72,
    feature  = "target_esp32s3" => 72,
    feature  = "target_esp32c2" => 64,
    feature  = "target_esp32c3" => 64,
    _ => 0
};

#[proc_macro_attribute]
pub fn main(attr: TokenStream, item: TokenStream) -> TokenStream {
    let parsed_attributes = parse_macro_input!(attr as ParsedAttributes);
    let original_function = parse_macro_input!(item as ItemFn);
    let config = get_config(&parsed_attributes);

    let wifi_credentials = config
        .as_ref()
        .and_then(get_wifi_credentials_from_config);

    let cellular_config = config
        .as_ref()
        .and_then(get_cellular_config_from_config);

    let wifi_credentials_quoted = wifi_credentials.map(|(ssid, password, auth_method)| {
        match auth_method {
            Some(auth_method) => {
                quote! {
                    datex_embedded::setup::global_initializer::WifiCredentials { ssid: #ssid.to_string(), password: #password.to_string(), auth_method: Some(#auth_method.to_string()) }
                }
            },
            None => {
                quote! {
                    datex_embedded::setup::global_initializer::WifiCredentials { ssid: #ssid.to_string(), password: #password.to_string(), auth_method: None }
                }
            }
        }
    });

    let cellular_config_quoted = cellular_config.map(|cellular_config_data| {
        let CellularConfigData { uart_pin, tx_pin, rx_pin, apn } = cellular_config_data;
        quote! {
            datex_embedded::setup::global_initializer::CellularConfig {
                uart_pin: #uart_pin,
                tx_pin: #tx_pin,
                rx_pin: #rx_pin,
                apn: #apn.to_string(),
            }
        }
    });

    let context_init_code = get_context_init_code(&original_function.sig);

    let wifi_credentials_quoted_option = match wifi_credentials_quoted {
        Some(wifi_credentials_quoted) => {
            quote! {Some(#wifi_credentials_quoted)}
        }
        None => quote! {None},
    };

    let cellular_config_quoted_option = match cellular_config_quoted {
        Some(cellular_config_quoted) => {
            quote! {Some(#cellular_config_quoted)}
        }
        None => quote! {None},
    };

    let runtime_setup_quoted = quote! {
        // runtime setup
        let esp32_context = datex_embedded::esp::init::init_runtime(
            spawner,
            peripherals,
            #wifi_credentials_quoted_option,
            #cellular_config_quoted_option,
            runtime
        ).await;
    };

    let datex_main = datex_main_impl_with_config(
        DatexMainInput {
            parsed_attributes,
            func: original_function,
            datex_core_namespace: "datex_embedded::core",
            // TODO: outsource to helper functions
            setup: Some(quote! {
                extern crate alloc;
                use alloc::string::ToString;
                use alloc::vec;
                use esp_hal::ram;

                esp_println::logger::init_logger(log::LevelFilter::Info);

                // esp setup
                let config = esp_hal::Config::default().with_cpu_clock(datex_embedded::esp_hal::clock::CpuClock::max());
                let peripherals = esp_hal::init(config);
                datex_embedded::esp_alloc::heap_allocator!(#[ram(reclaimed)] size: #MAX_RECLAMATION_HEAP_KIB * 1024);
                datex_embedded::esp_alloc::heap_allocator!(size: #MAX_HEAP_KIB * 1024); // TODO: more heap? (does not work on esp32 base model)
                let timg0 = esp_hal::timer::timg::TimerGroup::new(unsafe {peripherals.TIMG0.clone_unchecked()});
                let sw_int = esp_hal::interrupt::software::SoftwareInterruptControl::new(unsafe {peripherals.SW_INTERRUPT.clone_unchecked()});
                datex_embedded::esp_rtos::start(timg0.timer0, sw_int.software_interrupt0);
                datex_embedded::esp::init::init_flash(unsafe { peripherals.FLASH.clone_unchecked() });
            }),
            init_scoped: None,
            init_unscoped: Some(runtime_setup_quoted),
            pre_body: Some(context_init_code),
            additional_attributes: vec![
                parse_quote! {#[datex_embedded::esp_rtos::main]},
            ],
            custom_main_inputs: vec![parse_quote! {
                spawner: datex_embedded::Spawner
            }],
            enforce_main_name: true,
            custom_runtime_info: Some(quote! { datex_embedded::setup::custom_runtime_info() }),
        },
        config,
    );

    quote!(
        // #[panic_handler]
        // fn panic(info: &core::panic::PanicInfo) -> ! {
        //     log::error!("panic!: {}", info);
        //
        //     // unsafe: dump call stack using linker symbols (requires `esp-backtrace`)
        //     datex_embedded::esp_backtrace::trace!();
        //
        //     loop {}
        // }
        use datex_embedded::esp_backtrace as _; // install panic handler with backtrace support


        // This creates a default app-descriptor required by the esp-idf bootloader.
        // For more information see: <https://docs.espressif.com/projects/esp-idf/en/stable/esp32/api-reference/system/app_image_format.html#application-description>
        datex_embedded::esp_bootloader_esp_idf::esp_app_desc!();

        // main
        #datex_main
    )
    .into()
}

fn get_wifi_credentials_from_config(
    config: &RuntimeConfig,
) -> Option<(String, String, Option<String>)> {
    config.env.as_ref().and_then(|env| {
        let ssid = env.get("WIFI_SSID");
        let password = env.get("WIFI_PASSWORD");
        let auth_method = env.get("WIFI_AUTH_METHOD").cloned();
        if let Some(ssid) = ssid
            && let Some(password) = password
        {
            return Some((ssid.clone(), password.clone(), auth_method));
        }
        None
    })
}

struct CellularConfigData {
    uart_pin: u8,
    tx_pin: u8,
    rx_pin: u8,
    apn: String,
}

fn get_cellular_config_from_config(
    config: &RuntimeConfig,
) -> Option<CellularConfigData> {
    config.env.as_ref().and_then(|env| {
        let uart_pin = env.get("CELLULAR_SIM7080_UART_PIN");
        let tx_pin = env.get("CELLULAR_SIM7080_TX_PIN");
        let rx_pin = env.get("CELLULAR_SIM7080_RX_PIN");
        let apn = env.get("CELLULAR_APN").cloned();
        let uart_pin = uart_pin.map(|s| s.parse::<u8>().expect("CELLULAR_SIM7080_UART_PIN must be a valid u8"));
        let tx_pin = tx_pin.map(|s| s.parse::<u8>().expect("CELLULAR_SIM7080_TX_PIN must be a valid u8"));
        let rx_pin = rx_pin.map(|s| s.parse::<u8>().expect("CELLULAR_SIM7080_RX_PIN must be a valid u8"));
        // if one of the env variables is missing, we consider the cellular config as not provided
        if let (Some(uart_pin), Some(tx_pin), Some(rx_pin), Some(apn)) = (uart_pin, tx_pin, rx_pin, &apn) {
            return Some(CellularConfigData {
                uart_pin,
                tx_pin,
                rx_pin,
                apn: apn.clone(),
            });
        }
        else if uart_pin.is_some() || tx_pin.is_some() || rx_pin.is_some() || apn.is_some() {
            panic!("If one of the cellular config env variables is provided, all of them must be provided: CELLULAR_SIM7080_UART_PIN, CELLULAR_SIM7080_TX_PIN, CELLULAR_SIM7080_RX_PIN, CELLULAR_APN");
        }
        None
    })
}

fn get_context_init_code(sig: &Signature) -> TokenStream2 {
    // extract context param
    let context_param = sig.inputs.get(1);
    let context_ident = match context_param {
        Some(FnArg::Typed(pat_type)) => match &*pat_type.pat {
            Pat::Ident(pat_ident) => Some(pat_ident.ident.clone()),
            _ => panic!("Expected simple identifier for context param"),
        },
        _ => None,
    };

    // generate init code for runtime + context
    match context_ident {
        Some(context_ident) => {
            quote! {
                let #context_ident = esp32_context;
            }
        }
        None => quote! {},
    }
}
