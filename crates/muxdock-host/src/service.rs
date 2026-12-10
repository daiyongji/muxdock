//! Single-writer project controller. Its exit never stops independent runners.

use crate::{
    config::HostConfig,
    store::{Store, now_ms},
};
use muxdock_project_proto::{
    api::{ApiError, ErrorCode, Event, HostMessage, ParticipantRole, Request, Response},
    crypto::{
        ChannelContext, HybridHostSecret, KeyPair, SecureChannel, host_id, hybrid_nonce,
        offers_hybrid,
    },
    relay::{ClientToRelay, RelayToClient},
};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};

pub(crate) struct Outbound {
    pub packet: ClientToRelay,
    _budget: OwnedSemaphorePermit,
}

#[derive(Clone)]
pub(crate) enum Authorization {
    Admin { actor: String, expires_at_ms: u64 },
    Participant(String),
}

pub(crate) struct Peer {
    pub public_key: String,
    pub channel: SecureChannel,
    pub authorization: Option<Authorization>,
    pub attached: BTreeMap<String, (String, u64)>,
    pub connected_at_ms: u64,
    /// Ephemeral secrets of a hybrid upgrade whose answer has not arrived
    /// (ADR-0271). Nothing but the offer is sent to the peer meanwhile.
    pub hybrid: Option<HybridHostSecret>,
}

/// Controller state is serialized on its async actor, including permission changes.
pub struct HostService {
    pub(crate) config: HostConfig,
    pub(crate) store: Store,
    pub(crate) key: KeyPair,
    pub(crate) id: String,
    pub(crate) peers: HashMap<String, Peer>,
    pub(crate) controllers: HashMap<String, String>,
    pub(crate) control_requests: HashMap<(String, String), String>,
    pub(crate) bound_runners: HashSet<String>,
    pub(crate) uploads: HashMap<String, crate::uploads::HostUpload>,
    /// The last accepted `Input` of each session, by run (ADR-0287).
    pub(crate) last_input: HashMap<String, (String, std::time::Instant)>,
    pub(crate) rollouts: crate::transcript::RolloutCache,
    pub(crate) outgoing: Option<mpsc::Sender<Outbound>>,
    outbound_budget: Arc<Semaphore>,
    pub(crate) fatal: bool,
    pub(crate) outbound_failed: AtomicBool,
    pub(crate) ticks: u64,
}

impl HostService {
    /// Open an initialized Host using its exclusive durable controller lock.
    /// # Errors
    /// Fails if state/configuration is invalid or another controller is alive.
    pub fn open(state_dir: &std::path::Path) -> io::Result<Self> {
        let config = HostConfig::load(state_dir)?;
        let store = Store::open(state_dir)?;
        let key = KeyPair::from_secret_bytes(&store.state.host_secret).map_err(io::Error::other)?;
        let id = host_id(&key.public_key_hex()).map_err(io::Error::other)?;
        Ok(Self {
            config,
            store,
            key,
            id,
            peers: HashMap::new(),
            controllers: HashMap::new(),
            control_requests: HashMap::new(),
            bound_runners: HashSet::new(),
            uploads: HashMap::new(),
            last_input: HashMap::new(),
            rollouts: crate::transcript::RolloutCache::default(),
            outgoing: None,
            outbound_budget: Arc::new(Semaphore::new(64 * 1024 * 1024)),
            fatal: false,
            outbound_failed: AtomicBool::new(false),
            ticks: 0,
        })
    }

    /// Maintain a single configured relay connection, without replaying requests.
    /// # Errors
    /// Returns only on persistence/configuration failure; network failures retry.
    pub async fn serve(&mut self) -> io::Result<()> {
        crate::transport::serve(self).await
    }

    pub(crate) fn send_relay(&self, message: ClientToRelay) -> bool {
        let Some(sender) = &self.outgoing else {
            return false;
        };
        let retained = match &message {
            ClientToRelay::ToPeer {
                connection_id,
                frame,
            } => frame.ciphertext.len() + frame.nonce.len() + connection_id.len() + 128,
            _ => 4096,
        };
        let Ok(retained) = u32::try_from(retained) else {
            self.outbound_failed.store(true, Ordering::Relaxed);
            return false;
        };
        let Ok(permit) = Arc::clone(&self.outbound_budget).try_acquire_many_owned(retained) else {
            self.outbound_failed.store(true, Ordering::Relaxed);
            return false;
        };
        let sent = sender
            .try_send(Outbound {
                packet: message,
                _budget: permit,
            })
            .is_ok();
        if !sent {
            self.outbound_failed.store(true, Ordering::Relaxed);
        }
        sent
    }

