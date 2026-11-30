use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Global token-bucket speed limiter shared by every connection.
pub struct Limiter {
    state: Mutex<State>,
}

struct State {
    /// Bytes per second; 0 = unlimited.
    rate: u64,
    tokens: f64,
    last: Instant,
}

impl Limiter {
    pub fn new(rate: u64) -> Self {
        Self {
            state: Mutex::new(State {
                rate,
                tokens: rate as f64,
                last: Instant::now(),
            }),
        }
    }

    pub fn set_rate(&self, rate: u64) {
        let mut s = self.state.lock().unwrap();
        s.rate = rate;
        s.tokens = s.tokens.min(rate as f64);
        s.last = Instant::now();
    }

    /// Wait until `n` bytes may be consumed.
    pub async fn acquire(&self, n: usize) {
        let wait = {
            let mut s = self.state.lock().unwrap();
            if s.rate == 0 {
                return;
            }
            let now = Instant::now();
            let rate = s.rate as f64;
            s.tokens = (s.tokens + now.duration_since(s.last).as_secs_f64() * rate).min(rate);
            s.last = now;
            s.tokens -= n as f64;
            if s.tokens >= 0.0 {
                return;
            }
            Duration::from_secs_f64(-s.tokens / rate)
        };
        tokio::time::sleep(wait).await;
    }
}
