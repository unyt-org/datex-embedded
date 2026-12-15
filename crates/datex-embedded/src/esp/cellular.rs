//! SIM7080 over PPP
//!
use embassy_executor::Spawner;
use embassy_futures::select::{select, Either};
use embassy_sync::{blocking_mutex::raw::CriticalSectionRawMutex, pipe::Pipe};
use embassy_net::{ConfigV4, Ipv4Cidr, Stack, StackResources, StaticConfigV4};
use embassy_time::{with_timeout, Duration, Instant, Timer};
// embassy-net-ppp 0.2 needs the embedded-io-async 0.6 traits (aliased in Cargo.toml)
use embedded_io_async_06::{BufRead, ErrorType, Read, Write};
use esp_hal::{
    gpio::interconnect::{PeripheralInput, PeripheralOutput},
    peripherals::UART1,
    uart::{Config as UartConfig, CtsConfig, HwFlowControl, RtsConfig, Uart, UartRx, UartTx},
    Async,
};
use log::{debug, error, info, warn};
use static_cell::StaticCell;
use crate::setup::network::CELLULAR_RESET;

/// PPP packet buffers
const PPP_RX: usize = 4;
const PPP_TX: usize = 2;
/// Sockets on the cellular stack: 2 TCP connections + 1 for DNS.
const CELL_SOCKETS: usize = 3;
/// Factory default baud rate of the SIM7080
pub const DEFAULT_BAUD: u32 = 115_200;
/// Default link rate with RTS/CTS flow control
pub const DEFAULT_FLOW_CONTROL_BAUD: u32 = 921_600;
const KNOWN_BAUDS: [u32; 4] = [115_200, 921_600, 460_800, 230_400];
/// RX FIFO level at which modem stops sending
const RTS_FIFO_THRESHOLD: u8 = 96;
/// LTE-M bands used in Germany
const CATM_BANDS: &str = "3,8,20";
const WEAK_SIGNAL_CSQ: u8 = 10;
/// Software receive buffer between the UART and PPP
const RX_PIPE_SIZE: usize = 8 * 1024;

static RX_PIPE: Pipe<CriticalSectionRawMutex, RX_PIPE_SIZE> = Pipe::new();


/// Settings for the ESP32 <-> modem serial link
#[derive(Debug, Clone, Copy)]
pub struct LinkConfig {
    /// Baud rate to switch the modem to
    pub baud: u32,
    /// RTS/CTS hardware flow control (requires RTS and CTS to be wired)
    pub flow_control: bool,
}

/// Brings up the modem in the background and returns the cellular Stack
pub fn start_cellular(
    spawner: &Spawner,
    uart: UART1<'static>,
    tx: impl PeripheralOutput<'static>,
    rx: impl PeripheralInput<'static>,
    flow_pins: Option<(impl PeripheralOutput<'static>, impl PeripheralInput<'static>)>,
    baud: u32,
    apn: &'static str,
    seed: u64,
) -> Stack<'static> {
    static PPP_STATE: StaticCell<embassy_net_ppp::State<PPP_RX, PPP_TX>> = StaticCell::new();
    static RESOURCES: StaticCell<StackResources<CELL_SOCKETS>> = StaticCell::new();

    let mut uart = Uart::new(uart, UartConfig::default().with_baudrate(DEFAULT_BAUD))
        .expect("uart config")
        .with_tx(tx)
        .with_rx(rx);
    let flow_control = flow_pins.is_some();
    if let Some((rts, cts)) = flow_pins {
        uart = uart.with_rts(rts).with_cts(cts);
    }
    let uart = uart.into_async();
    let link = LinkConfig { baud, flow_control };

    let (device, ppp_runner) =
        embassy_net_ppp::new(PPP_STATE.init(embassy_net_ppp::State::new()));

    let (stack, net_runner) = embassy_net::new(
        device,
        embassy_net::Config::default(),
        RESOURCES.init(StackResources::new()),
        seed,
    );

    spawner.spawn(net_task(net_runner).unwrap());
    spawner.spawn(ppp_task(*spawner, stack, ppp_runner, uart, link, apn).unwrap());

    stack
}

