//! Settings from the environment and an optional JSON file (V1).
//!
//! Order: environment, then the file named by `GATEWAY_CONFIG_FILE`, then the
//! default. Unknown variables are ignored. An invalid value is an error; the
//! process then exits with code 78. The table of all settings is in
//! SPECIFICATION.md.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use uuid::Uuid;

use crate::convert::SampleFormat;
use crate::groups::{self, Direction};

/// The MXL revision the gateway is built against (platform pin).
pub const MXL_REVISION: &str = "218ddaa0a08c12ffe75fc475ae65aa3d9eef16d7";
/// Default of `WEB_PORT`. Proposed, to be confirmed by the owner.
pub const DEFAULT_WEB_PORT: u16 = 8220;
/// Default of `NMOS_PORT`. Proposed, to be confirmed by the owner.
pub const DEFAULT_NMOS_PORT: u16 = 3362;
/// Default commit size in samples: 1 ms.
pub const DEFAULT_COMMIT_SAMPLES: u32 = 48;
/// Default history of the flows: 200 ms, as on the platform.
pub const DEFAULT_HISTORY_NS: u64 = 200_000_000;

#[derive(Clone, Debug)]
pub struct Config {
    /// ALSA PCM name, for example `hw:CARD=Example,DEV=0`.
    pub alsa_device: String,
    pub direction: Direction,
    /// Channels of the device in this direction.
    pub alsa_channels: u32,
    /// `None`: take the first format the device offers (s32le, s24_3le, s16le).
    pub format: Option<SampleFormat>,
    pub period_frames: u32,
    pub periods: u32,
    /// Samples per MXL commit; also `maxCommitBatchSizeHint`.
    pub commit_samples: u32,
    /// Channel count of every MXL flow of the instance.
    pub groups: Vec<u32>,
    /// Elastic buffer target in samples; `None`: commit size plus one period.
    pub fifo_target: Option<u32>,
    /// Playback: how far behind the TAI clock the gateway reads the flows, in samples.
    pub playback_delay: u32,
    pub state_dir: PathBuf,
    pub web_port: u16,
    pub nmos_port: u16,
    pub nmos_seed: String,
    pub nmos_label: String,
    /// The NMOS node settings (registry, host address, tags), checked by `mxl-nmos`.
    pub nmos: mxl_nmos::Settings,
    pub scan_path: PathBuf,
    pub output_domain_dir: PathBuf,
    pub output_domain_id: Uuid,
    pub history_ns: u64,
    pub cleanup_on_exit: bool,
    pub shutdown_timeout: Duration,
    pub rt_priority: Option<u8>,
    /// Pin the audio threads to their own CPUs of the process's mask (`GATEWAY_CPU_PINNING`).
    pub cpu_pinning: bool,
    /// What the web page and the REST API may do with the card's mixer (`GATEWAY_CONTROLS`).
    pub controls_mode: crate::controls::Mode,
    /// Phantom power may be switched (`GATEWAY_CONTROLS_PHANTOM`, needs `rw`).
    pub controls_phantom: bool,
    /// The control device of the card (`GATEWAY_CONTROLS_DEVICE`); default from `ALSA_DEVICE`.
    pub controls_device: Option<String>,
}

impl Config {
    /// The buffer target in samples.
    pub fn fifo_target_samples(&self) -> u32 {
        self.fifo_target
            .unwrap_or(self.commit_samples + self.period_frames)
    }

    /// Read the process environment (and the file it names).
    pub fn load() -> Result<Self, String> {
        Self::from_lookup(|name| std::env::var_os(name).map(|v| v.to_string_lossy().into_owned()))
    }

