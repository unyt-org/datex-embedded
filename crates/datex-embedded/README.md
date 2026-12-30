# DATEX Embedded

> This crate provides interfaces and helpers for running DATEX on embedded targets.

[![](https://img.shields.io/crates/v/datex-embedded.svg)](https://crates.io/crates/datex-embedded) [![Twitter badge][]][Twitter link] [![Discord badge][]][Discord link]

## Feature Flags

To get started, add this crate to you project with `cargo add datex-embedded`.

This crate has no default feature flags, so to use it, you probably want to enable additional features:

- `wifi`: When you enable this feature, you get helper functions for all supported targets to initialize a runtime with a Wifi connection.
  This feature is required and automatically enabled by features like `websocket-client`, that need a network connection.
- `debug`: This flag enables the `debug` flag for the DATEX core crate, providing some additional debug functionalities,
- `websocket-client`: This flag enables the `WebSocketClientInterfaceEmbedded` com interface implementation for the DATEX runtime. When using an initialization function like `init_runtime`, the com interface will automatically be registered and can be used.
- `http-server`: This flag enables the `HTTPServerInterfaceSetupDataEmbedded` com interface (`http-server`), which accepts connections from `http-client` interfaces over Wifi.
- `esp`: This flag must be enabled when building for an ESP32 target. It is automatically enabled if a more specific ESP32 target feature (e.g `esp32s3`) is activated.

## Guide for ESP32 targets

To build for an ESP32 target, enable the feature flag for your specific target.

_Full list of ESP32 target feature flags_

- `esp32`
- `esp32s3`
- `esp32c2`

## Manual instantiation

To initialize a new runtime instance, you can also use `init_runtime`:

```rs
use datex_embedded::esp::init::init_runtime;

let spawner: embassy_executor::Spawner = ...;
let peripherals: esp_hal::peripherals::Peripherals = ...;

esp_println::logger::init_logger(log::LevelFilter::Info);

let runner = RuntimeRunner::new(
    RuntimeConfig {
        endpoint: Some(Endpoint::new("@myesp")),
        interfaces: Some(vec![
            RuntimeConfigInterface::new(
                "websocket-client",
                WebSocketClientInterfaceSetupData {
                    address: "wss://example.unyt.land".to_string()
                }
            ).unwrap()
        ])
    }
);

let context = init_runtime(
    spawner,
    &peripherals,
    Some(WifiCredentials { ssid, password. auth_method }),
    runtime,
).await;

runner.run(async move |runtime: Runtime| {
    // the runtime is fully initialized and ready to use
    info!("runtime version: {}", runtime.version);
    // ...
}).await;

```

## Contributing

**We welcome every contribution!**<br> Please take a look at the
[DATEX Core contribution guidelines](https://github.com/unyt-org/datex/blob/main/CONTRIBUTING.md) and the unyt.org
[contribution guidlines](https://github.com/unyt-org/.github/blob/main/CONTRIBUTING.md).

[Twitter badge]: https://img.shields.io/twitter/follow/unytorg.svg?style=social&label=Follow
[Twitter link]: https://twitter.com/intent/follow?screen_name=unytorg
[Discord badge]: https://img.shields.io/discord/928247036770390016?logo=discord&style=social
[Discord link]: https://unyt.org/discord

---

<sub>&copy; unyt 2026 • [unyt.org](https://unyt.org)</sub>