/// Finds the modem's current baud rate, enables RTS/CTS on both sides and
/// switches to `link.baud`
async fn setup_link(uart: &mut Uart<'static, Async>, link: &LinkConfig) -> Result<(), &'static str> {
    let cfg = |baud: u32, flow: bool| {
        let c = UartConfig::default().with_baudrate(baud);
        if flow {
            c.with_hw_flow_ctrl(HwFlowControl {
                cts: CtsConfig::Enabled,
                rts: RtsConfig::Enabled(RTS_FIFO_THRESHOLD),
            })
        } else {
            c
        }
    };
    let mut buf = [0u8; 64];

    let mut candidates: heapless::Vec<u32, 5> = heapless::Vec::new();
    let _ = candidates.push(link.baud);
    for baud in KNOWN_BAUDS {
        if !candidates.contains(&baud) {
            let _ = candidates.push(baud);
        }
    }
    let mut current = None;
    'probe: for round in 0..20 {
        for &baud in &candidates {
            uart.apply_config(&cfg(baud, false)).map_err(|_| "uart config")?;
            if probe_at(uart, "AT", 500, &mut buf).await {
                current = Some(baud);
                break 'probe;
            }
            if round % 2 == 1 {
                Timer::after_millis(1100).await;
                let _ = uart.write_async(b"+++").await;
                Timer::after_millis(1100).await;
                if probe_at(uart, "ATH", 1000, &mut buf).await {
                    current = Some(baud);
                    break 'probe;
                }
            }
        }
        Timer::after_millis(500).await;
    }
    let current = current.ok_or("no AT response at any baud rate (PWRKEY / TX-RX / power?)")?;
    info!("cellular: modem answers at {current} baud");

    let ifc = if link.flow_control { "AT+IFC=2,2" } else { "AT+IFC=0,0" };
    if !probe_at(uart, ifc, 1000, &mut buf).await {
        return Err("AT+IFC rejected");
    }

    if current != link.baud {
        let mut cmd: heapless::String<24> = heapless::String::new();
        let _ = core::fmt::write(&mut cmd, format_args!("AT+IPR={}", link.baud));
        if !probe_at(uart, &cmd, 1000, &mut buf).await {
            return Err("AT+IPR rejected");
        }
        Timer::after_millis(100).await;
    }

    uart.apply_config(&cfg(link.baud, link.flow_control)).map_err(|_| "uart config")?;
    if !probe_at(uart, "AT", 1000, &mut buf).await {
        return Err("no AT response after switching baud rate / flow control");
    }
    let _ = probe_at(uart, "AT&W", 1000, &mut buf).await;

    info!(
        "cellular: link at {} baud, hardware flow control {}",
        link.baud,
        if link.flow_control { "on" } else { "off" }
    );
    Ok(())
}

async fn probe_at(uart: &mut Uart<'static, Async>, cmd: &str, timeout_ms: u64, buf: &mut [u8]) -> bool {
    while let Ok(Ok(_)) = with_timeout(Duration::from_millis(10), uart.read_async(buf)).await {}
    if uart.write_async(cmd.as_bytes()).await.is_err() || uart.write_async(b"\r\n").await.is_err() {
        return false;
    }
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    let mut n = 0;
    while n < buf.len() {
        let left = deadline.saturating_duration_since(Instant::now());
        match with_timeout(left, uart.read_async(&mut buf[n..])).await {
            Ok(Ok(k)) => n += k,
            Ok(Err(_)) => continue,
            Err(_) => break,
        }
        if contains(&buf[..n], b"OK") {
            debug!("AT(probe) >> {cmd:?} | ok");
            return true;
        }
        if contains(&buf[..n], b"ERROR") {
            break;
        }
    }
    debug!("AT(probe) >> {cmd:?} | FAILED ({n} bytes)");
    false
}

/// Drains the UART RX FIFO into RX_PIPE
#[embassy_executor::task]
async fn uart_rx_task(mut rx: UartRx<'static, Async>) -> ! {
    let mut buf = [0u8; 128];
    loop {
        match rx.read_async(&mut buf).await {
            Ok(n) => {
                match RX_PIPE.try_write(&buf[..n]) {
                    Ok(w) if w < n => warn!("cellular: rx pipe full, dropped {} bytes", n - w),
                    Ok(_) => {}
                    Err(_) => warn!("cellular: rx pipe full, dropped {n} bytes"),
                }
            }
            Err(e) => warn!("cellular: uart rx error: {e:?}"),
        }
    }
}

#[embassy_executor::task]
async fn net_task(
    mut runner: embassy_net::Runner<'static, embassy_net_ppp::Device<'static>>,
) -> ! {
    runner.run().await
}

