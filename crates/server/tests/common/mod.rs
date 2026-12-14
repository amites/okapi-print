//! Shared by the integration tests: starts the service on free ports with a
//! throwaway data directory.

use std::path::PathBuf;
use std::sync::Arc;

use label_print_bridge::devices::DeviceProvider;
use label_print_bridge::{Config, Running};

pub async fn start(
    name: &str,
    allowed_origins: &[&str],
    devices: Arc<dyn DeviceProvider>,
) -> (Running, PathBuf) {
    let data_dir = std::env::temp_dir().join(format!("label-print-bridge-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&data_dir);
    let config = Config {
        http_port: 0,
        https_port: 0,
        data_dir: data_dir.clone(),
        allowed_origins: allowed_origins.iter().map(|origin| origin.to_string()).collect(),
    };
    let running = label_print_bridge::start(config, devices).await.unwrap();
    (running, data_dir)
}
