use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use quinn::{Connection, Endpoint, MtuDiscoveryConfig, TransportConfig};
use rustls::pki_types::CertificateDer;

use crate::tls::{AnyClientCert, PinnedServer, provider};
use crate::{Fingerprint, Identity};

pub const ALPN: &[u8] = b"zremote/1";

/// The agent's own certificate carries this name; clients do not check it.
const SERVER_NAME: &str = "zremote-agent";

fn transport_config() -> Arc<TransportConfig> {
    let mut t = TransportConfig::default();
    t.keep_alive_interval(Some(Duration::from_secs(5)));
    t.max_idle_timeout(Some(Duration::from_secs(10).try_into().expect("fits")))
        .initial_rtt(Duration::from_millis(30));
    // tailscale0 has MTU 1280: 1280 - 20 (IPv4) - 8 (UDP) leaves 1252 bytes of UDP payload.
    let mut mtu = MtuDiscoveryConfig::default();
    mtu.upper_bound(1252);
    t.mtu_discovery_config(Some(mtu));
    Arc::new(t)
}

pub fn server_endpoint(identity: &Identity, bind: SocketAddr) -> Result<Endpoint> {
    let provider = provider();
    let verifier = Arc::new(AnyClientCert {
        algs: provider.signature_verification_algorithms,
    });
    let mut tls = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_client_cert_verifier(verifier)
        .with_single_cert(vec![identity.rustls_cert()], identity.rustls_key())
        .context("loading agent certificate")?;
    tls.alpn_protocols = vec![ALPN.to_vec()];
    let mut config = quinn::ServerConfig::with_crypto(Arc::new(QuicServerConfig::try_from(tls)?));
    config.transport_config(transport_config());
    Endpoint::server(config, bind).with_context(|| format!("binding UDP {bind}"))
}

/// A client endpoint on an ephemeral port. Server pins are given per connection.
pub fn client_endpoint(bind: SocketAddr) -> Result<Endpoint> {
    Endpoint::client(bind).with_context(|| format!("binding UDP {bind}"))
}

pub async fn connect(
    endpoint: &Endpoint,
    identity: &Identity,
    addr: SocketAddr,
    server_fingerprint: Fingerprint,
) -> Result<Connection> {
    let provider = provider();
    let verifier = Arc::new(PinnedServer {
        fingerprint: server_fingerprint,
        algs: provider.signature_verification_algorithms,
    });
    let mut tls = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_client_auth_cert(vec![identity.rustls_cert()], identity.rustls_key())
        .context("loading device certificate")?;
    tls.alpn_protocols = vec![ALPN.to_vec()];
    let mut config = quinn::ClientConfig::new(Arc::new(QuicClientConfig::try_from(tls)?));
    config.transport_config(transport_config());
    let conn = endpoint
        .connect_with(config, addr, SERVER_NAME)?
        .await
        .with_context(|| format!("connecting to {addr}"))?;
    Ok(conn)
}

/// Fingerprint of the certificate the peer presented during the handshake.
pub fn peer_fingerprint(conn: &Connection) -> Result<Fingerprint> {
    let certs = conn
        .peer_identity()
        .and_then(|id| id.downcast::<Vec<CertificateDer<'static>>>().ok())
        .ok_or_else(|| anyhow!("peer presented no certificate"))?;
    let leaf = certs
        .first()
        .ok_or_else(|| anyhow!("peer certificate chain is empty"))?;
    Ok(Fingerprint::of(leaf))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{read_msg, write_msg};
    use zremote_proto::{ClientMsg, PROTOCOL_VERSION};

    fn localhost() -> SocketAddr {
        "127.0.0.1:0".parse().unwrap()
    }

    #[tokio::test]
    async fn pinned_connection_exchanges_messages() {
        let server_id = Identity::generate(SERVER_NAME).unwrap();
        let phone_id = Identity::generate("phone").unwrap();
        let server = server_endpoint(&server_id, localhost()).unwrap();
        let addr = server.local_addr().unwrap();

        let expected_phone = phone_id.fingerprint();
        let accept = tokio::spawn(async move {
            let conn = server.accept().await.unwrap().await.unwrap();
            assert_eq!(peer_fingerprint(&conn).unwrap(), expected_phone);
            let (_send, mut recv) = conn.accept_bi().await.unwrap();
            let msg: ClientMsg = read_msg(&mut recv).await.unwrap().unwrap();
            assert!(read_msg::<ClientMsg>(&mut recv).await.unwrap().is_none());
            msg
        });

        let client = client_endpoint(localhost()).unwrap();
        let conn = connect(&client, &phone_id, addr, server_id.fingerprint())
            .await
            .unwrap();
        assert_eq!(peer_fingerprint(&conn).unwrap(), server_id.fingerprint());
        let (mut send, _recv) = conn.open_bi().await.unwrap();
        let hello = ClientMsg::Hello {
            protocol_version: PROTOCOL_VERSION,
            device_name: "phone".into(),
            pairing_token: None,
        };
        write_msg(&mut send, &hello).await.unwrap();
        send.finish().unwrap();

        assert_eq!(accept.await.unwrap(), hello);
    }

    #[tokio::test]
    async fn wrong_server_fingerprint_is_refused() {
        let server_id = Identity::generate(SERVER_NAME).unwrap();
        let server = server_endpoint(&server_id, localhost()).unwrap();
        let addr = server.local_addr().unwrap();
        tokio::spawn(async move {
            while let Some(incoming) = server.accept().await {
                let _ = incoming.await;
            }
        });

        let client = client_endpoint(localhost()).unwrap();
        let phone_id = Identity::generate("phone").unwrap();
        let err = connect(&client, &phone_id, addr, Fingerprint([0; 32]))
            .await
            .unwrap_err();
        assert!(
            format!("{err:#}").contains("fingerprint mismatch"),
            "unexpected error: {err:#}"
        );
    }
}