#[embassy_executor::task]
async fn ppp_task(
    spawner: Spawner,
    stack: Stack<'static>,
    mut runner: embassy_net_ppp::Runner<'static>,
    mut uart: Uart<'static, Async>,
    link: LinkConfig,
    apn: &'static str,
) -> ! {
    while let Err(e) = setup_link(&mut uart, &link).await {
        warn!("cellular: serial link setup failed: {e}, retry in 10 s");
        Timer::after_secs(10).await;
    }

    let (uart_rx, uart_tx) = uart.split();
    spawner.spawn(uart_rx_task(uart_rx).unwrap());

    let mut port = BufUart::new(uart_tx);
    let mut radio_configured = false;

    loop {
        if let Err(e) = dial(port.tx(), apn, &mut radio_configured).await {
            warn!("cellular dial failed: {e}, retry in 10 s");
            Timer::after_secs(10).await;
            continue;
        }
        info!("cellular: CONNECT, starting PPP");
        port.reset();

        let cfg = embassy_net_ppp::Config {
            username: b"",
            password: b"",
        };

        CELLULAR_RESET.reset();

        // run PPP until the link ends or reset is requested
        let run = runner
            .run(&mut port, cfg, |ip| {
                let Some(addr) = ip.address else {
                    warn!("PPP up without IPv4 address");
                    return;
                };
                let mut v4 = StaticConfigV4 {
                    address: Ipv4Cidr::new(addr, 0),
                    gateway: None,
                    dns_servers: Default::default(),
                };
                for s in ip.dns_servers.iter().flatten() {
                    let _ = v4.dns_servers.push(*s);
                }
                info!("cellular IP: {:?}", v4.address);
                stack.set_config_v4(ConfigV4::Static(v4));
            });
        match select(run, CELLULAR_RESET.wait()).await {
            Either::First(r) => error!("PPP link down: {r:?}"),
            Either::Second(()) => warn!("cellular: reset requested, hanging up and re-dialing"),
        }

        stack.set_config_v4(ConfigV4::None);
        Timer::after_secs(5).await;
    }
}

