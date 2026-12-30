//! The NMOS node: one Device, and per port a Source, a Flow and a Sender (capture).
//!
//! The MXL flow id (`derive_id(seed, "output/<label>/mxl-flow")`) is what the Sender's
//! `auto` resolves to; the IS-04 Source and Device ids are the node's own and are
//! written into the MXL flow definition so the mixer can group the flows.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::Sender as ChannelSender;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mxl_nmos::{
    add_group_hint, media_types, Activation, Cause, Channel, Device, Flow, Format, MxlDomain, Node,
    NodeImplementation, Rational, Receiver, Rejected, ResourceType, Role, Sender, Source,
};
use uuid::Uuid;

use crate::config::Config;
use crate::groups::Port;
use crate::ids::derive_id;
use crate::mxlio::reader::MxlSource;
use crate::mxlio::{domain, Api};
use crate::player::Connection;
use crate::state;

/// The key of the node's one Device.
pub const DEVICE_KEY: &str = "alsa";

/// A resource key from a port label: `Capture 1` becomes `capture-1`.
pub fn port_key(label: &str) -> String {
    label.to_lowercase().replace(' ', "-")
}

/// The ids of one output, for the MXL flow definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputIds {
    pub key: String,
    pub mxl_flow: Uuid,
    pub source: Uuid,
    pub device: Uuid,
}

/// The MXL flow id of an output. The channel count is part of it: a flow that a crashed
/// instance left behind with another channel count can then never be in the way.
pub fn mxl_flow_id(seed: &str, label: &str, channels: usize) -> Uuid {
    derive_id(seed, &format!("output/{label}/{channels}ch/mxl-flow"))
}

/// One playback receiver as the activation handler sees it.
pub struct HubPort {
    pub control: Mutex<ChannelSender<Connection>>,
    pub channels: usize,
    generation: AtomicU64,
    /// Set by the player when the flow has to be opened again.
    pub reconnect: Arc<AtomicBool>,
}

impl HubPort {
    pub fn new(control: ChannelSender<Connection>, channels: usize) -> Self {
        Self {
            control: Mutex::new(control),
            channels,
            generation: AtomicU64::new(0),
            reconnect: Arc::default(),
        }
    }
}

/// What the IS-05 activations of the receivers act on: the playback thread's
/// control channels and what is needed to open a flow.
pub struct Hub {
    pub api: Option<Api>,
    pub stop: Arc<AtomicBool>,
    /// How long one read of a flow may wait.
    pub read_timeout: Duration,
    /// Receiver key to port (playback).
    pub ports: HashMap<String, Arc<HubPort>>,
    /// Sender key to its flow (capture): the switch and the ids it may be activated with.
    pub gates: HashMap<String, Gate>,
    /// Where the domains are looked up when only their id is known (after a restore).
    pub scan_path: PathBuf,
    pub own: PathBuf,
}

/// The flow of a capture sender: `master_enable` switches it, and only its own ids are
/// accepted in an activation.
#[derive(Clone)]
pub struct Gate {
    pub enabled: Arc<AtomicBool>,
    pub flow: Uuid,
    pub domain: Uuid,
}

const RETRY: Duration = Duration::from_millis(500);

impl Hub {
    /// Apply an activation of a sender: only its own flow and domain id are accepted
    /// (none counts as its own), then `master_enable` switches the flow.
    pub fn activate_sender(&self, activation: &Activation) -> Result<(), Rejected> {
        let Some(gate) = self.gates.get(&activation.key) else {
            return Ok(());
        };
        if activation.mxl_flow_id.is_some_and(|id| id != gate.flow)
            || activation.mxl_domain_id.is_some_and(|id| id != gate.domain)
        {
            return Err(Rejected(
                "not the id of this sender's flow or domain".into(),
            ));
        }
        gate.enabled.store(activation.master_enable, Relaxed);
        Ok(())
    }