    /// Settings from a lookup function (the environment, in tests a map).
    pub fn from_lookup(env: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let nonblank = |v: Option<String>| v.filter(|s| !s.trim().is_empty());
        let file = match nonblank(env("GATEWAY_CONFIG_FILE")) {
            Some(path) => read_file(path.trim())?,
            None => HashMap::new(),
        };
        let get = |name: &str| nonblank(env(name)).or_else(|| nonblank(file.get(name).cloned()));
        let text = |name: &str, default: &str| -> String {
            get(name).map_or_else(|| default.to_string(), |v| v.trim().to_string())
        };
        let number = |name: &str, default: u64, min: u64, max: u64| -> Result<u64, String> {
            match get(name) {
                None => Ok(default),
                Some(v) => {
                    let n: u64 = v
                        .trim()
                        .parse()
                        .map_err(|_| format!("{name}: '{}' is not a number", v.trim()))?;
                    if (min..=max).contains(&n) {
                        Ok(n)
                    } else {
                        Err(format!("{name}: {n} is outside {min} to {max}"))
                    }
                }
            }
        };
        let flag = |name: &str, default: bool| -> Result<bool, String> {
            match get(name).map(|v| v.trim().to_ascii_lowercase()).as_deref() {
                None => Ok(default),
                Some("true" | "1" | "yes" | "on") => Ok(true),
                Some("false" | "0" | "no" | "off") => Ok(false),
                Some(other) => Err(format!("{name}: '{other}' is not true or false")),
            }
        };

        let alsa_device = get("ALSA_DEVICE")
            .map(|v| v.trim().to_string())
            .ok_or("ALSA_DEVICE is required")?;
        let direction_text = get("ALSA_DIRECTION").ok_or("ALSA_DIRECTION is required")?;
        let direction = Direction::parse(&direction_text).ok_or_else(|| {
            format!(
                "ALSA_DIRECTION: '{}' is not capture or playback",
                direction_text.trim()
            )
        })?;
        let alsa_channels = number("ALSA_CHANNELS", 0, 1, 256).and_then(|n| {
            if get("ALSA_CHANNELS").is_none() {
                Err("ALSA_CHANNELS is required".to_string())
            } else {
                Ok(n as u32)
            }
        })?;
        let format = match get("ALSA_FORMAT").map(|v| v.trim().to_string()) {
            None => None,
            Some(v) if v.eq_ignore_ascii_case("auto") => None,
            Some(v) => Some(SampleFormat::parse(&v).ok_or_else(|| {
                format!("ALSA_FORMAT: '{v}' is not auto, s16le, s24_3le or s32le")
            })?),
        };
        let period_frames = number("ALSA_PERIOD_FRAMES", 48, 8, 8192)? as u32;
        let periods = number("ALSA_PERIODS", 4, 2, 16)? as u32;
        let commit_samples =
            number("COMMIT_SAMPLES", u64::from(DEFAULT_COMMIT_SAMPLES), 1, 4800)? as u32;
        let groups = match get("CHANNEL_GROUPS") {
            Some(v) => groups::parse_groups(&v, alsa_channels)
                .map_err(|e| format!("CHANNEL_GROUPS: {e}"))?,
            None => groups::default_groups(alsa_channels)?,
        };
        let fifo_target = match get("FIFO_TARGET_SAMPLES") {
            None => None,
            Some(_) => Some(number("FIFO_TARGET_SAMPLES", 0, 1, 48_000)? as u32),
        };
        let playback_delay = number(
            "PLAYBACK_DELAY_SAMPLES",
            480,
            u64::from(commit_samples),
            48_000,
        )? as u32;
        let nmos_label = text("NMOS_LABEL", "ALSA Gateway");
        let nmos_port_value = number("NMOS_PORT", u64::from(DEFAULT_NMOS_PORT), 1, 65_534)? as u16;
        let mut nmos = mxl_nmos::Settings::new(nmos_label.clone(), nmos_port_value);
        nmos.apply_vars(|name| get(name))
            .map_err(|e| e.to_string())?;
        nmos.description = "MXL ALSA gateway".into();
        nmos.service_name_prefix = "mxl-alsa-gateway".into();
        let nmos_seed =
            get("NMOS_SEED").map_or_else(|| alsa_device.clone(), |v| v.trim().to_string());
        nmos.seed = Some(nmos_seed.clone());
        let output_domain_id = match get("MXL_OUTPUT_DOMAIN_ID") {
            Some(v) => Uuid::parse_str(v.trim())
                .map_err(|_| format!("MXL_OUTPUT_DOMAIN_ID: '{}' is not a UUID", v.trim()))?,
            None => crate::ids::derive_id(&nmos_seed, "mxl-output-domain"),
        };
        let scan_path = PathBuf::from(text("MXL_DOMAIN_SCAN_PATH", "/Volumes/mxl"));
        let output_domain_dir = match get("MXL_OUTPUT_DOMAIN_DIR") {
            Some(v) => PathBuf::from(v.trim()),
            None => scan_path.join(format!("{output_domain_id}.mxl-domain")),
        };
        let rt_priority = match get("GATEWAY_RT_PRIORITY") {
            None => None,
            Some(v) if matches!(v.trim().to_ascii_lowercase().as_str(), "off" | "0") => None,
            Some(_) => Some(number("GATEWAY_RT_PRIORITY", 0, 1, 49)? as u8),
        };

        let cpu_pinning = match get("GATEWAY_CPU_PINNING") {
            None => false,
            Some(v) => match v.trim().to_ascii_lowercase().as_str() {
                "on" | "1" | "true" | "yes" => true,
                "off" | "0" | "false" | "no" | "" => false,
                other => return Err(format!("GATEWAY_CPU_PINNING: '{other}' is not on or off")),
            },
        };

        let controls_mode = match get("GATEWAY_CONTROLS")
            .map(|v| v.trim().to_ascii_lowercase())
            .as_deref()
        {
            None | Some("" | "ro" | "read-only") => crate::controls::Mode::ReadOnly,
            Some("off") => crate::controls::Mode::Off,
            Some("rw") => crate::controls::Mode::ReadWrite,
            Some(other) => {
                return Err(format!("GATEWAY_CONTROLS: '{other}' is not off, ro or rw"));
            }
        };
        let controls_phantom = match get("GATEWAY_CONTROLS_PHANTOM")
            .map(|v| v.trim().to_ascii_lowercase())
            .as_deref()
        {
            None | Some("" | "off" | "0" | "false" | "no") => false,
            Some("on" | "1" | "true" | "yes") => true,
            Some(other) => {
                return Err(format!(
                    "GATEWAY_CONTROLS_PHANTOM: '{other}' is not on or off"
                ));
            }
        };
        let controls_device = get("GATEWAY_CONTROLS_DEVICE")
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty());

