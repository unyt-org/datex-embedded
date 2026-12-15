use embassy_net::Stack;
use embassy_sync::{blocking_mutex::raw::CriticalSectionRawMutex, signal::Signal};
use embassy_time::{Duration, Instant, Timer};
use log::info;

/// Request a new cellular dialup
pub static CELLULAR_RESET: Signal<CriticalSectionRawMutex, ()> = Signal::new();

const STATUS_LOG_INTERVAL: Duration = Duration::from_secs(10);

/// Returns the first stack (in the given order) that currently has an IPv4 config.
pub(crate) fn stack_with_ip(stacks: &[Option<Stack<'static>>]) -> Option<Stack<'static>> {
    stacks
        .iter()
        .flatten()
        .copied()
        .find(|stack| stack.config_v4().is_some())
}

/// Waits without a timeout until one of the given stacks has an IPv4 config.
/// Returns None only if no stack is given at all
pub(crate) async fn wait_for_ip(stacks: &[Option<Stack<'static>>]) -> Option<Stack<'static>> {
    if stacks.iter().all(Option::is_none) {
        return None;
    }
    info!("Waiting to get IP address...");
    let start = Instant::now();
    let mut next_status_log = start + STATUS_LOG_INTERVAL;
    loop {
        if let Some(stack) = stack_with_ip(stacks) {
            if let Some(config) = stack.config_v4() {
                info!("Got IP: {}", config.address);
            }
            return Some(stack);
        }
        if Instant::now() >= next_status_log {
            info!(
                "Still waiting for a network with an IP ({}s)...",
                start.elapsed().as_secs()
            );
            next_status_log += STATUS_LOG_INTERVAL;
        }
        Timer::after_millis(500).await;
    }
}
