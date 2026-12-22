//! The port layout of one gateway instance, derived from a few settings.
//!
//! The production designer expands NMOS ports from the settings of a function
//! (`nmos_ports`), and it connects only audio ports with the same channel count.
//! So the channel groups must follow from the settings alone: `CHANNEL_GROUPS`
//! lists the channel count of every flow, for example `2,2,2,2` or `8`.

/// The most channels in one MXL audio flow of the gateway. Same limit as the
/// other audio functions of the platform (the audio player and the mixer use 64).
pub const MAX_GROUP_CHANNELS: u32 = 64;

/// The direction of an instance, seen from the MXL side.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// The sound card records; the gateway writes MXL flows and publishes NMOS senders.
    Capture,
    /// The sound card plays; the gateway reads MXL flows and offers NMOS receivers.
    Playback,
}

impl Direction {
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "capture" => Some(Direction::Capture),
            "playback" => Some(Direction::Playback),
            _ => None,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Direction::Capture => "capture",
            Direction::Playback => "playback",
        }
    }
}

/// Parse a list of channel counts such as `2,2,4`. Every count is between 1 and
/// `MAX_GROUP_CHANNELS`, and the sum must not exceed `device_channels`.
pub fn parse_groups(text: &str, device_channels: u32) -> Result<Vec<u32>, String> {
    let mut groups = Vec::new();
    for part in text.split(',') {
        let part = part.trim();
        let n: u32 = part
            .parse()
            .map_err(|_| format!("'{part}' is not a channel count"))?;
        if n == 0 || n > MAX_GROUP_CHANNELS {
            return Err(format!(
                "a group has 1 to {MAX_GROUP_CHANNELS} channels, not {n}"
            ));
        }
        groups.push(n);
    }
    let sum: u32 = groups.iter().sum();
    if sum > device_channels {
        return Err(format!(
            "the groups use {sum} channels but the device has {device_channels}"
        ));
    }
    Ok(groups)
}

/// The default layout: all device channels in one flow when that fits.
pub fn default_groups(device_channels: u32) -> Result<Vec<u32>, String> {
    if device_channels <= MAX_GROUP_CHANNELS {
        Ok(vec![device_channels])
    } else {
        Err(format!(
            "the device has {device_channels} channels; set CHANNEL_GROUPS (at most {MAX_GROUP_CHANNELS} per group)"
        ))
    }
}

/// One NMOS port of the instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Port {
    /// The stable label (see SPECIFICATION.md). Labels are part of the contract
    /// with the platform.
    pub label: String,
    pub channels: u32,
    /// Index of the first device channel of the group.
    pub first_channel: u32,
}

/// The ports of an instance: `Capture <n>` senders or `Playback <n>` receivers,
/// numbered from 1. The label scheme is proposed and waits for the owner's OK.
pub fn ports(direction: Direction, groups: &[u32]) -> Vec<Port> {
    let word = match direction {
        Direction::Capture => "Capture",
        Direction::Playback => "Playback",
    };
    let mut first = 0;
    groups
        .iter()
        .enumerate()
        .map(|(i, &channels)| {
            let port = Port {
                label: format!("{word} {}", i + 1),
                channels,
                first_channel: first,
            };
            first += channels;
            port
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_parse_and_check_the_sum() {
        assert_eq!(parse_groups("2,2,2,2", 8), Ok(vec![2, 2, 2, 2]));
        assert_eq!(parse_groups(" 8 ", 20), Ok(vec![8]));
        assert!(parse_groups("2,2", 3).is_err());
        assert!(parse_groups("0", 8).is_err());
        assert!(parse_groups("65", 128).is_err());
        assert!(parse_groups("2,,2", 8).is_err());
        assert!(parse_groups("two", 8).is_err());
    }

    #[test]
    fn the_default_is_one_group_when_it_fits() {
        assert_eq!(default_groups(20), Ok(vec![20]));
        assert!(default_groups(65).is_err());
    }

    #[test]
    fn ports_are_numbered_and_know_their_first_channel() {
        let p = ports(Direction::Capture, &[2, 4, 2]);
        assert_eq!(p[0].label, "Capture 1");
        assert_eq!(p[1].label, "Capture 2");
        assert_eq!((p[1].channels, p[1].first_channel), (4, 2));
        assert_eq!(p[2].first_channel, 6);
        assert_eq!(ports(Direction::Playback, &[8])[0].label, "Playback 1");
    }

    #[test]
    fn directions_parse() {
        assert_eq!(Direction::parse("Capture"), Some(Direction::Capture));
        assert_eq!(Direction::parse("playback "), Some(Direction::Playback));
        assert_eq!(Direction::parse("both"), None);
    }
}