    /// Apply an activation of a receiver. Never waits for the flow: a flow that does
    /// not exist yet (or a domain that is not there yet, after a restore) is opened by
    /// a short-lived thread as soon as it appears.
    pub fn activate(self: &Arc<Self>, activation: &Activation) -> Result<(), Rejected> {
        let Some(port) = self.ports.get(&activation.key).cloned() else {
            return Err(Rejected(format!("unknown receiver {}", activation.key)));
        };
        // validate first: a refused activation changes nothing
        let target = if activation.master_enable {
            let Some(flow) = activation.mxl_flow_id else {
                return Err(Rejected("the connection names no flow".into()));
            };
            if activation.domain_path.is_none()
                && !(activation.cause == Cause::Restore && activation.mxl_domain_id.is_some())
            {
                return Err(Rejected("the connection names no known domain".into()));
            }
            Some((
                flow,
                activation.domain_path.clone(),
                activation.mxl_domain_id,
            ))
        } else {
            None
        };
        // every activation ends the connect attempts of the one before; the generation
        // changes under the lock, so a stale attempt can never send after it
        let generation = {
            let Ok(tx) = port.control.lock() else {
                return Err(Rejected("receiver is shutting down".into()));
            };
            let generation = port.generation.fetch_add(1, Relaxed) + 1;
            let _ = tx.send(None);
            generation
        };
        let Some((flow, path, domain_id)) = target else {
            return Ok(());
        };
        let hub = self.clone();
        let key = activation.key.clone();
        std::thread::spawn(move || {
            // keeps the receiver connected for as long as this activation stands: opens
            // the flow (waiting for it to appear) and opens it again when the player
            // reports it gone or silent (a sender that restarted creates its flow anew)
            let current = || !hub.stop.load(Relaxed) && port.generation.load(Relaxed) == generation;
            port.reconnect.store(false, Relaxed);
            while current() {
                let mut logged = false;
                let source = loop {
                    if !current() {
                        return;
                    }
                    let path = path.clone().or_else(|| {
                        let id = domain_id?;
                        domain::scan(&hub.scan_path, &hub.own)
                            .into_iter()
                            .find(|d| d.id == id)
                            .map(|d| d.path)
                    });
                    let opened = match (path, &hub.api) {
                        (Some(path), Some(api)) => MxlSource::open(
                            api.clone(),
                            &path,
                            flow,
                            port.channels,
                            hub.read_timeout,
                        ),
                        (Some(_), None) => Err("no MXL library".to_string()),
                        (None, _) => Err("domain not found yet".to_string()),
                    };
                    match opened {
                        Ok(source) => break source,
                        Err(e) => {
                            if !logged {
                                tracing::warn!("receiver {key}: waiting for the flow: {e}");
                                logged = true;
                            }
                            std::thread::sleep(RETRY);
                        }
                    }
                };
                if let Ok(tx) = port.control.lock() {
                    if port.generation.load(Relaxed) != generation {
                        return;
                    }
                    tracing::info!("receiver {key}: connected to flow {flow}");
                    port.reconnect.store(false, Relaxed);
                    let _ = tx.send(Some(Box::new(source)));
                }
                while current() && !port.reconnect.load(Relaxed) {
                    std::thread::sleep(Duration::from_millis(100));
                }
                if current() {
                    tracing::warn!(
                        "receiver {key}: flow {flow} is gone or silent; opening it again"
                    );
                }
            }
        });
        Ok(())
    }
}

/// Create the node with the domain list and the saving of the connections. A
/// playback instance passes its `hub`; the activations of its receivers go there.
pub fn create_node(config: &Config, hub: Option<Arc<Hub>>) -> Result<Node, String> {
    let scan = config.scan_path.clone();
    let own: PathBuf = config.output_domain_dir.clone();
    let state_dir = config.state_dir.clone();
    let implementation = NodeImplementation::new(move |activation| {
        let hub = hub.clone();
        Box::pin(async move {
            tracing::info!(
                resource = %activation.key,
                master_enable = activation.master_enable,
                cause = ?activation.cause,
                "IS-05 activation"
            );
            match (&hub, activation.role) {
                (Some(hub), Role::Receiver) => hub.activate(&activation),
                (Some(hub), Role::Sender) => hub.activate_sender(&activation),
                _ => Ok(()),
            }
        })
    })
    .domains(move || {
        domain::scan(&scan, &own)
            .into_iter()
            .map(|d| MxlDomain {
                id: d.id,
                label: d.label,
                path: d.path,
            })
            .collect()
    })
    .on_connections_changed(move |all| {
        if let Err(e) = state::save_connections(&state_dir, &all) {
            tracing::error!("saving the IS-05 connections failed: {e}");
        }
    });
    let node = Node::new(config.nmos.clone(), implementation).map_err(|e| format!("NMOS: {e}"))?;
    node.insert_device(Device::new(DEVICE_KEY, config.nmos_label.clone()))
        .map_err(|e| format!("NMOS: {e}"))?;
    Ok(node)
}

/// The ids an output of `port` will have on `node`.
pub fn output_ids(node: &Node, seed: &str, port: &Port) -> OutputIds {
    let key = port_key(&port.label);
    OutputIds {
        mxl_flow: mxl_flow_id(seed, &port.label, port.channels as usize),
        source: node.resource_id(ResourceType::Source, &key),
        device: node.resource_id(ResourceType::Device, DEVICE_KEY),
        key,
    }
}

