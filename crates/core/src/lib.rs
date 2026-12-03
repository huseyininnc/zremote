//! QUIC transport, identities and pairing, shared by the agent and the phone client.

mod framed;
mod identity;
mod pairing;
mod tls;
mod transport;
mod trust;

pub use framed::{read_msg, write_msg};
pub use identity::{Fingerprint, Identity};
pub use pairing::{PairingCode, PairingError};
pub use transport::{ALPN, client_endpoint, connect, peer_fingerprint, server_endpoint};
pub use trust::TrustStore;
