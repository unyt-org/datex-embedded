use crate::gsm::GsmState;
use crate::SensorStore;
use esp_idf_hal::units::Hertz;
use std::thread::sleep;
use std::time::Duration;

use esp_idf_hal::gpio::{self, AnyIOPin};
use esp_idf_hal::uart::*;
use core::str;
use std::sync::{Arc, Mutex};

pub fn init7080(
    uart: UART1,
    tx: AnyIOPin,
    rx: AnyIOPin,
    sensor_store: Arc<SensorStore>,
    gsm_state: Arc<Mutex<GsmState>>,
) {
    let mut buf = [0_u8; 300];
    let config = config::Config::new().baudrate(Hertz(57600));
    let uart_driver = UartDriver::new(
        uart,
        tx,
        rx,
        Option::<gpio::Gpio0>::None,
        Option::<gpio::Gpio1>::None,
        &config,
    )
    .unwrap();

    // 1. Handshake / auto-baud sync: send "AT" a few times until we get "OK"
    let mut synced = false;
    for attempt in 1..=5 {
        match write_command(&uart_driver, "AT", &mut buf) {
            Ok(resp) => {
                println!("AT attempt {attempt}: {resp:?}");
                if resp.contains("OK") {
                    synced = true;
                    break;
                }
            }
            Err(e) => println!("AT attempt {attempt} error: {e}"),
        }
        sleep(Duration::from_millis(500));
    }

    if !synced {
        println!("SIM7080 did not respond to AT (check PWRKEY, TX/RX swap, GND, baud)");
        return;
    }

    // 2. Module info check
    for cmd in ["ATI", "AT+CGMR"] {
        match write_command(&uart_driver, cmd, &mut buf) {
            Ok(resp) => println!("{cmd} -> {resp:?}"),
            Err(e) => println!("{cmd} error: {e}"),
        }
    }
}

fn write_command(
    uart_driver: &UartDriver,
    command: &str,
    buf: &mut [u8],
) -> anyhow::Result<String> {
    drain_uart_rx(uart_driver);
    let cmd = format!("{}\r\n", command);
    uart_driver.write(cmd.as_bytes())?;
    sleep(Duration::from_millis(200));
    let size = uart_driver.read(buf, 500)?;
    // Use lossy decoding so baud-mismatch/boot garbage prints instead of panicking
    if size > 0 {
        println!("raw bytes ({size}): {:02X?}", &buf[..size]);
    }
    Ok(String::from_utf8_lossy(&buf[..size]).into_owned())
}

fn drain_uart_rx(uart_driver: &UartDriver) {
    let mut drain_buf = [0u8; 256];
    // Keep reading with a short timeout until the buffer is empty.
    while uart_driver
        .read(&mut drain_buf[..], 50)
        .map(|n| n > 0)
        .unwrap_or(false)
    {}
}