//! Access to printers, whatever they are connected by.

use std::sync::Arc;

use serde_json::{json, Value};

use crate::preferences::Preferences;

pub const DEVICE_TYPE_PRINTER: &str = "printer";
/// API level the reference service reports for every device.
pub const DEVICE_API_VERSION: u64 = 5;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    pub name: String,
    pub uid: String,
    pub connection: String,
    pub device_type: String,
    pub provider: String,
    pub manufacturer: String,
}

impl Device {
    pub fn to_json(&self) -> Value {
        json!({
            "deviceType": self.device_type,
            "uid": self.uid,
            "provider": self.provider,
            "name": self.name,
            "connection": self.connection,
            "version": DEVICE_API_VERSION,
            "manufacturer": self.manufacturer,
        })
    }

    /// The plain-text description the reference service gives for a default
    /// device when no type is asked for.
    pub fn to_text(&self) -> String {
        format!(
            "Device: \n\tName: {}\n\tType: {}\n\tConnection: {}\n\tID: {}\n\tProvider: {}\n\tManufacturer: {}",
            self.name, self.device_type, self.connection, self.uid, self.provider, self.manufacturer
        )
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum DeviceError {
    /// The device could not be written to or read from.
    Io(String),
}

pub trait DeviceProvider: Send + Sync {
    /// Devices currently connected.
    fn devices(&self) -> Vec<Device>;

    /// The device used when a client asks for the default of a type.
    fn default_device(&self, device_type: &str) -> Option<Device> {
        self.devices()
            .into_iter()
            .find(|device| device.device_type == device_type)
    }

    fn write(&self, device: &Device, data: &[u8]) -> Result<(), DeviceError>;

    /// Whatever the device has sent since the last read; empty if nothing.
    fn read(&self, device: &Device) -> Result<Vec<u8>, DeviceError>;
}

/// A provider with no devices.
pub struct NoDevices;

impl DeviceProvider for NoDevices {
    fn devices(&self) -> Vec<Device> {
        Vec::new()
    }

    fn write(&self, _device: &Device, _data: &[u8]) -> Result<(), DeviceError> {
        Err(DeviceError::Io("no devices are connected".to_string()))
    }

    fn read(&self, _device: &Device) -> Result<Vec<u8>, DeviceError> {
        Err(DeviceError::Io("no devices are connected".to_string()))
    }
}

/// Another provider's devices, with the user's choice of default printer.
pub struct Preferring {
    inner: Arc<dyn DeviceProvider>,
    preferences: Arc<Preferences>,
}

impl Preferring {
    pub fn new(inner: Arc<dyn DeviceProvider>, preferences: Arc<Preferences>) -> Preferring {
        Preferring { inner, preferences }
    }
}

impl DeviceProvider for Preferring {
    fn devices(&self) -> Vec<Device> {
        self.inner.devices()
    }

    /// The chosen printer if it is connected; otherwise whatever the inner
    /// provider would give, so unplugging it does not leave clients with
    /// nothing.
    fn default_device(&self, device_type: &str) -> Option<Device> {
        let chosen = self.preferences.default_printer().and_then(|uid| {
            self.inner
                .devices()
                .into_iter()
                .find(|device| device.uid == uid && device.device_type == device_type)
        });
        chosen.or_else(|| self.inner.default_device(device_type))
    }

    fn write(&self, device: &Device, data: &[u8]) -> Result<(), DeviceError> {
        self.inner.write(device, data)
    }

    fn read(&self, device: &Device) -> Result<Vec<u8>, DeviceError> {
        self.inner.read(device)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Two;

    fn printer(uid: &str) -> Device {
        Device {
            name: uid.to_string(),
            uid: uid.to_string(),
            connection: "usb".to_string(),
            device_type: DEVICE_TYPE_PRINTER.to_string(),
            provider: "example.Provider".to_string(),
            manufacturer: "Example".to_string(),
        }
    }

    impl DeviceProvider for Two {
        fn devices(&self) -> Vec<Device> {
            vec![printer("first"), printer("second")]
        }

        fn write(&self, _device: &Device, _data: &[u8]) -> Result<(), DeviceError> {
            Ok(())
        }

        fn read(&self, _device: &Device) -> Result<Vec<u8>, DeviceError> {
            Ok(Vec::new())
        }
    }

    fn preferring(name: &str) -> (Preferring, Arc<Preferences>) {
        let dir = std::env::temp_dir().join(format!("label-print-bridge-devices-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let preferences = Arc::new(Preferences::load(&dir));
        (Preferring::new(Arc::new(Two), preferences.clone()), preferences)
    }

    fn default_uid(provider: &Preferring) -> Option<String> {
        provider.default_device(DEVICE_TYPE_PRINTER).map(|device| device.uid)
    }

    #[test]
    fn the_chosen_printer_is_the_default_while_it_is_connected() {
        let (provider, preferences) = preferring("chosen");
        assert_eq!(default_uid(&provider).as_deref(), Some("first"));

        preferences.set_default_printer(Some("second".to_string())).unwrap();
        assert_eq!(default_uid(&provider).as_deref(), Some("second"));

        preferences.set_default_printer(Some("unplugged".to_string())).unwrap();
        assert_eq!(default_uid(&provider).as_deref(), Some("first"));

        preferences.set_default_printer(None).unwrap();
        assert_eq!(default_uid(&provider).as_deref(), Some("first"));
    }

    #[test]
    fn a_chosen_printer_is_not_the_default_of_another_type() {
        let (provider, preferences) = preferring("type");
        preferences.set_default_printer(Some("second".to_string())).unwrap();
        assert_eq!(provider.default_device("scale"), None);
    }

    #[test]
    fn describes_a_device_the_way_the_reference_does() {
        let device = Device {
            name: "Model (SERIAL0001)".to_string(),
            uid: "usb#example".to_string(),
            connection: "usb".to_string(),
            device_type: DEVICE_TYPE_PRINTER.to_string(),
            provider: "example.Provider".to_string(),
            manufacturer: "Example".to_string(),
        };
        assert_eq!(
            device.to_text(),
            "Device: \n\tName: Model (SERIAL0001)\n\tType: printer\n\tConnection: usb\n\tID: usb#example\n\tProvider: example.Provider\n\tManufacturer: Example"
        );
        assert_eq!(device.to_json()["version"], 5);
    }
}