    pub(crate) fn send_message(&mut self, connection: &str, message: &HostMessage) -> bool {
        let Some(peer) = self.peers.get_mut(connection) else {
            return false;
        };
        if peer.hybrid.is_some() {
            return false;
        }
        let Ok(bytes) = serde_json::to_vec(message) else {
            return false;
        };
        let Ok(frame) = peer.channel.seal(&bytes) else {
            return false;
        };
        self.send_relay(ClientToRelay::ToPeer {
            connection_id: connection.into(),
            frame,
        })
    }

    pub(crate) fn event(&mut self, connection: &str, event: Event) {
        if !self.send_message(connection, &HostMessage::Event { event }) {
            self.send_relay(ClientToRelay::DisconnectPeer {
                connection_id: connection.into(),
            });
        }
    }

    pub(crate) fn broadcast(&mut self, project: &str, event: &Event) {
        let recipients: Vec<_> = self
            .peers
            .keys()
            .filter(|id| self.access(id, project).is_ok())
            .cloned()
            .collect();
        for id in recipients {
            self.event(&id, event.clone());
        }
    }

    pub(crate) fn commit(&mut self) -> Result<(), ApiError> {
        if self.fatal {
            return Err(error(ErrorCode::Unavailable, "Host storage is unavailable"));
        }
        if self.store.save().is_err() {
            self.fatal = true;
            return Err(error(
                ErrorCode::Unavailable,
                "Host could not persist the operation; reconnect to check its result",
            ));
        }
        Ok(())
    }

    pub(crate) fn actor(&self, connection: &str) -> Result<(String, bool), ApiError> {
        let peer = self.peers.get(connection).ok_or_else(unauthorized)?;
        match &peer.authorization {
            Some(Authorization::Admin {
                actor,
                expires_at_ms,
            }) if *expires_at_ms > now_ms() => Ok((actor.clone(), true)),
            Some(Authorization::Participant(id)) => {
                let participant = self
                    .store
                    .state
                    .participants
                    .get(id)
                    .ok_or_else(unauthorized)?;
                if participant.dto.revoked
                    || participant.expires_at_ms <= now_ms()
                    || participant.public_key != peer.public_key
                {
                    return Err(unauthorized());
                }
                Ok((id.clone(), false))
            }
            _ => Err(unauthorized()),
        }
    }

    pub(crate) fn admin(&self, connection: &str) -> Result<String, ApiError> {
        let (actor, admin) = self.actor(connection)?;
        if admin {
            Ok(actor)
        } else {
            Err(error(
                ErrorCode::Forbidden,
                "Host management capability required",
            ))
        }
    }

    pub(crate) fn access(
        &self,
        connection: &str,
        project: &str,
    ) -> Result<(String, bool), ApiError> {
        let (actor, admin) = self.actor(connection)?;
        if !self.store.state.projects.contains_key(project) {
            return Err(error(ErrorCode::NotFound, "Project not found"));
        }
        if admin
            || self
                .store
                .state
                .participants
                .get(&actor)
                .is_some_and(|p| p.dto.project_id == project)
        {
            Ok((actor, admin))
        } else {
            Err(error(
                ErrorCode::Forbidden,
                "This device has no access to that project",
            ))
        }
    }

    pub(crate) fn engineer(
        &self,
        connection: &str,
        project: &str,
    ) -> Result<(String, bool), ApiError> {
        let (actor, admin) = self.access(connection, project)?;
        if admin
            || self
                .store
                .state
                .participants
                .get(&actor)
                .is_some_and(|p| p.dto.role == ParticipantRole::Engineer)
        {
            Ok((actor, admin))
        } else {
            Err(error(ErrorCode::Forbidden, "This invitation is view-only"))
        }
    }

    /// Create the Host end of a new peer channel and, when the peer's nonce
    /// asks for it, send the hybrid offer right behind the hello (ADR-0271).
    async fn peer_joined(
        &mut self,
        connection_id: String,
        mut device_public_key: String,
        peer_nonce: String,
    ) -> io::Result<()> {
        self.disconnected(&connection_id).await;
        device_public_key.make_ascii_lowercase();
        // Always advertise the hybrid upgrade; it runs only when the
        // peer's nonce advertises it too (older clients stay classical).
        let host_nonce = hybrid_nonce().map_err(io::Error::other)?;
        let peer_upgrades = offers_hybrid(&peer_nonce);
        let context = ChannelContext {
            connection_id: connection_id.clone(),
            peer_nonce,
            host_nonce: host_nonce.clone(),
        };
        let mut channel = SecureChannel::new_host(&self.key, &device_public_key, &context)
            .map_err(io::Error::other)?;
        let (hybrid, offer) = if peer_upgrades {
            let secret = HybridHostSecret::generate().map_err(io::Error::other)?;
            let offer = channel
                .seal_hybrid_offer(&secret)
                .map_err(io::Error::other)?;
            (Some(secret), Some(offer))
        } else {
            (None, None)
        };
        self.peers.insert(
            connection_id.clone(),
            Peer {
                public_key: device_public_key,
                channel,
                authorization: None,
                attached: BTreeMap::new(),
                connected_at_ms: now_ms(),
                hybrid,
            },
        );
        if !self.send_relay(ClientToRelay::ToPeerHello {
            connection_id: connection_id.clone(),
            host_nonce,
        }) {
            return Err(io::Error::other("Host relay queue full"));
        }
        if let Some(frame) = offer
            && !self.send_relay(ClientToRelay::ToPeer {
                connection_id,
                frame,
            })
        {
            return Err(io::Error::other("Host relay queue full"));
        }
        Ok(())
    }