/// Runs the AT sequence and leaves the modem in PPP data mode.
async fn dial(
    uart: &mut UartTx<'static, Async>,
    apn: &str,
    radio_configured: &mut bool,
) -> Result<(), &'static str> {
    let mut buf = [0u8; 256];

    // If a previous PPP session is still active, escape to command mode.
    if at(uart, "AT", &[b"OK"], 1000, &mut buf).await.is_err() {
        Timer::after_millis(1100).await;
        let _ = uart.write_async(b"+++").await;
        Timer::after_millis(1100).await;
        let _ = at(uart, "ATH", &[b"OK"], 2000, &mut buf).await;
    }

    // Handshake. A modem that was just powered on needs up to ~40 s before it
    // answers
    let mut synced = false;
    for _ in 0..30 {
        if at(uart, "AT", &[b"OK"], 1000, &mut buf).await.is_ok() {
            synced = true;
            break;
        }
        Timer::after_millis(500).await;
    }
    if !synced {
        return Err("no AT response (PWRKEY / TX-RX / baud / power?)");
    }

    at(uart, "ATE0", &[b"OK"], 1000, &mut buf).await.map_err(|_| "ATE0")?;
    let _ = at(uart, "AT+CMEE=2", &[b"OK"], 1000, &mut buf).await;
    wait_sim_ready(uart, &mut buf).await?;

    let mut cmd: heapless::String<96> = heapless::String::new();
    let _ = core::fmt::write(&mut cmd, format_args!("AT+CGDCONT=1,\"IP\",\"{apn}\""));
    at(uart, &cmd, &[b"OK"], 2000, &mut buf).await.map_err(|_| "CGDCONT")?;

    if !*radio_configured {
        let mut bands: heapless::String<48> = heapless::String::new();
        let _ = core::fmt::write(&mut bands, format_args!("AT+CBANDCFG=\"CAT-M\",{CATM_BANDS}"));
        for (cmd, timeout) in [
            ("AT+CFUN=0", 10_000),
            ("AT+CNMP=38", 2_000),     // 38 = LTE only
            ("AT+CMNB=1", 2_000),      // 1 = Cat-M, 2 = NB-IoT, 3 = both
            (bands.as_str(), 2_000),
            ("AT+CFUN=1", 10_000),     // radio on: search starts with the new settings
        ] {
            let _ = at(uart, cmd, &[b"OK"], timeout, &mut buf).await;
        }
        wait_sim_ready(uart, &mut buf).await?;

        for (cmd, timeout) in [
            ("AT+CPSMS=0", 2_000), // no power saving mode
            ("AT+CLTS=1", 2_000),  // update the modem clock from the network time (NITZ)
        ] {
            let _ = at(uart, cmd, &[b"OK"], timeout, &mut buf).await;
        }
        set_automatic_operator(uart, &mut buf).await;
        *radio_configured = true;
    } else {
        let _ = at(uart, "AT+CFUN=1", &[b"OK"], 10_000, &mut buf).await;
    }

    // diagnostics: radio state, operator, serving cell
    for cmd in ["AT+COPS?", "AT+CPSI?"] {
        let _ = at(uart, cmd, &[b"OK"], 2_000, &mut buf).await;
    }

    // Wait for LTE registration: +CEREG: <n>,1 (home) or <n>,5 (roaming)
    let mut registered = false;
    let mut denied_polls = 0u8;
    let mut idle_polls = 0u8;
    for _ in 0..150 {
        if let Ok(n) = at(uart, "AT+CEREG?", &[b"OK"], 2000, &mut buf).await {
            let r = &buf[..n];
            if contains(r, b",1\r") || contains(r, b",5\r") {
                registered = true;
                break;
            }
            if contains(r, b",3\r") {
                denied_polls += 1;
                warn!("cellular: registration denied by this network ({denied_polls}x)");
                if denied_polls >= 15 {
                    return Err("registration denied");
                }
            } else {
                denied_polls = 0;
            }
            if contains(r, b",0\r") {
                idle_polls += 1;
                if idle_polls >= 15 {
                    warn!("cellular: modem stopped searching, restarting network search");
                    set_automatic_operator(uart, &mut buf).await;
                    idle_polls = 0;
                }
            } else {
                idle_polls = 0;
            }
        }
        let _ = at(uart, "AT+CSQ", &[b"OK"], 2000, &mut buf).await;
        Timer::after_secs(2).await;
    }
    if !registered {
        return Err("not registered on network");
    }

    // signal quality: weak reception works, but with very high latency
    if let Ok(n) = at(uart, "AT+CSQ", &[b"OK"], 2000, &mut buf).await {
        match parse_csq(&buf[..n]) {
            Some(csq) if csq < WEAK_SIGNAL_CSQ => warn!(
                "cellular: weak signal (CSQ {csq}), expect round-trip times of several seconds"
            ),
            Some(csq) => info!("cellular: registered, CSQ {csq}"),
            None => info!("cellular: registered, signal unknown"),
        }
    }

    // get network time
    for _ in 0..5 {
        if let Ok(n) = at(uart, "AT+CCLK?", &[b"OK"], 2_000, &mut buf).await {
            let resp = core::str::from_utf8(&buf[..n]).unwrap_or("");
            if let Some(unix_us) = crate::setup::network_time::parse_cclk_to_unix_us(resp) {
                info!("cellular: network time from modem: {} (unix s)", unix_us / 1_000_000);
                crate::setup::network_time::set_cellular_network_time(unix_us);
                break;
            }
            debug!("cellular: modem clock not set by network yet: {}", resp.trim());
        }
        Timer::after_secs(1).await;
    }

    at(uart, "ATD*99#", &[b"CONNECT"], 30_000, &mut buf)
        .await
        .map(|_| ())
        .map_err(|_| "ATD*99# (no CONNECT)")
}

