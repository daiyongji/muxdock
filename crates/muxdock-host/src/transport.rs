//! Bounded Host transport. Relay outage never changes Agent lifetime.

use crate::service::{HostService, Outbound};
use futures_util::{SinkExt, StreamExt};
use muxdock_project_proto::{
    PROJECT_PROTOCOL_VERSION, RELAY_FRAME_MAX_BYTES,
    relay::{ClientToRelay, RelayToClient},
};
use std::{io, sync::atomic::Ordering, time::Duration};
use tokio::{sync::mpsc, time};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async_with_config,
    tungstenite::{Message, protocol::WebSocketConfig},
};

type RelaySocket = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

struct RelayWriter(tokio::task::JoinHandle<io::Result<()>>);

impl Drop for RelayWriter {
    fn drop(&mut self) {
        self.0.abort();
    }
}

pub async fn serve(host: &mut HostService) -> io::Result<()> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let mut delay = 1;
    loop {
        let connection = connected(host);
        tokio::select! {
            result = connection => { if result.is_ok() { delay = 1; } },
            result = tokio::signal::ctrl_c() => {
                result?;
                host.disconnected_all().await;
                return Ok(());
            }
        }
        host.disconnected_all().await;
        if host.fatal {
            return Err(io::Error::other(
                "Host storage failed; controller stopped without stopping runners",
            ));
        }
        tokio::select! {
            () = time::sleep(Duration::from_secs(delay)) => {},
            result = tokio::signal::ctrl_c() => { result?; return Ok(()); }
        }
        delay = (delay * 2).min(15);
    }
}

async fn connected(host: &mut HostService) -> io::Result<()> {
    let socket = register(host).await?;
    let (mut sink, mut source) = socket.split();
    let (tx, mut rx) = mpsc::channel::<Outbound>(32);
    host.outbound_failed.store(false, Ordering::Relaxed);
    host.outgoing = Some(tx);
    let mut writer = RelayWriter(tokio::spawn(async move {
        while let Some(outbound) = rx.recv().await {
            send_packet(&mut sink, &outbound.packet).await?;
        }
        Ok(())
    }));
    let mut tick = time::interval(Duration::from_millis(100));
    tick.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
    let mut heartbeat = time::interval(Duration::from_secs(20));
    let mut last_received = time::Instant::now();
    loop {
        tokio::select! {
            result = &mut writer.0 => return result.map_err(io::Error::other)?,
            message = source.next() => {
                match message {
                    Some(Ok(Message::Text(text))) if text.len() <= RELAY_FRAME_MAX_BYTES => {
                        last_received = time::Instant::now();
                        let message = serde_json::from_str(&text).map_err(io::Error::other)?;
                        host.incoming(message).await?;
                    }
                    Some(Ok(Message::Pong(_) | Message::Ping(_))) => last_received = time::Instant::now(),
                    _ => return Err(io::Error::other("project relay disconnected")),
                }
            }
            _ = tick.tick() => {
                host.tick().await;
                if host.fatal { return Err(io::Error::other("Host state unavailable")); }
                if host.outbound_failed.load(Ordering::Relaxed) { return Err(io::Error::other("relay output queue full; reconnect required")); }
            },
            _ = heartbeat.tick() => {
                if last_received.elapsed() > Duration::from_secs(60)
                    || !host.send_relay(ClientToRelay::Ping)
                    || !host.send_relay(ClientToRelay::ListPeers) {
                    return Err(io::Error::other("project relay heartbeat timeout"));
                }
            }
        }
    }
}

async fn send_packet(
    sink: &mut futures_util::stream::SplitSink<RelaySocket, Message>,
    packet: &ClientToRelay,
) -> io::Result<()> {
    if let ClientToRelay::ToPeer {
        connection_id,
        frame,
    } = packet
        && frame.ciphertext.len() > muxdock_project_proto::framing::CIPHERTEXT_CHUNK_MAX_BYTES
    {
        for chunk in muxdock_project_proto::framing::split_frame(frame).map_err(io::Error::other)? {
            let packet = ClientToRelay::ToPeerChunk {
                connection_id: connection_id.clone(),
                seq: chunk.seq,
                nonce: chunk.nonce,
                total_len: chunk.total_len,
                offset: chunk.offset,
                chunk: chunk.chunk,
            };
            send_frame(sink, &packet).await?;
        }
        return Ok(());
    }
    send_frame(sink, packet).await
}

async fn send_frame(
    sink: &mut futures_util::stream::SplitSink<RelaySocket, Message>,
    packet: &ClientToRelay,
) -> io::Result<()> {
    let text = serde_json::to_string(packet).map_err(io::Error::other)?;
    if text.len() > RELAY_FRAME_MAX_BYTES {
        return Err(io::Error::other("outgoing frame exceeds limit"));
    }
    time::timeout(
        Duration::from_secs(5),
        sink.send(Message::Text(text.into())),
    )
    .await
    .map_err(io::Error::other)?
    .map_err(io::Error::other)
}

async fn register(host: &HostService) -> io::Result<RelaySocket> {
    let socket_config = WebSocketConfig::default()
        .max_message_size(Some(RELAY_FRAME_MAX_BYTES))
        .max_frame_size(Some(RELAY_FRAME_MAX_BYTES));
    let (mut socket, _) = time::timeout(
        Duration::from_secs(10),
        connect_async_with_config(&host.config.broker_url, Some(socket_config), true),
    )
    .await
    .map_err(io::Error::other)?
    .map_err(io::Error::other)?;
    socket
        .send(Message::Text(
            serde_json::to_string(&ClientToRelay::HostHello {
                version: PROJECT_PROTOCOL_VERSION,
                public_key: host.key.public_key_hex(),
            })
            .map_err(io::Error::other)?
            .into(),
        ))
        .await
        .map_err(io::Error::other)?;
    let message = time::timeout(Duration::from_secs(10), socket.next())
        .await
        .map_err(io::Error::other)?;
    let Some(Ok(Message::Text(text))) = message else {
        return Err(io::Error::other("Host challenge missing"));
    };
    let RelayToClient::Challenge {
        ephemeral_public_key,
        challenge,
    } = serde_json::from_str(&text).map_err(io::Error::other)?
    else {
        return Err(io::Error::other("invalid Host challenge"));
    };
    let proof = host
        .key
        .prove_host(&ephemeral_public_key, &challenge)
        .map_err(io::Error::other)?;
    socket
        .send(Message::Text(
            serde_json::to_string(&ClientToRelay::HostProof { proof })
                .map_err(io::Error::other)?
                .into(),
        ))
        .await
        .map_err(io::Error::other)?;
    let ready = time::timeout(Duration::from_secs(10), socket.next())
        .await
        .map_err(io::Error::other)?;
    let Some(Ok(Message::Text(text))) = ready else {
        return Err(io::Error::other("Host registration failed"));
    };
    if !matches!(serde_json::from_str::<RelayToClient>(&text), Ok(RelayToClient::HostReady { host_id }) if host_id == host.id)
    {
        return Err(io::Error::other("Host identity registration mismatch"));
    }
    Ok(socket)
}
