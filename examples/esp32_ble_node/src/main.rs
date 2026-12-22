//! AIngle ESP32 BLE Node Example
//!
//! This example demonstrates running an AIngle minimal node on ESP32
//! with Bluetooth Low Energy (BLE) connectivity using the NimBLE stack.
//!
//! ## Features
//! - BLE advertising and scanning
//! - Peer discovery and connection
//! - Sensor data publishing over BLE
//! - Low-power sampling profile
//!
//! ## Hardware Requirements
//! - ESP32, ESP32-C3, or ESP32-S3 development board
//! - Uses simulated DHT22 readings so no external sensor is required.
//!
//! ## Build Instructions
//! ```bash
//! # Install ESP toolchain
//! cargo install espup ldproxy espflash
//! espup install
//! . $HOME/export-esp.sh
//!
//! # Build for ESP32
//! cargo +esp build --locked --release --target xtensa-esp32-espidf
//!
//! # Flash to device
//! espflash flash target/xtensa-esp32-espidf/release/esp32-ble-node
//! ```

mod nimble;

use std::time::{Duration, Instant};

use aingle_minimal::{
    network::Message, sensors::adapters::Dht22Sensor, BleConfig, BleManager, Config, MinimalNode,
    PowerManager, PowerProfile, Sensor, StorageConfig, TransportConfig,
};
use esp_idf_svc::{
    hal::{delay::FreeRtos, task::block_on},
    log::EspLogger,
};
use log::{error, info, warn};

const DEVICE_NAME: &str = "AIngle-ESP32";
const SCAN_INTERVAL: Duration = Duration::from_secs(30);

fn main() {
    esp_idf_svc::sys::link_patches();
    EspLogger::initialize_default();

    if let Err(e) = block_on(run_node()) {
        error!("Node error: {e}");
        loop {
            FreeRtos::delay_ms(1000);
        }
    }
}

async fn run_node() -> aingle_minimal::Result<()> {
    let mut power = PowerManager::new();
    power.set_power_profile(PowerProfile::LowPower);
    let sensor = Dht22Sensor::new(); // Simulated temperature and humidity.
    let mut node = MinimalNode::new(Config {
        // The NimBLE driver below owns the radio. Do not start CoAP or mDNS.
        transport: TransportConfig::Memory,
        enable_mdns: false,
        // Keep the most recent eight pairs of sensor readings in volatile RAM.
        storage: StorageConfig {
            aggressive_pruning: true,
            keep_recent: 16,
            max_size: 16 * 1024,
            ..StorageConfig::memory()
        },
        ..Config::iot_mode()
    })?;

    let mut ble = BleManager::with_driver(
        BleConfig {
            device_name: DEVICE_NAME.into(),
            ..BleConfig::default()
        },
        nimble::NimbleDriver::default(),
    );
    ble.init().await?;
    let local_address = ble.local_address().unwrap_or(DEVICE_NAME).to_owned();
    info!("BLE initialized. Local address: {local_address}");
    ble.start().await?;
    connect_discovered(&mut ble).await;

    let mut last_scan = Instant::now();
    let mut last_read = Instant::now();
    loop {
        if last_scan.elapsed() >= SCAN_INTERVAL {
            match ble.start_scanning().await {
                Ok(()) => connect_discovered(&mut ble).await,
                Err(e) => warn!("Scan failed: {e}"),
            }
            last_scan = Instant::now();
        }

        if last_read.elapsed() >= power.get_power_profile().sensor_sampling_interval() {
            last_read = Instant::now();
            for reading in [sensor.read()?, sensor.read_humidity()?] {
                node.create_entry(&reading)?;
                let kind = reading.sensor_type.name();
                info!("{kind}: {:.1}{}", reading.value, reading.unit);
                // Keep the BLE frame small while retaining the full reading locally.
                let message = Message::RemoteCall {
                    request_id: format!("{}-{kind}", reading.timestamp),
                    from: local_address.clone(),
                    method: format!("sensor.{kind}"),
                    payload: serde_json::to_vec(&(reading.value, reading.unit))?,
                };
                ble.broadcast(&message).await?;
            }
        }

        loop {
            match ble.recv().await {
                Ok(Some((
                    address,
                    Message::RemoteCall {
                        method, payload, ..
                    },
                ))) => {
                    if let Ok((value, unit)) = serde_json::from_slice::<(f64, String)>(&payload) {
                        info!("{address} {method}: {value:.1}{unit}");
                    }
                }
                Ok(Some(_)) => continue,
                Ok(None) => break,
                Err(e) => {
                    warn!("Invalid BLE message: {e}");
                    break;
                }
            }
        }
        FreeRtos::delay_ms(1000);
    }
}

async fn connect_discovered(ble: &mut BleManager) {
    let addresses: Vec<_> = ble
        .peers()
        .filter(|peer| !peer.connected)
        .map(|peer| peer.address.clone())
        .collect();
    for address in addresses {
        match ble.connect(&address).await {
            Ok(()) => info!("Connected to {address}"),
            Err(e) => warn!("Failed to connect to {address}: {e}"),
        }
    }
}
