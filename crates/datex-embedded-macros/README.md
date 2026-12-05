# DATEX Embedded Macros

> The `datex_embedded::main` macro provides an easy way to use an async main function with an initialized DATEX runtime.

[![](https://img.shields.io/crates/v/datex-embedded-macros.svg)](https://crates.io/crates/datex-embedded-macros) [![Twitter badge][]][Twitter link] [![Discord badge][]][Discord link]

## Usage

```rs
#![no_std]
#![no_main]
use datex_core::runtime::Runtime;

#[datex_embedded::main("../config.dx")]
async fn main(runtime: Runtime) {
    info!("DATEX runtime version: {}", runtime.version);

    // do some stuff
}
```

Note that you need to specify a path to a DATEX config file for your endpoint.
Here is a simple example config file that defines Wifi credentials and a websocket server to connect to:

```dx
{
    endpoint: @mymicrocontroller,
    interfaces: [
        {
            type: "websocket-client",
            config: {
                address: "wss://example.unyt.land"
            }
        }
    ],
    env: {
        WIFI_SSID: "my-wifi",
        WIFI_PASSWORD: "123",
    }
}
```