    pub(crate) async fn incoming(&mut self, message: RelayToClient) -> io::Result<()> {
        match message {
            RelayToClient::PeerJoined {
                connection_id,
                device_public_key,
                peer_nonce,
            } => {
                self.peer_joined(connection_id, device_public_key, peer_nonce)
                    .await?;
            }
            RelayToClient::PeerLeft { connection_id } => self.disconnected(&connection_id).await,
            RelayToClient::PeerList { connection_ids } => {
                if connection_ids.len() > 128 {
                    return Err(io::Error::other("Invalid peer directory"));
                }
                let stale: Vec<_> = self
                    .peers
                    .keys()
                    .filter(|id| !connection_ids.contains(id))
                    .cloned()
                    .collect();
                for id in stale {
                    self.disconnected(&id).await;
                }
            }
            RelayToClient::FromPeer {
                connection_id,
                frame,
            } => {
                let Some(peer) = self.peers.get_mut(&connection_id) else {
                    return Ok(());
                };
                if let Some(secret) = peer.hybrid.take() {
                    if peer.channel.finish_hybrid(&secret, &frame).is_err() {
                        self.disconnected(&connection_id).await;
                        self.send_relay(ClientToRelay::DisconnectPeer { connection_id });
                    }
                    return self.transport_health();
                }
                let request = peer
                    .channel
                    .open(&frame)
                    .ok()
                    .and_then(|bytes| serde_json::from_slice::<Request>(&bytes).ok());
                let Some(request) = request else {
                    self.disconnected(&connection_id).await;
                    self.send_relay(ClientToRelay::DisconnectPeer { connection_id });
                    return Ok(());
                };
                let result = match request.validate() {
                    Ok(()) => self.execute(&connection_id, request.command).await,
                    Err(error) => Err(error),
                };
                if !self.send_message(
                    &connection_id,
                    &HostMessage::Response {
                        response: Response {
                            id: request.id,
                            result,
                        },
                    },
                ) {
                    self.disconnected(&connection_id).await;
                    self.send_relay(ClientToRelay::DisconnectPeer { connection_id });
                }
            }
            RelayToClient::Pong | RelayToClient::HostReady { .. } => {}
            RelayToClient::Error { .. } => {
                return Err(io::Error::other(
                    "project relay rejected the Host connection",
                ));
            }
            _ => return Err(io::Error::other("unexpected project relay message")),
        }
        self.transport_health()
    }

    fn transport_health(&self) -> io::Result<()> {
        if self.fatal {
            return Err(io::Error::other("Host persistence failure"));
        }
        if self.outbound_failed.load(Ordering::Relaxed) {
            return Err(io::Error::other(
                "Host relay queue unavailable; fresh channels required",
            ));
        }
        Ok(())
    }

    pub(crate) async fn disconnected(&mut self, connection: &str) {
        self.peers.remove(connection);
        self.drop_uploads(connection);
        self.control_requests.retain(|_, value| value != connection);
        let sessions: Vec<_> = self
            .controllers
            .iter()
            .filter(|(_, id)| *id == connection)
            .map(|(id, _)| id.clone())
            .collect();
        for session in sessions {
            let _ = self.assign_control(&session, None).await;
        }
    }

    pub(crate) async fn disconnected_all(&mut self) {
        let connections: Vec<_> = self.peers.keys().cloned().collect();
        for connection in connections {
            self.disconnected(&connection).await;
        }
        self.outgoing = None;
    }
}

pub(crate) fn error(code: ErrorCode, message: impl Into<String>) -> ApiError {
    ApiError {
        code,
        message: message.into(),
    }
}
pub(crate) fn unauthorized() -> ApiError {
    error(
        ErrorCode::Unauthorized,
        "Join this project or supply its Host management capability",
    )
}
pub(crate) fn unavailable() -> ApiError {
    error(
        ErrorCode::Unavailable,
        "The session runner is unavailable; its operation result is not assumed",
    )
}
