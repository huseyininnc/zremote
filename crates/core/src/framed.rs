use anyhow::{Context, Result};
use quinn::{RecvStream, SendStream};
use serde::Serialize;
use serde::de::DeserializeOwned;
use zremote_proto::{decode_payload, encode_frame, frame_len};

pub async fn write_msg<T: Serialize>(send: &mut SendStream, msg: &T) -> Result<()> {
    let frame = encode_frame(msg)?;
    send.write_all(&frame).await.context("writing frame")?;
    Ok(())
}

/// Reads one message. Returns `None` when the peer finished the stream cleanly.
pub async fn read_msg<T: DeserializeOwned>(recv: &mut RecvStream) -> Result<Option<T>> {
    let mut header = [0u8; 4];
    match recv.read_exact(&mut header).await {
        Ok(()) => {}
        Err(quinn::ReadExactError::FinishedEarly(0)) => return Ok(None),
        Err(e) => return Err(e).context("reading frame header"),
    }
    let mut payload = vec![0u8; frame_len(header)?];
    recv.read_exact(&mut payload)
        .await
        .context("reading frame payload")?;
    Ok(Some(decode_payload(&payload)?))
}
