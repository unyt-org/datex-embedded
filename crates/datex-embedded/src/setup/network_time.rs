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