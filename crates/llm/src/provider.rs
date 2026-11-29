//! The one interface every dialect and the faux provider implement.

use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::{Event, Request};

/// The bound on every provider's event channel.
pub const STREAM_CAPACITY: usize = 64;

/// A model endpoint.
pub trait Provider: Send + Sync {
    /// Starts a call and returns its events.
    ///
    /// The stream ends with exactly one `Event::Stop`, also on errors and on cancellation.
    /// A stream that closes without one is a bug in the provider.
    fn stream(&self, request: Request, cancel: CancellationToken) -> mpsc::Receiver<Event>;
}
