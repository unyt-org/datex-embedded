#![feature(cfg_select)]

use datex_macro_utils::entrypoint::{
    DatexMainInput, ParsedAttributes, datex_main_impl_with_config, get_config,
};
use proc_macro::TokenStream;
use std::path::PathBuf;
use proc_macro2::TokenStream as TokenStream2;
use quote::quote;
use syn::{FnArg, ItemFn, Pat, Signature, parse_macro_input, parse_quote};

const MAX_HEAP_KIB: usize = cfg_select! {
    feature  = "target_esp32" => 80,
    feature  = "target_esp32s3" => 150,
    feature  = "target_esp32c2" => 100,
    feature  = "target_esp32c3" => 150,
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
    let vault_location = config.as_ref().and_then(|c| c.vault_location.clone());
    let vault_location_tokens = match &vault_location {
        Some(s) => quote! { Some(String::from(#s)) },
        None => quote! { None::<String> },
    };

    // get env (only) from .env file if present
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").unwrap(); // the one env var you do need
    let path = PathBuf::from(manifest_dir).join(".env");

    let env: Vec<(String, String)> = dotenvy::from_path_iter(&path)
        .unwrap_or_else(|e| panic!("failed to open {}: {e}", path.display()))
        .collect::<Result<_, _>>()
        .unwrap_or_else(|e| panic!("failed to parse .env: {e}"));
    let keys = env.iter().map(|(k, _)| k);
    let vals = env.iter().map(|(_, v)| v);

    let env_tokens = quote! {
        {
            let v: Vec<(String, String)> = vec![
                #( (String::from(#keys), String::from(#vals)) ),*
            ];
            v
        }
    };

    let context_init_code = get_context_init_code(&original_function.sig);

    let runtime_setup_quoted = quote! {
        // runtime setup
        let esp32_context = datex_embedded::esp::init::init_runtime(
            spawner,
            peripherals,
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
                use alloc::vec::Vec;
                use alloc::string::String;
                use esp_hal::ram;

                esp_println::logger::init_logger(log::LevelFilter::Info);

                // esp setup
                let config = esp_hal::Config::default().with_cpu_clock(datex_embedded::esp_hal::clock::CpuClock::max());
                let peripherals = esp_hal::init(config);

                datex_embedded::esp_alloc::heap_allocator!(#[ram(reclaimed)] size: #MAX_RECLAMATION_HEAP_KIB * 1024);
                datex_embedded::esp_alloc::heap_allocator!(size: #MAX_HEAP_KIB * 1024); // TODO: more heap? (does not work on esp32 base model)
                datex_embedded::esp_alloc::psram_allocator!(unsafe {peripherals.PSRAM.clone_unchecked() }, esp_hal::psram);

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
            custom_runtime_info: Some(quote! {
                datex_embedded::setup::custom_runtime_info(
                    #vault_location_tokens,
                    #env_tokens,
                )
            }),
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
