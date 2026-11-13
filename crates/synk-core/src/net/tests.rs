//! Test support that needs iroh directly (kept inside `net`).

use std::fmt;

/// An in-process iroh relay (iroh's test utilities, self-signed TLS), standing in for
/// the Synk relay. Stops when dropped.
pub(crate) struct TestRelay {
    url: String,
    _server: Box<dyn std::any::Any + Send>,
}

impl fmt::Debug for TestRelay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "TestRelay({})", self.url)
    }
}

impl TestRelay {
    pub(crate) async fn start() -> Self {
        let (_map, url, server) = iroh::test_utils::run_relay_server()
            .await
            .expect("test relay starts");
        Self {
            url: url.to_string(),
            _server: Box::new(server),
        }
    }

    pub(crate) fn url(&self) -> String {
        self.url.clone()
    }
}
