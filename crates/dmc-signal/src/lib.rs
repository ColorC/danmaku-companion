//! Trait-only interface crate for signal sources that emit [`dmc_core::Event`]s.
//!
//! Concrete implementations (MaaFramework plugin bridge, WGC + ROI OCR, mpv/CDP
//! video sync, local IPC, etc.) live in separate crates.

use dmc_core::{Event, EventSource};
use thiserror::Error;

/// Errors returned by [`SignalSource`] and [`SignalSink`] implementations.
#[derive(Debug, Error)]
pub enum SignalError {
    #[error("signal source unavailable: {0}")]
    Unavailable(String),
    #[error("signal source disconnected: {0}")]
    Disconnected(String),
    #[error("signal protocol error: {0}")]
    Protocol(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Other(String),
}

/// Static capability flags describing how a [`SignalSource`] operates.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SignalCapabilities {
    /// True when reusing an upstream tool's cached frame/recognition without extra capture.
    pub zero_extra_capture: bool,
    /// True when the source pushes events asynchronously instead of polling frames.
    pub push_driven: bool,
    /// True when the source already supplies OCR/recognition results.
    pub provides_ocr: bool,
    /// Optional game ID this source is bound to (`None` = multi-game).
    pub game_filter: Option<String>,
}

/// Push destination for signal producers running on background threads or callbacks.
pub trait SignalSink: Send {
    fn emit(&mut self, event: Event) -> Result<(), SignalError>;
}

/// Unified trait implemented by all signal sources (MAA plugin, WGC+OCR, mpv/CDP, IPC, replay).
pub trait SignalSource: Send {
    /// Stable instance identifier (e.g. `"maaend-plugin"`, `"wgc-arknights"`, `"mpv-ipc"`).
    fn id(&self) -> &str;

    /// Logical category corresponding to [`EventSource`].
    fn source_kind(&self) -> EventSource;

    /// Advertised runtime capabilities for scheduling/priority decisions.
    fn capabilities(&self) -> SignalCapabilities {
        SignalCapabilities::default()
    }

    /// Initialize resources (open pipes, bind window, load models).
    fn start(&mut self) -> Result<(), SignalError>;

    /// Drain newly observed events into `out` without allocating a new buffer per poll.
    ///
    /// Returns the number of events appended to `out`.
    fn poll(&mut self, out: &mut Vec<Event>) -> Result<usize, SignalError>;

    /// Gracefully release resources.
    fn stop(&mut self) -> Result<(), SignalError>;
}

/// Optional push-based extension for sources that can emit directly into a [`SignalSink`].
pub trait PushSignalSource: SignalSource {
    fn attach_sink(&mut self, sink: Box<dyn SignalSink>) -> Result<(), SignalError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    struct DummySource {
        emitted: bool,
    }

    impl SignalSource for DummySource {
        fn id(&self) -> &str {
            "dummy"
        }

        fn source_kind(&self) -> EventSource {
            EventSource::Replay
        }

        fn start(&mut self) -> Result<(), SignalError> {
            Ok(())
        }

        fn poll(&mut self, out: &mut Vec<Event>) -> Result<usize, SignalError> {
            if self.emitted {
                return Ok(0);
            }
            self.emitted = true;
            out.push(Event::new(EventSource::Replay, "generic", "ping", 0.0));
            Ok(1)
        }

        fn stop(&mut self) -> Result<(), SignalError> {
            Ok(())
        }
    }

    #[test]
    fn signal_source_is_object_safe() {
        let mut src: Box<dyn SignalSource> = Box::new(DummySource { emitted: false });
        src.start().unwrap();
        let mut buf = Vec::new();
        assert_eq!(src.poll(&mut buf).unwrap(), 1);
        assert_eq!(buf.len(), 1);
        assert_eq!(src.poll(&mut buf).unwrap(), 0);
        src.stop().unwrap();
    }
}
