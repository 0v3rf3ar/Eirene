use crate::cancellation::Cancellation;
use std::{
    io,
    time::{Duration, Instant},
};

pub const IDLE_SECONDS: u64 = 300;
pub const MAX_RETRIES: u32 = 4;
pub const MAX_RETRY_WAIT: Duration = Duration::from_secs(30);

pub fn retry_delay(
    retries: u32,
    remaining: impl Fn() -> Duration,
    cancellation: Option<&Cancellation>,
) -> io::Result<()> {
    retry_after(retries, None, remaining, cancellation)
}

pub fn retry_after(
    retries: u32,
    hint: Option<Duration>,
    remaining: impl Fn() -> Duration,
    cancellation: Option<&Cancellation>,
) -> io::Result<()> {
    let delay = Duration::from_millis(250 << retries.min(4)).max(hint.unwrap_or_default());
    if delay > MAX_RETRY_WAIT {
        return Err(io::Error::other(
            "Provider requested an extended cooldown. Retry later.",
        ));
    }
    let wake = Instant::now() + delay;
    loop {
        if let Some(cancellation) = cancellation {
            cancellation.check()?;
        }
        let budget = remaining();
        if budget.is_zero() {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "Turn timed out"));
        }
        let delay = wake.saturating_duration_since(Instant::now());
        if delay.is_zero() {
            return Ok(());
        }
        std::thread::sleep(delay.min(budget).min(Duration::from_millis(50)));
    }
}

pub fn retryable_http(status: u64) -> bool {
    matches!(status, 408 | 429 | 500 | 502 | 503 | 504 | 529)
}