        let config = Config {
            alsa_device,
            direction,
            alsa_channels,
            format,
            period_frames,
            periods,
            commit_samples,
            groups,
            fifo_target,
            playback_delay,
            state_dir: PathBuf::from(text("STATE_DIR", "/config")),
            web_port: number("WEB_PORT", u64::from(DEFAULT_WEB_PORT), 1, 65_535)? as u16,
            nmos_port: nmos_port_value,
            nmos_label: nmos_label.clone(),
            nmos,
            nmos_seed,
            scan_path,
            output_domain_dir,
            output_domain_id,
            history_ns: number(
                "MXL_HISTORY_DURATION_NS",
                DEFAULT_HISTORY_NS,
                1_000_000,
                10_000_000_000,
            )?,
            cleanup_on_exit: flag("MXL_CLEANUP_ON_EXIT", false)?,
            shutdown_timeout: Duration::from_secs(number("SHUTDOWN_TIMEOUT_S", 10, 1, 600)?),
            rt_priority,
            cpu_pinning,
            controls_mode,
            controls_phantom,
            controls_device,
        };
        config.check()?;
        Ok(config)
    }

    /// Rules that involve more than one setting.
    fn check(&self) -> Result<(), String> {
        // The servo reads the buffer after a block of up to COMMIT samples, and
        // the stretch needs one sample of lookahead.
        let min_target = (self.commit_samples + 2).max(if self.direction == Direction::Playback {
            self.period_frames
        } else {
            0
        });
        if self.fifo_target_samples() < min_target {
            return Err(format!(
                "FIFO_TARGET_SAMPLES: {} is below the minimum {min_target} (COMMIT_SAMPLES + 2; playback also ALSA_PERIOD_FRAMES)",
                self.fifo_target_samples()
            ));
        }
        // A playback card starts when its buffer is full but for one period; with fewer
        // than 4 periods that is a start with almost nothing in hand (hardware test).
        if self.direction == Direction::Playback && self.periods < 4 {
            return Err(format!(
                "ALSA_PERIODS: {} is too few for playback; use 4 or more",
                self.periods
            ));
        }
        // A reader may look back at most half of the history (SPECIFICATION.md 4).
        let needed_ns = u64::from(self.commit_samples) * 2 * 1_000_000_000 / 48_000;
        if self.history_ns < needed_ns {
            return Err(format!(
                "MXL_HISTORY_DURATION_NS: {} is below twice COMMIT_SAMPLES ({needed_ns} ns)",
                self.history_ns
            ));
        }
        let ws = u32::from(self.nmos_port) + 1;
        if u32::from(self.web_port) == u32::from(self.nmos_port) || u32::from(self.web_port) == ws {
            return Err(format!(
                "WEB_PORT {} collides with NMOS_PORT {} or its WebSocket port {ws}",
                self.web_port, self.nmos_port
            ));
        }
        Ok(())
    }
}

