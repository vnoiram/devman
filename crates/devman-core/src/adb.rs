//! `adb devices -l` parsing and emulator helpers.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceState {
    Device,
    Offline,
    Unauthorized,
    Other,
}

impl DeviceState {
    fn parse(s: &str) -> Self {
        match s {
            "device" => Self::Device,
            "offline" => Self::Offline,
            "unauthorized" => Self::Unauthorized,
            _ => Self::Other,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdbDevice {
    pub serial: String,
    pub state: DeviceState,
    pub raw_state: String,
    pub model: Option<String>,
    pub product: Option<String>,
    pub device: Option<String>,
    pub transport_id: Option<String>,
}

impl AdbDevice {
    pub fn is_emulator(&self) -> bool {
        self.serial.starts_with("emulator-")
    }
}

/// Parse `adb devices -l` output. Skips the header and daemon start-up noise.
pub fn parse_adb_devices(out: &str) -> Vec<AdbDevice> {
    let mut v = Vec::new();
    for line in out.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with("List of devices") || line.starts_with('*') {
            continue;
        }
        let mut it = line.split_whitespace();
        let (Some(serial), Some(state)) = (it.next(), it.next()) else {
            continue;
        };
        let mut d = AdbDevice {
            serial: serial.to_string(),
            state: DeviceState::parse(state),
            raw_state: state.to_string(),
            model: None,
            product: None,
            device: None,
            transport_id: None,
        };
        for tok in it {
            if let Some((k, val)) = tok.split_once(':') {
                let val = Some(val.replace('_', " ")).filter(|s| !s.is_empty());
                match k {
                    "model" => d.model = val,
                    "product" => d.product = val,
                    "device" => d.device = val,
                    "transport_id" => d.transport_id = val,
                    _ => {}
                }
            }
        }
        v.push(d);
    }
    v
}

/// Parse `adb emu avd name` output (first line is the name, then `OK`).
pub fn parse_avd_name(out: &str) -> Option<String> {
    out.lines()
        .map(|l| l.trim())
        .find(|l| !l.is_empty() && *l != "OK")
        .map(|s| s.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "* daemon not running; starting now at tcp:5037\n* daemon started successfully\nList of devices attached\nemulator-5554          device product:sdk_gphone64_x86_64 model:sdk_gphone64_x86_64 device:emu64xa transport_id:1\nR58M12ABCDE            device usb:1-2 product:beyond1 model:SM_G973F device:beyond1 transport_id:2\n0123456789ABCDEF       unauthorized usb:1-3 transport_id:3\n192.168.0.5:5555       offline\n";

    #[test]
    fn parses_sample() {
        let d = parse_adb_devices(SAMPLE);
        assert_eq!(d.len(), 4);
        assert!(d[0].is_emulator());
        assert_eq!(d[1].model.as_deref(), Some("SM G973F"));
        assert_eq!(d[1].state, DeviceState::Device);
        assert_eq!(d[2].state, DeviceState::Unauthorized);
        assert_eq!(d[3].state, DeviceState::Offline);
        assert_eq!(d[3].serial, "192.168.0.5:5555");
    }

    #[test]
    fn empty_and_header_only() {
        assert!(parse_adb_devices("").is_empty());
        assert!(parse_adb_devices("List of devices attached\n\n").is_empty());
    }

    #[test]
    fn avd_name() {
        assert_eq!(
            parse_avd_name("Pixel_7\r\nOK\r\n").as_deref(),
            Some("Pixel_7")
        );
        assert_eq!(parse_avd_name("OK\n"), None);
    }
}
