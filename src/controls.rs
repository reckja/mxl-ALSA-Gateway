//! The mixer controls of the card (gain, phantom power, pad, mute …) as seen by ALSA,
//! for the web page and the REST API.
//!
//! Reading is on by default, writing needs `GATEWAY_CONTROLS=rw`. Switching phantom power
//! off is always allowed; switching it on needs `GATEWAY_CONTROLS_PHANTOM=on` and an
//! explicit confirmation in the request.

use alsa::mixer::{Mixer, Selem, SelemChannelId};
use serde_json::{json, Value};

/// What the web side may do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Off,
    ReadOnly,
    ReadWrite,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    Gain,
    Phantom,
    Pad,
    Mute,
    Other,
}

impl Class {
    fn of(name: &str) -> Self {
        let n = name.to_ascii_lowercase();
        if n.contains("phantom") || n.contains("48v") {
            Class::Phantom
        } else if n.split(|c: char| !c.is_alphanumeric()).any(|w| w == "pad") {
            Class::Pad
        } else if n.contains("mute") {
            Class::Mute
        } else if n.contains("gain") || n.contains("trim") {
            Class::Gain
        } else {
            Class::Other
        }
    }

    fn name(self) -> &'static str {
        match self {
            Class::Gain => "gain",
            Class::Phantom => "phantom",
            Class::Pad => "pad",
            Class::Mute => "mute",
            Class::Other => "other",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Control {
    /// `direction/kind/name/index`, unique on the card.
    pub id: String,
    pub name: String,
    pub direction: &'static str,
    /// `volume` (integer range) or `switch` (0 or 1).
    pub kind: &'static str,
    pub class: Class,
    pub channels: Vec<String>,
    pub values: Vec<i64>,
    pub min: i64,
    pub max: i64,
    /// The range in dB, where the driver knows it.
    pub db: Option<(f32, f32)>,
}

impl Control {
    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "name": self.name,
            "direction": self.direction,
            "kind": self.kind,
            "class": self.class.name(),
            "channels": self.channels,
            "values": self.values,
            "min": self.min,
            "max": self.max,
            "db_min": self.db.map(|d| d.0),
            "db_max": self.db.map(|d| d.1),
        })
    }
}

/// Where the controls come from (the card, or a fake in the tests).
pub trait Backend: Send + Sync {
    fn list(&self) -> Result<Vec<Control>, String>;
    /// Set the values (one per channel of the control).
    fn set(&self, control: &Control, values: &[i64]) -> Result<(), String>;
}

/// The controls of one card, with the rules for writing.
pub struct Controls {
    backend: Box<dyn Backend>,
    pub mode: Mode,
    pub phantom_allowed: bool,
    pub card: String,
}

const CHANNELS: [SelemChannelId; 9] = [
    SelemChannelId::FrontLeft,
    SelemChannelId::FrontRight,
    SelemChannelId::RearLeft,
    SelemChannelId::RearRight,
    SelemChannelId::FrontCenter,
    SelemChannelId::Woofer,
    SelemChannelId::SideLeft,
    SelemChannelId::SideRight,
    SelemChannelId::RearCenter,
];

/// The control device of the card of a PCM name: `hw:CARD=Device,DEV=0` gives
/// `hw:CARD=Device`, `plughw:1,0` gives `hw:1`.
pub fn ctl_name(alsa_device: &str) -> String {
    let (plugin, rest) = alsa_device.split_once(':').unwrap_or(("hw", alsa_device));
    let plugin = match plugin {
        "plughw" | "hw" | "sysdefault" | "front" | "surround40" | "surround51" => "hw",
        other => other,
    };
    let card = rest.split(',').next().unwrap_or(rest);
    format!("{plugin}:{card}")
}

impl Controls {
    pub fn new(backend: Box<dyn Backend>, mode: Mode, phantom_allowed: bool, card: String) -> Self {
        Self {
            backend,
            mode,
            phantom_allowed,
            card,
        }
    }

    pub fn alsa(device: &str, mode: Mode, phantom_allowed: bool) -> Self {
        let card = ctl_name(device);
        Self::new(
            Box::new(AlsaBackend { card: card.clone() }),
            mode,
            phantom_allowed,
            card,
        )
    }

