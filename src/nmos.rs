//! The NMOS node: one Device, and per port a Source, a Flow and a Sender (capture).
//!
//! The MXL flow id (`derive_id(seed, "output/<label>/mxl-flow")`) is what the Sender's
//! `auto` resolves to; the IS-04 Source and Device ids are the node's own and are
//! written into the MXL flow definition so the mixer can group the flows.

use std::path::PathBuf;

use mxl_nmos::{
    add_group_hint, media_types, Channel, Device, Flow, MxlDomain, Node, NodeImplementation,
    Rational, ResourceType, Sender, Source,
};
use uuid::Uuid;

use crate::config::Config;
use crate::groups::Port;
use crate::ids::derive_id;
use crate::mxlio::domain;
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

pub fn mxl_flow_id(seed: &str, label: &str) -> Uuid {
    derive_id(seed, &format!("output/{label}/mxl-flow"))
}

/// Create the node with the domain list and the saving of the connections.
pub fn create_node(config: &Config) -> Result<Node, String> {
    let scan = config.scan_path.clone();
    let own: PathBuf = config.output_domain_dir.clone();
    let state_dir = config.state_dir.clone();
    let implementation = NodeImplementation::new(|activation| {
        Box::pin(async move {
            tracing::info!(
                resource = %activation.key,
                master_enable = activation.master_enable,
                cause = ?activation.cause,
                "IS-05 activation"
            );
            Ok(())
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
        mxl_flow: mxl_flow_id(seed, &port.label),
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
        let node = create_node(&config).unwrap();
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

    #[test]
    fn keys_follow_the_labels() {
        assert_eq!(port_key("Capture 1"), "capture-1");
        assert_eq!(port_key("Playback 12"), "playback-12");
    }

    #[test]
    fn the_flow_id_depends_on_seed_and_label() {
        assert_eq!(mxl_flow_id("s", "Capture 1"), mxl_flow_id("s", "Capture 1"));
        assert_ne!(mxl_flow_id("s", "Capture 1"), mxl_flow_id("s", "Capture 2"));
        assert_ne!(mxl_flow_id("s", "Capture 1"), mxl_flow_id("t", "Capture 1"));
    }
}
