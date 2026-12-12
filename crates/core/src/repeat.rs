//! An event told to the app again and again until stopped: by a thread that sleeps between, or
//! by a page's timer.

use std::time::Duration;

use async_channel::Sender;

use crate::app::Event;

/// Sends an event every so often, from `start` until `stop` (or until it is dropped).
#[derive(Debug, Default)]
pub struct Repeat {
    running: Option<Running>,
}

impl Repeat {
    /// Sends what `event` makes every `period`, from a `period` from now; one running already
    /// is stopped first.
    pub fn start(&mut self, period: Duration, events: Sender<Event>, event: fn() -> Event) {
        self.running = Some(Running::start(period, events, event));
    }

    pub fn stop(&mut self) {
        self.running = None;
    }

    pub fn running(&self) -> bool {
        self.running.is_some()
    }
}

/// A thread that sleeps `period` between events, until its stop is dropped.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug)]
struct Running {
    /// Dropped to stop the thread: it waits on the other end between events.
    _stop: std::sync::mpsc::Sender<()>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Running {
    fn start(period: Duration, events: Sender<Event>, event: fn() -> Event) -> Self {
        use std::sync::mpsc::RecvTimeoutError;
        let (stop, stopped) = std::sync::mpsc::channel::<()>();
        std::thread::spawn(move || {
            loop {
                match stopped.recv_timeout(period) {
                    Err(RecvTimeoutError::Timeout) => {
                        if events.try_send(event()).is_err() {
                            tracing::debug!("repeating after the app ended");
                            return;
                        }
                    }
                    Ok(()) | Err(RecvTimeoutError::Disconnected) => return,
                }
            }
        });
        Self { _stop: stop }
    }
}

/// The page's timer, cancelled as it is dropped.
#[cfg(target_arch = "wasm32")]
#[derive(Debug)]
struct Running {
    _interval: gloo_timers::callback::Interval,
}

#[cfg(target_arch = "wasm32")]
impl Running {
    fn start(period: Duration, events: Sender<Event>, event: fn() -> Event) -> Self {
        let millis = u32::try_from(period.as_millis()).unwrap_or(u32::MAX);
        let interval = gloo_timers::callback::Interval::new(millis, move || {
            if events.try_send(event()).is_err() {
                tracing::debug!("repeating after the app ended");
            }
        });
        Self {
            _interval: interval,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_repeats_until_stopped() {
        let (events, received) = async_channel::unbounded();
        let mut repeat = Repeat::default();
        assert!(!repeat.running());
        repeat.start(Duration::from_millis(10), events, || Event::Tick);
        assert!(repeat.running());
        for _ in 0..2 {
            assert!(matches!(received.recv_blocking(), Ok(Event::Tick)));
        }
        repeat.stop();
        assert!(!repeat.running());
        // The thread lets go of the only sender as it stops: once what it sent is read, the
        // line closes, and nothing more comes.
        while received.recv_blocking().is_ok() {}
        assert!(received.is_closed());
    }
}