    /// `(status, body)` of `GET /api/controls`.
    pub fn get(&self) -> (u16, Value) {
        if self.mode == Mode::Off {
            return (404, json!({"error": "the controls are switched off"}));
        }
        match self.backend.list() {
            Ok(list) => (
                200,
                json!({
                    "card": self.card,
                    "write": self.mode == Mode::ReadWrite,
                    // phantom power may be switched on (off is always allowed)
                    "phantom": self.mode == Mode::ReadWrite && self.phantom_allowed,
                    "controls": list.iter().map(Control::to_json).collect::<Vec<_>>(),
                }),
            ),
            Err(e) => (503, json!({"error": e})),
        }
    }

    /// `(status, body)` of `PUT /api/controls` with `{"id", "values", "confirm"}`.
    pub fn put(&self, body: &str) -> (u16, Value) {
        match self.mode {
            Mode::Off => return (404, json!({"error": "the controls are switched off"})),
            Mode::ReadOnly => {
                return (
                    403,
                    json!({"error": "the controls are read-only (GATEWAY_CONTROLS=rw)"}),
                )
            }
            Mode::ReadWrite => {}
        }
        let Ok(request) = serde_json::from_str::<Value>(body) else {
            return (400, json!({"error": "the body is not JSON"}));
        };
        let Some(id) = request.get("id").and_then(Value::as_str) else {
            return (400, json!({"error": "no id"}));
        };
        let Some(values) = request.get("values").and_then(Value::as_array).map(|a| {
            a.iter()
                .map(|v| v.as_i64().or_else(|| v.as_bool().map(i64::from)))
                .collect::<Option<Vec<i64>>>()
        }) else {
            return (400, json!({"error": "no values"}));
        };
        let Some(mut values) = values else {
            return (
                400,
                json!({"error": "the values must be integers or booleans"}),
            );
        };
        let list = match self.backend.list() {
            Ok(l) => l,
            Err(e) => return (503, json!({"error": e})),
        };
        let Some(control) = list.iter().find(|c| c.id == id) else {
            return (404, json!({"error": "no such control"}));
        };
        // Switching phantom power off is always fine; switching it on needs the setting and
        // a confirmation in the request.
        if control.class == Class::Phantom && values.iter().any(|v| *v != 0) {
            if !self.phantom_allowed {
                return (
                    403,
                    json!({"error": "switching phantom power on is not allowed (GATEWAY_CONTROLS_PHANTOM=on)"}),
                );
            }
            if request.get("confirm").and_then(Value::as_bool) != Some(true) {
                return (
                    409,
                    json!({"error": "phantom power needs \"confirm\": true in the request"}),
                );
            }
        }
        if values.len() == 1 {
            values = vec![values[0]; control.channels.len()];
        }
        if values.len() != control.channels.len() {
            return (
                400,
                json!({"error": format!("{} values needed, one per channel, or one for all", control.channels.len())}),
            );
        }
        if values.iter().any(|v| *v < control.min || *v > control.max) {
            return (
                400,
                json!({"error": format!("values must lie between {} and {}", control.min, control.max)}),
            );
        }
        if let Err(e) = self.backend.set(control, &values) {
            return (503, json!({"error": e}));
        }
        tracing::info!(control = %control.id, ?values, "control set");
        match self.backend.list() {
            Ok(l) => match l.iter().find(|c| c.id == id) {
                Some(c) => (200, c.to_json()),
                None => (404, json!({"error": "the control is gone"})),
            },
            Err(e) => (503, json!({"error": e})),
        }
    }
}

struct AlsaBackend {
    card: String,
}

impl AlsaBackend {
    fn mixer(&self) -> Result<Mixer, String> {
        Mixer::new(&self.card, false).map_err(|e| format!("mixer {}: {e}", self.card))
    }
}

fn channel_name(channel: SelemChannelId) -> String {
    Selem::channel_name(channel)
        .map(str::to_string)
        .unwrap_or_else(|_| "channel".into())
}