/// Insert the Source, Flow and Sender of a capture port.
pub fn insert_output(
    node: &Node,
    config: &Config,
    port: &Port,
    ids: &OutputIds,
) -> Result<(), String> {
    let e = |e: mxl_nmos::Error| format!("NMOS {}: {e}", port.label);
    let channels = (1..=port.channels)
        .map(|n| Channel::new(format!("{n}")))
        .collect();
    let mut source = Source::audio(ids.key.clone(), DEVICE_KEY, channels);
    source.label = format!("{} {}", config.nmos_label, port.label);
    node.insert_source(source).map_err(e)?;
    let mut flow = Flow::audio(
        ids.key.clone(),
        ids.key.clone(),
        DEVICE_KEY,
        media_types::AUDIO_FLOAT32,
        Rational::new(48_000, 1),
        Some(32),
    );
    flow.label = format!("{} {}", config.nmos_label, port.label);
    node.insert_flow(flow).map_err(e)?;
    let mut sender = Sender::mxl(ids.key.clone(), ids.key.clone(), DEVICE_KEY);
    sender.label = port.label.clone();
    sender.description = format!("{} channel(s) from {}", port.channels, config.alsa_device);
    sender.mxl_flow_id = Some(ids.mxl_flow);
    sender.mxl_domain_id = Some(config.output_domain_id);
    add_group_hint(&mut sender.tags, &config.nmos_label, &port.label);
    node.insert_sender(sender).map_err(e)?;
    Ok(())
}

