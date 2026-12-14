//! Access to printers. Nothing can be reached yet: this is the seam where
//! USB and network printers will be added.

use serde_json::{json, Value};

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

#[cfg(test)]
mod tests {
    use super::*;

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