fn controls_of(selem: &Selem) -> Vec<Control> {
    let id = selem.get_id();
    let name = id.get_name().unwrap_or("?").to_string();
    let index = id.get_index();
    let class = Class::of(&name);
    let mut out = Vec::new();
    for (direction, capture) in [("playback", false), ("capture", true)] {
        let channels: Vec<SelemChannelId> = CHANNELS
            .iter()
            .copied()
            .filter(|c| {
                if capture {
                    selem.has_capture_channel(*c)
                } else {
                    selem.has_playback_channel(*c)
                }
            })
            .collect();
        if channels.is_empty() {
            continue;
        }
        let names: Vec<String> = channels.iter().map(|c| channel_name(*c)).collect();
        let has_volume = if capture {
            selem.has_capture_volume()
        } else {
            selem.has_playback_volume()
        };
        let has_switch = if capture {
            selem.has_capture_switch()
        } else {
            selem.has_playback_switch()
        };
        if has_volume {
            let (min, max) = if capture {
                selem.get_capture_volume_range()
            } else {
                selem.get_playback_volume_range()
            };
            let db = if capture {
                selem.get_capture_db_range()
            } else {
                selem.get_playback_db_range()
            };
            let values: Vec<i64> = channels
                .iter()
                .map(|c| {
                    if capture {
                        selem.get_capture_volume(*c)
                    } else {
                        selem.get_playback_volume(*c)
                    }
                    .unwrap_or(min)
                })
                .collect();
            out.push(Control {
                id: format!("{direction}/volume/{name}/{index}"),
                name: name.clone(),
                direction,
                kind: "volume",
                class,
                channels: names.clone(),
                values,
                min,
                max,
                db: (db.1 .0 > db.0 .0).then(|| (db.0.to_db(), db.1.to_db())),
            });
        }
        if has_switch {
            let values: Vec<i64> = channels
                .iter()
                .map(|c| {
                    i64::from(
                        if capture {
                            selem.get_capture_switch(*c)
                        } else {
                            selem.get_playback_switch(*c)
                        }
                        .unwrap_or(0),
                    )
                })
                .collect();
            out.push(Control {
                id: format!("{direction}/switch/{name}/{index}"),
                name: name.clone(),
                direction,
                kind: "switch",
                class,
                channels: names,
                values,
                min: 0,
                max: 1,
                db: None,
            });
        }
    }
    out
}

impl Backend for AlsaBackend {
    fn list(&self) -> Result<Vec<Control>, String> {
        let mixer = self.mixer()?;
        Ok(mixer
            .iter()
            .filter_map(Selem::new)
            .flat_map(|s| controls_of(&s))
            .collect())
    }