/// The file's values as text, so environment and file share one parser.
fn read_file(path: &str) -> Result<HashMap<String, String>, String> {
    let text =
        std::fs::read_to_string(path).map_err(|e| format!("GATEWAY_CONFIG_FILE {path}: {e}"))?;
    let value: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| format!("GATEWAY_CONFIG_FILE {path}: {e}"))?;
    let object = value
        .as_object()
        .ok_or_else(|| format!("GATEWAY_CONFIG_FILE {path}: not a JSON object"))?;
    Ok(object
        .iter()
        .filter(|(_, v)| !v.is_null())
        .map(|(k, v)| {
            let text = match v {
                serde_json::Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            (k.clone(), text)
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lookup(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |name| map.get(name).cloned()
    }

    const MINIMAL: [(&str, &str); 3] = [
        ("ALSA_DEVICE", "hw:CARD=Example,DEV=0"),
        ("ALSA_DIRECTION", "capture"),
        ("ALSA_CHANNELS", "8"),
    ];

    #[test]
    fn the_minimal_set_gives_the_documented_defaults() {
        let c = Config::from_lookup(lookup(&MINIMAL)).unwrap();
        assert_eq!(c.direction, Direction::Capture);
        assert_eq!(c.groups, vec![8]);
        assert_eq!(c.commit_samples, 48);
        assert_eq!(c.period_frames, 48);
        assert_eq!(c.periods, 4);
        assert_eq!(c.fifo_target_samples(), 96);
        assert_eq!(c.web_port, DEFAULT_WEB_PORT);
        assert_eq!(c.history_ns, 200_000_000);
        assert_eq!(c.rt_priority, None);
        assert!(!c.cpu_pinning);
        assert_eq!(c.controls_mode, crate::controls::Mode::ReadOnly);
        assert!(!c.controls_phantom);
        assert_eq!(c.format, None);
        assert_eq!(c.nmos_seed, "hw:CARD=Example,DEV=0");
        assert!(!c.cleanup_on_exit);
        assert!(c
            .output_domain_dir
            .to_string_lossy()
            .ends_with(&format!("{}.mxl-domain", c.output_domain_id)));
    }

    #[test]
    fn cpu_pinning_is_off_unless_asked_and_an_unknown_value_is_refused() {
        assert!(with(&[("GATEWAY_CPU_PINNING", "on")]).unwrap().cpu_pinning);
        assert!(!with(&[("GATEWAY_CPU_PINNING", "off")]).unwrap().cpu_pinning);
        assert!(with(&[("GATEWAY_CPU_PINNING", "maybe")]).is_err());
    }

    #[test]
    fn playback_needs_four_periods() {
        let play = [("ALSA_DIRECTION", "playback")];
        assert!(with(&play).is_ok(), "the default is 4");
        let e = with(&[play[0], ("ALSA_PERIODS", "2")]).unwrap_err();
        assert!(e.contains("ALSA_PERIODS"), "{e}");
        assert!(with(&[play[0], ("ALSA_PERIODS", "4")]).is_ok());
        assert!(with(&[("ALSA_PERIODS", "2")]).is_ok(), "capture may use 2");
    }

    #[test]
    fn the_controls_are_read_only_unless_asked_and_phantom_is_a_separate_switch() {
        use crate::controls::Mode;
        assert_eq!(
            with(&[("GATEWAY_CONTROLS", "rw")]).unwrap().controls_mode,
            Mode::ReadWrite
        );
        assert_eq!(
            with(&[("GATEWAY_CONTROLS", "off")]).unwrap().controls_mode,
            Mode::Off
        );
        assert!(with(&[("GATEWAY_CONTROLS", "write")]).is_err());
        assert!(
            with(&[("GATEWAY_CONTROLS_PHANTOM", "on")])
                .unwrap()
                .controls_phantom
        );
        assert!(with(&[("GATEWAY_CONTROLS_PHANTOM", "yes please")]).is_err());
        let c = with(&[("GATEWAY_CONTROLS_DEVICE", "hw:CARD=Other")]).unwrap();
        assert_eq!(c.controls_device.as_deref(), Some("hw:CARD=Other"));
    }

    fn with(extra: &[(&str, &str)]) -> Result<Config, String> {
        let mut all = MINIMAL.to_vec();
        all.extend_from_slice(extra);
        Config::from_lookup(lookup(&all))
    }

    #[test]
    fn cross_checks_refuse_unusable_combinations() {
        assert!(with(&[("COMMIT_SAMPLES", "4800"), ("FIFO_TARGET_SAMPLES", "1")]).is_err());
        assert!(with(&[
            ("MXL_HISTORY_DURATION_NS", "1000000"),
            ("COMMIT_SAMPLES", "480")
        ])
        .is_err());
        assert!(with(&[("WEB_PORT", "3362")]).is_err());
        assert!(with(&[("WEB_PORT", "3363")]).is_err());
        assert!(with(&[("COMMIT_SAMPLES", "480"), ("FIFO_TARGET_SAMPLES", "600")]).is_ok());
    }

    #[test]
    fn rt_priority_off_and_zero_mean_unset() {
        assert_eq!(
            with(&[("GATEWAY_RT_PRIORITY", "off")]).unwrap().rt_priority,
            None
        );
        assert_eq!(
            with(&[("GATEWAY_RT_PRIORITY", "0")]).unwrap().rt_priority,
            None
        );
        assert_eq!(
            with(&[("GATEWAY_RT_PRIORITY", "20")]).unwrap().rt_priority,
            Some(20)
        );
    }

    #[test]
    fn blank_and_null_file_values_count_as_unset() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("c.json");
        std::fs::write(
            &path,
            r#"{"ALSA_DEVICE":"","ALSA_DIRECTION":"capture","ALSA_CHANNELS":2,"NMOS_LABEL":null}"#,
        )
        .unwrap();
        let p = path.to_string_lossy().to_string();
        let err = Config::from_lookup(lookup(&[("GATEWAY_CONFIG_FILE", p.as_str())])).unwrap_err();
        assert!(err.contains("ALSA_DEVICE"), "{err}");
        let c = Config::from_lookup(lookup(&[
            ("GATEWAY_CONFIG_FILE", p.as_str()),
            ("ALSA_DEVICE", "hw:0"),
        ]))
        .unwrap();
        assert_eq!(c.nmos_label, "ALSA Gateway");
    }

    #[test]
    fn the_domain_id_is_stable_for_a_seed() {
        let a = Config::from_lookup(lookup(&MINIMAL)).unwrap();
        let b = Config::from_lookup(lookup(&MINIMAL)).unwrap();
        assert_eq!(a.output_domain_id, b.output_domain_id);
        let mut other = MINIMAL.to_vec();
        other.push(("NMOS_SEED", "another"));
        let c = Config::from_lookup(lookup(&other)).unwrap();
        assert_ne!(a.output_domain_id, c.output_domain_id);
    }

    #[test]
    fn required_settings_are_required() {
        for missing in ["ALSA_DEVICE", "ALSA_DIRECTION", "ALSA_CHANNELS"] {
            let pairs: Vec<_> = MINIMAL
                .iter()
                .filter(|(k, _)| *k != missing)
                .copied()
                .collect();
            let err = Config::from_lookup(lookup(&pairs)).unwrap_err();
            assert!(err.contains(missing), "{err}");
        }
    }

    #[test]
    fn invalid_values_are_errors_that_name_the_setting() {
        let cases = [
            ("ALSA_DIRECTION", "both"),
            ("ALSA_CHANNELS", "many"),
            ("ALSA_FORMAT", "float"),
            ("COMMIT_SAMPLES", "0"),
            ("COMMIT_SAMPLES", "5000"),
            ("ALSA_PERIODS", "1"),
            ("CHANNEL_GROUPS", "6,6"),
            ("WEB_PORT", "0"),
            ("MXL_OUTPUT_DOMAIN_ID", "not-a-uuid"),
            ("MXL_CLEANUP_ON_EXIT", "maybe"),
            ("GATEWAY_RT_PRIORITY", "50"),
        ];
        for (name, value) in cases {
            let mut pairs: Vec<(&str, &str)> = MINIMAL
                .iter()
                .filter(|(k, _)| *k != name)
                .copied()
                .collect();
            pairs.push((name, value));
            let err = Config::from_lookup(lookup(&pairs)).unwrap_err();
            assert!(err.contains(name), "{name}={value}: {err}");
        }
    }

    #[test]
    fn more_than_64_channels_need_groups() {
        let big = [
            ("ALSA_DEVICE", "hw:0"),
            ("ALSA_DIRECTION", "playback"),
            ("ALSA_CHANNELS", "128"),
        ];
        assert!(Config::from_lookup(lookup(&big)).is_err());
        let mut with_groups = big.to_vec();
        with_groups.push(("CHANNEL_GROUPS", "64,64"));
        assert_eq!(
            Config::from_lookup(lookup(&with_groups)).unwrap().groups,
            vec![64, 64]
        );
    }

    #[test]
    fn the_environment_beats_the_file_and_the_file_beats_the_default() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("gateway.json");
        std::fs::write(
            &path,
            r#"{"ALSA_DEVICE":"hw:1","ALSA_DIRECTION":"playback","ALSA_CHANNELS":2,
                "COMMIT_SAMPLES":96,"MXL_CLEANUP_ON_EXIT":true,"WEB_PORT":9000}"#,
        )
        .unwrap();
        let file = path.to_str().unwrap();
        let c = Config::from_lookup(lookup(&[
            ("GATEWAY_CONFIG_FILE", file),
            ("WEB_PORT", "9100"),
        ]))
        .unwrap();
        assert_eq!(c.alsa_device, "hw:1");
        assert_eq!(c.direction, Direction::Playback);
        assert_eq!(c.commit_samples, 96);
        assert!(c.cleanup_on_exit);
        assert_eq!(c.web_port, 9100);
        assert_eq!(c.nmos_port, DEFAULT_NMOS_PORT);
    }

    #[test]
    fn a_broken_file_is_an_error() {
        let err = Config::from_lookup(lookup(&[("GATEWAY_CONFIG_FILE", "/nonexistent/x.json")]))
            .unwrap_err();
        assert!(err.contains("GATEWAY_CONFIG_FILE"));
    }
}