/// Insert the Receiver of a playback port.
pub fn insert_input(node: &Node, config: &Config, port: &Port) -> Result<(), String> {
    let mut receiver = Receiver::mxl(
        port_key(&port.label),
        DEVICE_KEY,
        Format::Audio,
        vec![media_types::AUDIO_FLOAT32.to_string()],
    );
    receiver.label = port.label.clone();
    // the controller sees at once which senders fit (BCP-004-01)
    receiver.caps.constraint_sets = vec![serde_json::json!({
        "urn:x-nmos:cap:format:channel_count": {"enum": [port.channels]}
    })];
    receiver.description = format!("{} channel(s) to {}", port.channels, config.alsa_device);
    add_group_hint(&mut receiver.tags, &config.nmos_label, &port.label);
    node.insert_receiver(receiver)
        .map_err(|e| format!("NMOS {}: {e}", port.label))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> Config {
        let env = |name: &str| match name {
            "ALSA_DEVICE" => Some("hw:CARD=Example,DEV=0".to_string()),
            "ALSA_DIRECTION" => Some("capture".to_string()),
            "ALSA_CHANNELS" => Some("4".to_string()),
            "CHANNEL_GROUPS" => Some("2,2".to_string()),
            "NMOS_HOST_ADDRESS" => Some("192.0.2.10".to_string()),
            _ => None,
        };
        Config::from_lookup(env).unwrap()
    }

    #[tokio::test]
    async fn the_node_announces_one_sender_per_port() {
        let config = config();
        let node = create_node(&config, None).unwrap();
        let ports = crate::groups::ports(config.direction, &config.groups);
        assert_eq!(ports.len(), 2);
        for port in &ports {
            let ids = output_ids(&node, &config.nmos_seed, port);
            insert_output(&node, &config, port, &ids).unwrap();
        }
        let resources = node.resources();
        let senders: Vec<_> = resources
            .iter()
            .filter(|r| r["transport"] == "urn:x-nmos:transport:mxl" && r.get("flow_id").is_some())
            .collect();
        assert_eq!(senders.len(), 2);
        let text = serde_json::to_string(&resources).unwrap();
        assert!(text.contains("Capture 2"));
    }

    /// One HTTP request to the node, without a client library.
    async fn http(
        addr: std::net::SocketAddr,
        method: &str,
        path: &str,
        body: &str,
    ) -> (u16, String) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        let request = format!(
            "{method} {path} HTTP/1.1\r\nHost: example.com\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).await.unwrap();
        let text = String::from_utf8_lossy(&response).to_string();
        let status = text.split_whitespace().nth(1).unwrap().parse().unwrap();
        (
            status,
            text.split_once("\r\n\r\n")
                .map(|x| x.1)
                .unwrap_or("")
                .to_string(),
        )
    }

    #[tokio::test]
    async fn the_sender_follows_master_enable_and_checks_its_ids() {
        let config = config();
        let ports = crate::groups::ports(config.direction, &config.groups);
        let gate: Arc<AtomicBool> = Arc::new(AtomicBool::new(true));
        let hub = Arc::new(Hub {
            api: None,
            stop: Arc::default(),
            read_timeout: Duration::from_millis(1),
            ports: HashMap::new(),
            gates: HashMap::from([(
                port_key(&ports[0].label),
                Gate {
                    enabled: gate.clone(),
                    flow: mxl_flow_id(&config.nmos_seed, &ports[0].label, 2),
                    domain: config.output_domain_id,
                },
            )]),
            scan_path: PathBuf::from("/nonexistent"),
            own: PathBuf::from("/nonexistent/own"),
        });
        let node = create_node(&config, Some(hub)).unwrap();
        let ids = output_ids(&node, &config.nmos_seed, &ports[0]);
        insert_output(&node, &config, &ports[0], &ids).unwrap();
        let server = node.bind("127.0.0.1:0".parse().unwrap()).await.unwrap();
        let addr = server.local_addr().unwrap();
        tokio::spawn(server.run());
        let id = node.resource_id(ResourceType::Sender, &ids.key);
        let staged = format!("/x-nmos/connection/v1.2/single/senders/{id}/staged");
        let patch = |enable: bool, domain: &str, flow: &str| {
            format!(
                "{{\"master_enable\":{enable},\"activation\":{{\"mode\":\"activate_immediate\"}},\"transport_params\":[{{\"mxl_domain_id\":{domain},\"mxl_flow_id\":{flow}}}]}}"
            )
        };
        // null counts as auto, and master_enable switches the flow
        let (status, body) = http(addr, "PATCH", &staged, &patch(false, "null", "null")).await;
        assert_eq!(status, 200, "{body}");
        assert!(
            !gate.load(Relaxed),
            "master_enable false switches the flow off"
        );
        let (status, body) =
            http(addr, "PATCH", &staged, &patch(true, "\"auto\"", "\"auto\"")).await;
        assert_eq!(status, 200, "{body}");
        assert!(gate.load(Relaxed), "master_enable true switches it on");
        // An activation with ids that are not this sender's is refused and changes nothing.
        // The status is 500 for a foreign flow id (the library maps a refusal of the
        // application to it) and 400 for a foreign domain id; staging or scheduling such
        // ids is accepted by mxl-nmos 0.1.1 and only fails at the activation.
        let foreign = format!("\"{}\"", Uuid::from_u128(7));
        let (status, _) = http(addr, "PATCH", &staged, &patch(false, "null", &foreign)).await;
        assert!(status >= 400, "foreign flow: {status}");
        let (status, _) = http(addr, "PATCH", &staged, &patch(false, &foreign, "null")).await;
        assert!(status >= 400, "foreign domain: {status}");
        assert!(gate.load(Relaxed), "a refused activation switches nothing");
        let bulk = format!(
            "[{{\"id\":\"{id}\",\"params\":{}}}]",
            patch(false, "null", &foreign)
        );
        let (status, body) =
            http(addr, "POST", "/x-nmos/connection/v1.2/bulk/senders", &bulk).await;
        assert_eq!(status, 200, "{body}");
        assert!(
            !body.contains("\"code\":200"),
            "bulk refuses it too: {body}"
        );
        assert!(gate.load(Relaxed));
        node.shutdown(Duration::from_millis(100)).await;
    }

    #[tokio::test]
    async fn a_playback_node_announces_one_receiver_per_port() {
        let env = |name: &str| match name {
            "ALSA_DEVICE" => Some("hw:CARD=Example,DEV=0".to_string()),
            "ALSA_DIRECTION" => Some("playback".to_string()),
            "ALSA_CHANNELS" => Some("4".to_string()),
            "CHANNEL_GROUPS" => Some("2,2".to_string()),
            "NMOS_HOST_ADDRESS" => Some("192.0.2.10".to_string()),
            _ => None,
        };
        let config = Config::from_lookup(env).unwrap();
        let node = create_node(&config, None).unwrap();
        for port in &crate::groups::ports(config.direction, &config.groups) {
            insert_input(&node, &config, port).unwrap();
        }
        let text = serde_json::to_string(&node.resources()).unwrap();
        assert!(text.contains("Playback 1") && text.contains("Playback 2"));
        assert!(text.contains("urn:x-nmos:transport:mxl"));
    }

    #[test]
    fn keys_follow_the_labels() {
        assert_eq!(port_key("Capture 1"), "capture-1");
        assert_eq!(port_key("Playback 12"), "playback-12");
    }

    #[test]
    fn the_flow_id_depends_on_seed_and_label() {
        assert_eq!(
            mxl_flow_id("s", "Capture 1", 2),
            mxl_flow_id("s", "Capture 1", 2)
        );
        assert_ne!(
            mxl_flow_id("s", "Capture 1", 2),
            mxl_flow_id("s", "Capture 2", 2)
        );
        assert_ne!(
            mxl_flow_id("s", "Capture 1", 2),
            mxl_flow_id("t", "Capture 1", 2)
        );
        assert_ne!(
            mxl_flow_id("s", "Capture 1", 2),
            mxl_flow_id("s", "Capture 1", 4)
        );
    }
}