    fn set(&self, control: &Control, values: &[i64]) -> Result<(), String> {
        let mixer = self.mixer()?;
        let selem = mixer
            .iter()
            .filter_map(Selem::new)
            .find(|s| {
                let id = s.get_id();
                id.get_name().ok() == Some(control.name.as_str())
                    && control.id.ends_with(&format!("/{}", id.get_index()))
            })
            .ok_or("the control is gone")?;
        let capture = control.direction == "capture";
        for (name, value) in control.channels.iter().zip(values) {
            let channel = CHANNELS
                .iter()
                .copied()
                .find(|c| channel_name(*c) == *name)
                .ok_or("unknown channel")?;
            let result = match (control.kind, capture) {
                ("volume", false) => selem.set_playback_volume(channel, *value),
                ("volume", true) => selem.set_capture_volume(channel, *value),
                (_, false) => selem.set_playback_switch(channel, *value as i32),
                (_, true) => selem.set_capture_switch(channel, *value as i32),
            };
            result.map_err(|e| format!("{}: {e}", control.name))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct Fake(Mutex<Vec<Control>>);

    impl Backend for Fake {
        fn list(&self) -> Result<Vec<Control>, String> {
            Ok(self.0.lock().unwrap().clone())
        }
        fn set(&self, control: &Control, values: &[i64]) -> Result<(), String> {
            let mut all = self.0.lock().unwrap();
            let c = all.iter_mut().find(|c| c.id == control.id).unwrap();
            c.values = values.to_vec();
            Ok(())
        }
    }

    fn control(name: &str, kind: &'static str, max: i64) -> Control {
        Control {
            id: format!("capture/{kind}/{name}/0"),
            name: name.into(),
            direction: "capture",
            kind,
            class: Class::of(name),
            channels: vec!["Front Left".into(), "Front Right".into()],
            values: vec![0, 0],
            min: 0,
            max,
            db: None,
        }
    }

    fn controls(mode: Mode, phantom: bool) -> Controls {
        let list = vec![
            control("Line In 1 Gain", "volume", 70),
            control("Line In 1 Phantom Power", "switch", 1),
        ];
        Controls::new(
            Box::new(Fake(Mutex::new(list))),
            mode,
            phantom,
            "hw:Fake".into(),
        )
    }

    #[test]
    fn names_give_classes() {
        assert_eq!(Class::of("Line In 1 Phantom Power"), Class::Phantom);
        assert_eq!(Class::of("Mic 48V"), Class::Phantom);
        assert_eq!(Class::of("Input 2 Pad"), Class::Pad);
        assert_eq!(Class::of("Speaker Playback Mute"), Class::Mute);
        assert_eq!(Class::of("Line In 1 Gain"), Class::Gain);
        assert_eq!(Class::of("Capture"), Class::Other);
        assert_eq!(Class::of("Padding"), Class::Other);
    }

    #[test]
    fn the_control_device_comes_from_the_pcm_name() {
        assert_eq!(ctl_name("hw:CARD=Device,DEV=0"), "hw:CARD=Device");
        assert_eq!(ctl_name("plughw:1,0"), "hw:1");
        assert_eq!(ctl_name("hw:2"), "hw:2");
    }

    #[test]
    fn read_only_refuses_every_write() {
        let c = controls(Mode::ReadOnly, true);
        assert_eq!(c.get().0, 200);
        let body = r#"{"id":"capture/volume/Line In 1 Gain/0","values":[10]}"#;
        assert_eq!(c.put(body).0, 403);
        assert_eq!(c.get().1["write"], false);
    }

    #[test]
    fn off_hides_the_controls() {
        let c = controls(Mode::Off, true);
        assert_eq!(c.get().0, 404);
        assert_eq!(c.put("{}").0, 404);
    }

    #[test]
    fn a_volume_is_set_for_all_channels_or_one_by_one_and_kept_in_range() {
        let c = controls(Mode::ReadWrite, false);
        let id = "capture/volume/Line In 1 Gain/0";
        let (code, body) = c.put(&format!(r#"{{"id":"{id}","values":[30]}}"#));
        assert_eq!(code, 200, "{body}");
        assert_eq!(body["values"], json!([30, 30]));
        let (code, body) = c.put(&format!(r#"{{"id":"{id}","values":[10,20]}}"#));
        assert_eq!((code, &body["values"]), (200, &json!([10, 20])));
        assert_eq!(c.put(&format!(r#"{{"id":"{id}","values":[71]}}"#)).0, 400);
        assert_eq!(
            c.put(&format!(r#"{{"id":"{id}","values":[1,2,3]}}"#)).0,
            400
        );
        assert_eq!(c.put(r#"{"id":"nope","values":[1]}"#).0, 404);
        assert_eq!(c.put("not json").0, 400);
    }

    #[test]
    fn phantom_power_needs_the_setting_and_a_confirmation() {
        let id = "capture/switch/Line In 1 Phantom Power/0";
        let on = format!(r#"{{"id":"{id}","values":[1]}}"#);
        let confirmed = format!(r#"{{"id":"{id}","values":[1],"confirm":true}}"#);
        let c = controls(Mode::ReadWrite, false);
        assert_eq!(c.put(&confirmed).0, 403, "not allowed by the setting");
        assert_eq!(c.get().1["phantom"], false);
        let c = controls(Mode::ReadWrite, true);
        assert_eq!(c.put(&on).0, 409, "no confirmation");
        let (code, body) = c.put(&confirmed);
        assert_eq!((code, &body["values"]), (200, &json!([1, 1])));
        // switching it off needs neither the setting nor a confirmation
        let off = format!(r#"{{"id":"{id}","values":[0]}}"#);
        assert_eq!(c.put(&off).0, 200);
        let locked = controls(Mode::ReadWrite, false);
        assert_eq!(
            locked.put(&off).0,
            200,
            "off is allowed without the setting"
        );
        assert_eq!(locked.put(&on).0, 403, "on is not");
    }
}
