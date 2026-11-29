//! A gate before a provider: what a caller changes in a request before a model sees it.

use std::sync::Arc;

use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::{Event, Provider, Request};

/// Looks at a request before it is sent, and may change it.
pub type Check = Box<dyn Fn(&mut Request) + Send + Sync>;

/// `provider` behind a gate: every request first passes `check`.
pub fn gated(provider: Arc<dyn Provider>, check: Check) -> Arc<dyn Provider> {
    Arc::new(Gated { provider, check })
}

struct Gated {
    provider: Arc<dyn Provider>,
    check: Check,
}

impl Provider for Gated {
    fn stream(&self, mut request: Request, cancel: CancellationToken) -> mpsc::Receiver<Event> {
        (self.check)(&mut request);
        self.provider.stream(request, cancel)
    }
}
