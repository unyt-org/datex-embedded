use core::net::{IpAddr, SocketAddr};
use embassy_net::{
    Stack,
    dns::DnsQueryType,
    udp::{PacketMetadata, UdpSocket},
};
use log::{info, warn};
use sntpc::{NtpContext, NtpTimestampGenerator, get_time};
use sntpc_net_embassy::UdpSocketWrapper;
use embassy_time::{with_timeout, Duration, Timer};

const NTP_SERVERS: [&str; 3] = ["pool.ntp.org", "time.cloudflare.com", "time.google.com"];
const NTP_FALLBACK_IP: core::net::Ipv4Addr = core::net::Ipv4Addr::new(162, 159, 200, 1);
const ATTEMPT_TIMEOUT: Duration = Duration::from_secs(20);
const USEC_IN_SEC: u64 = 1_000_000;


#[derive(Debug)]
pub(crate) enum NtpError {
    NoAddress,
    Bind,
    Sntp(sntpc::Error),
}


/// Returns the current network time in us
pub(crate) async fn get_network_time(
    stack: Stack<'_>,
    timestamp_generator: impl NtpTimestampGenerator + Copy,
) -> Option<u64> {
    for (attempt, server) in NTP_SERVERS.iter().enumerate() {
        let attempt = attempt + 1;
        match with_timeout(ATTEMPT_TIMEOUT, try_get_network_time(stack, timestamp_generator, server)).await {
            Ok(Ok(time)) => return Some(time),
            Ok(Err(e)) => warn!("NTP attempt {attempt} ({server}) failed: {e:?}"),
            Err(_) => warn!("NTP attempt {attempt} ({server}) timed out"),
        }
        Timer::after_secs(1).await;
    }
    None
}

async fn try_get_network_time(
    stack: Stack<'_>,
    timestamp_generator: impl NtpTimestampGenerator + Copy,
    server: &str,
) -> Result<u64, NtpError> {
    // NTP packets are 48 bytes: small buffers are enough (saves ~7.5 KB vs 2x4096)
    let mut rx_meta = [PacketMetadata::EMPTY; 4];
    let mut rx_buffer = [0; 256];
    let mut tx_meta = [PacketMetadata::EMPTY; 4];
    let mut tx_buffer = [0; 256];

    info!("NTP: resolving {server}");
    let addr: IpAddr = match stack.dns_query(server, DnsQueryType::A).await {
        Ok(addrs) => (*addrs.first().ok_or(NtpError::NoAddress)?).into(),
        Err(_) => {
            warn!("NTP: DNS lookup for {server} failed, using {NTP_FALLBACK_IP}");
            IpAddr::V4(NTP_FALLBACK_IP)
        }
    };
    info!("NTP: querying {addr}");
    let mut socket = UdpSocket::new(
        stack,
        &mut rx_meta,
        &mut rx_buffer,
        &mut tx_meta,
        &mut tx_buffer,
    );
    // 0 = random local port (source port 123 is often blocked/mangled)
    socket.bind(0).map_err(|_| NtpError::Bind)?;
    let socket = UdpSocketWrapper::from(socket);

    let time = get_time(
        SocketAddr::from((addr, 123)),
        &socket,
        NtpContext::new(timestamp_generator),
    )
        .await
        .map_err(NtpError::Sntp)?;

    Ok((time.sec() as u64 * USEC_IN_SEC)
        + ((time.sec_fraction() as u64 * USEC_IN_SEC) >> 32))
}

// ---------------------------------------------------------------------------
// Cellular network time (NITZ), read from the modem via AT+CCLK?
// ---------------------------------------------------------------------------

use core::cell::Cell;
use embassy_sync::blocking_mutex::{Mutex, raw::CriticalSectionRawMutex};

/// Network time reported by the modem: (unix time in us, when it was read).
static CELLULAR_NETWORK_TIME: Mutex<CriticalSectionRawMutex, Cell<Option<(u64, embassy_time::Instant)>>> =
    Mutex::new(Cell::new(None));

/// Stores the network time read from the modem (unix time in us).
pub(crate) fn set_cellular_network_time(unix_us: u64) {
    CELLULAR_NETWORK_TIME.lock(|t| t.set(Some((unix_us, embassy_time::Instant::now()))));
}

/// Current time based on the modem's network time, if one was read.
pub(crate) fn cellular_network_time_now() -> Option<u64> {
    CELLULAR_NETWORK_TIME
        .lock(|t| t.get())
        .map(|(unix_us, read_at)| unix_us + read_at.elapsed().as_micros())
}

/// Days since 1970-01-01 for a proleptic Gregorian date.
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Parses a modem clock response like `+CCLK: "26/12/12,03:05:41+04"`
/// (yy/MM/dd,hh:mm:ss ± time zone in quarter hours, local time) into unix
/// time in microseconds (UTC).
/// Returns None for invalid values and for the modem's default clock
/// (e.g. `80/01/06`, meaning no network time was received).
pub(crate) fn parse_cclk_to_unix_us(resp: &str) -> Option<u64> {
    let start = resp.find("+CCLK:")?;
    let rest = &resp[start..];
    let q1 = rest.find('"')? + 1;
    let q2 = q1 + rest[q1..].find('"')?;
    let s = &rest[q1..q2];
    let b = s.as_bytes();
    if b.len() < 20 {
        return None;
    }
    let num = |a: usize| -> Option<i64> { s.get(a..a + 2)?.parse().ok() };
    let (yy, mo, dd, hh, mi, ss) = (num(0)?, num(3)?, num(6)?, num(9)?, num(12)?, num(15)?);
    let tz_sign = match b[17] {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let tz_quarters: i64 = s.get(18..)?.parse().ok()?;
    // 2024..2079; the modem default (1980) means "no network time"
    if !(24..80).contains(&yy)
        || !(1..=12).contains(&mo)
        || !(1..=31).contains(&dd)
        || hh > 23
        || mi > 59
        || ss > 60
    {
        return None;
    }
    let days = days_from_civil(2000 + yy, mo, dd);
    let secs = days * 86_400 + hh * 3_600 + mi * 60 + ss - tz_sign * tz_quarters * 900;
    u64::try_from(secs).ok().map(|s| s * USEC_IN_SEC)
}
