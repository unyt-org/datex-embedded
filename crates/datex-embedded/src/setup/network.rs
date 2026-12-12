use embassy_net::Stack;
use embassy_time::{Duration, Instant, Timer};
use log::info;

/// Waits until one of the given stacks has an IPv4 config.`.
pub(crate) async fn wait_for_ip(
    stacks: &[Option<Stack<'static>>],
    timeout: Duration,
) -> Option<Stack<'static>> {
    if stacks.iter().all(Option::is_none) {
        return None;
    }
    info!("Waiting to get IP address...");
    let start = Instant::now();
    loop {
        for stack in stacks.iter().flatten() {
            if let Some(config) = stack.config_v4() {
                info!("Got IP: {}", config.address);
                return Some(*stack);
            }
        }
        if start.elapsed() >= timeout {
            return None;
        }
        Timer::after_millis(500).await;
    }
}