/// Waits until the SIM is ready (after power-on or CFUN=0/1).
async fn wait_sim_ready(uart: &mut UartTx<'static, Async>, buf: &mut [u8]) -> Result<(), &'static str> {
    for _ in 0..20 {
        if at(uart, "AT+CPIN?", &[b"READY"], 1_000, buf).await.is_ok() {
            return Ok(());
        }
        Timer::after_millis(500).await;
    }
    Err("SIM not ready")
}

/// Automatic operator selection
async fn set_automatic_operator(uart: &mut UartTx<'static, Async>, buf: &mut [u8]) {
    for _ in 0..15 {
        if at(uart, "AT+COPS=0", &[b"OK"], 60_000, buf).await.is_ok() {
            return;
        }
        Timer::after_secs(2).await;
    }
    warn!("cellular: AT+COPS=0 not accepted, modem may stay deregistered");
}

/// `+CSQ: <rssi>,<ber>` -> rssi (0..31), None for 99 (unknown) or parse errors
fn parse_csq(resp: &[u8]) -> Option<u8> {
    let text = core::str::from_utf8(resp).ok()?;
    let rest = &text[text.find("+CSQ: ")? + 6..];
    let rssi: u8 = rest.split(',').next()?.trim().parse().ok()?;
    (rssi != 99).then_some(rssi)
}

/// Send `cmd`, returns bytes in `buf`
async fn at(
    uart: &mut UartTx<'static, Async>,
    cmd: &str,
    expect: &[&[u8]],
    timeout_ms: u64,
    buf: &mut [u8],
) -> Result<usize, ()> {
    let result = at_inner(uart, cmd, expect, timeout_ms, buf).await;
    let n = match result {
        Ok(n) | Err(n) => n,
    };
    let got = &buf[..n];
    debug!(
        "AT >> {cmd:?} | << {:?} | raw ({n}): {:02X?} | {}",
        alloc::string::String::from_utf8_lossy(got),
        got,
        if result.is_ok() { "ok" } else { "FAILED" },
    );
    result.map_err(|_| ())
}

/// Err carries the number of bytes received, so failures can be logged too.
async fn at_inner(
    uart: &mut UartTx<'static, Async>,
    cmd: &str,
    expect: &[&[u8]],
    timeout_ms: u64,
    buf: &mut [u8],
) -> Result<usize, usize> {
    // drop stale input
    RX_PIPE.clear();

    uart.write_async(cmd.as_bytes()).await.map_err(|_| 0usize)?;
    uart.write_async(b"\r\n").await.map_err(|_| 0usize)?;

    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    let mut n = 0;
    while n < buf.len() {
        let left = deadline.saturating_duration_since(Instant::now());
        match with_timeout(left, RX_PIPE.read(&mut buf[n..])).await {
            Ok(k) => n += k,
            _ => return Err(n),
        }
        let got = &buf[..n];
        if expect.iter().any(|e| contains(got, e)) {
            return Ok(n);
        }
        if contains(got, b"ERROR") {
            return Err(n);
        }
    }
    Err(n)
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

pub struct BufUart<'d> {
    tx: UartTx<'d, Async>,
    buf: [u8; 256],
    pos: usize,
    len: usize,
}

impl<'d> BufUart<'d> {
    pub fn new(tx: UartTx<'d, Async>) -> Self {
        Self { tx, buf: [0; 256], pos: 0, len: 0 }
    }
    pub fn tx(&mut self) -> &mut UartTx<'d, Async> {
        &mut self.tx
    }
    /// Forget buffered bytes (after switching between AT and PPP mode).
    pub fn reset(&mut self) {
        self.pos = 0;
        self.len = 0;
        RX_PIPE.clear();
    }
}

/// Own error type so the adapter does not depend on which embedded-io
/// version esp-hal implements: only esp-hal's inherent async methods are used.
#[derive(Debug)]
pub enum UartError {
    Tx(esp_hal::uart::TxError),
}

impl embedded_io_async_06::Error for UartError {
    fn kind(&self) -> embedded_io_async_06::ErrorKind {
        embedded_io_async_06::ErrorKind::Other
    }
}

impl ErrorType for BufUart<'_> {
    type Error = UartError;
}

impl Read for BufUart<'_> {
    async fn read(&mut self, out: &mut [u8]) -> Result<usize, Self::Error> {
        let data = self.fill_buf().await?;
        let n = data.len().min(out.len());
        out[..n].copy_from_slice(&data[..n]);
        self.consume(n);
        Ok(n)
    }
}

impl BufRead for BufUart<'_> {
    async fn fill_buf(&mut self) -> Result<&[u8], Self::Error> {
        if self.pos == self.len {
            self.len = RX_PIPE.read(&mut self.buf).await;
            self.pos = 0;
        }
        Ok(&self.buf[self.pos..self.len])
    }
    fn consume(&mut self, amt: usize) {
        self.pos = (self.pos + amt).min(self.len);
    }
}

impl Write for BufUart<'_> {
    async fn write(&mut self, b: &[u8]) -> Result<usize, Self::Error> {
        self.tx.write_async(b).await.map_err(UartError::Tx)
    }
    async fn flush(&mut self) -> Result<(), Self::Error> {
        self.tx.flush_async().await.map_err(UartError::Tx)
    }
}