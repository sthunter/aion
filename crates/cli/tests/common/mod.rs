//! What more than one of these test programs needs.

use std::time::{Duration, Instant};

use coremidi::Client;

/// How long to keep asking CoreMIDI for a client that it refuses.
const REFUSED: Duration = Duration::from_secs(10);

/// A client of CoreMIDI, which can refuse one for a while.
pub fn client(name: &str) -> Client {
    let deadline = Instant::now() + REFUSED;
    loop {
        match Client::new(name) {
            Ok(client) => return client,
            Err(status) => assert!(
                Instant::now() < deadline,
                "CoreMIDI still refused a client after {REFUSED:?}: error {status}"
            ),
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}
