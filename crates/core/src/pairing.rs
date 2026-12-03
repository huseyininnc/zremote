use std::net::SocketAddr;

use crate::Fingerprint;

/// What the phone learns from the QR code: where the agent listens, which certificate
/// it must present, and a one-time token that admits a new device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairingCode {
    pub addr: SocketAddr,
    pub server_fingerprint: Fingerprint,
    pub token: String,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum PairingError {
    #[error("not a zremote pairing code")]
    Scheme,
    #[error("missing or invalid field `{0}`")]
    Field(&'static str),
}

const PREFIX: &str = "zremote://pair?";

impl PairingCode {
    pub fn new_token() -> String {
        let mut bytes = [0u8; 16];
        getrandom::fill(&mut bytes).expect("OS random source unavailable");
        hex::encode(bytes)
    }

    pub fn to_uri(&self) -> String {
        format!(
            "{PREFIX}a={}&fp={}&t={}",
            self.addr, self.server_fingerprint, self.token
        )
    }

    pub fn parse(uri: &str) -> Result<Self, PairingError> {
        let query = uri
            .trim()
            .strip_prefix(PREFIX)
            .ok_or(PairingError::Scheme)?;
        let (mut addr, mut fp, mut token) = (None, None, None);
        for pair in query.split('&') {
            match pair.split_once('=') {
                Some(("a", v)) => addr = v.parse::<SocketAddr>().ok(),
                Some(("fp", v)) => fp = Fingerprint::from_hex(v),
                Some(("t", v)) if !v.is_empty() => token = Some(v.to_owned()),
                _ => {}
            }
        }
        Ok(Self {
            addr: addr.ok_or(PairingError::Field("a"))?,
            server_fingerprint: fp.ok_or(PairingError::Field("fp"))?,
            token: token.ok_or(PairingError::Field("t"))?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uri_roundtrip() {
        let code = PairingCode {
            addr: "100.64.0.1:47800".parse().unwrap(),
            server_fingerprint: Fingerprint([7; 32]),
            token: PairingCode::new_token(),
        };
        assert_eq!(PairingCode::parse(&code.to_uri()), Ok(code));
    }

    #[test]
    fn rejects_bad_codes() {
        assert_eq!(PairingCode::parse("https://x"), Err(PairingError::Scheme));
        assert_eq!(
            PairingCode::parse("zremote://pair?a=1.2.3.4:5&t=x"),
            Err(PairingError::Field("fp"))
        );
    }
}
