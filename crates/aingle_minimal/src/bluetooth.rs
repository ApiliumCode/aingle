// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! Bluetooth LE Mesh Transport for IoT Devices
//!
//! This module enables AIngle nodes to communicate via Bluetooth Low Energy (BLE),
//! which is ideal for low-power IoT deployments where WiFi is not available.
//!
//! # Architecture
//!
//! ```text
//! ┌─────────────────┐      BLE       ┌─────────────────┐
//! │   IoT Device A  │◄──────────────►│   IoT Device B  │
//! │   (Peripheral)  │   GATT/ATT     │   (Central)     │
//! └─────────────────┘                └─────────────────┘
//!         │                                  │
//!         └──────────► Mesh ◄────────────────┘
//!                   (Flood/Relay)
//! ```
//!
//! # Features
//!
//! - **Low Power**: Designed for battery-powered devices
//! - **Mesh Networking**: Nodes can relay messages for extended range
//! - **GATT Service**: Standard BLE service for data exchange
//! - **Scanning/Advertising**: Automatic peer discovery
//!
//! # BLE Service Structure
//!
//! - **Service UUID**: `6e400001-b5a3-f393-e0a9-e50e24dcca9e` (Nordic UART)
//! - **TX Characteristic**: Node sends messages
//! - **RX Characteristic**: Node receives messages

use crate::error::{Error, Result};
use crate::network::Message;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::time::{Duration, Instant};

// Desktop BLE (btleplug) - macOS, Linux, Windows
#[cfg(feature = "ble")]
use btleplug::api::{
    Central, Characteristic, Manager as BtManager, Peripheral as BtPeripheral, ScanFilter,
    WriteType,
};
#[cfg(feature = "ble")]
use btleplug::platform::{Adapter, Manager, Peripheral};
use smol::channel::{Receiver, Sender};
#[cfg(feature = "ble")]
use uuid::Uuid;

/// AIngle BLE Service UUID (Nordic UART Service compatible)
pub const AINGLE_SERVICE_UUID: &str = "6e400001-b5a3-f393-e0a9-e50e24dcca9e";

/// TX Characteristic UUID (node sends)
pub const TX_CHAR_UUID: &str = "6e400002-b5a3-f393-e0a9-e50e24dcca9e";

/// RX Characteristic UUID (node receives)
pub const RX_CHAR_UUID: &str = "6e400003-b5a3-f393-e0a9-e50e24dcca9e";

/// Configuration for Bluetooth LE transport
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BleConfig {
    /// Device name to advertise
    pub device_name: String,
    /// Enable mesh relay (forward messages from other nodes)
    pub mesh_relay: bool,
    /// Maximum transmission power in dBm (-40 to +4)
    pub tx_power: i8,
    /// Scan interval in milliseconds
    pub scan_interval_ms: u32,
    /// Scan window in milliseconds (must be <= scan_interval)
    pub scan_window_ms: u32,
    /// Advertising interval in milliseconds
    pub advertising_interval_ms: u32,
    /// Connection timeout
    pub connection_timeout: Duration,
    /// Maximum number of simultaneous connections
    pub max_connections: usize,
    /// Enable passive scanning (no scan responses)
    pub passive_scan: bool,
}

impl Default for BleConfig {
    fn default() -> Self {
        Self {
            device_name: "AIngle-Node".to_string(),
            mesh_relay: true,
            tx_power: 0, // 0 dBm (1mW)
            scan_interval_ms: 100,
            scan_window_ms: 50,
            advertising_interval_ms: 100,
            connection_timeout: Duration::from_secs(10),
            max_connections: 4,
            passive_scan: false,
        }
    }
}

impl BleConfig {
    /// Create configuration for low-power mode
    pub fn low_power() -> Self {
        Self {
            device_name: "AIngle-LP".to_string(),
            mesh_relay: false, // Save power by not relaying
            tx_power: -12,     // Lower power consumption
            scan_interval_ms: 1000,
            scan_window_ms: 100,
            advertising_interval_ms: 500,
            connection_timeout: Duration::from_secs(30),
            max_connections: 2,
            passive_scan: true,
        }
    }

    /// Create configuration for mesh relay node
    pub fn mesh_relay() -> Self {
        Self {
            device_name: "AIngle-Relay".to_string(),
            mesh_relay: true,
            tx_power: 4, // Maximum power for relay
            scan_interval_ms: 50,
            scan_window_ms: 30,
            advertising_interval_ms: 50,
            connection_timeout: Duration::from_secs(5),
            max_connections: 8,
            passive_scan: false,
        }
    }
}

/// BLE connection state
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BleState {
    /// Not initialized
    Uninitialized,
    /// Initialized but not connected
    Idle,
    /// Scanning for devices
    Scanning,
    /// Advertising presence
    Advertising,
    /// Connected to one or more peers
    Connected,
    /// Error state
    Error,
}

/// Information about a discovered BLE peer
#[derive(Debug, Clone)]
pub struct BlePeer {
    /// Unique peer identifier (BLE address)
    pub address: String,
    /// Device name (if available)
    pub name: Option<String>,
    /// RSSI (signal strength in dBm)
    pub rssi: i16,
    /// Time when peer was discovered
    pub discovered_at: Instant,
    /// Time of last activity
    pub last_seen: Instant,
    /// Whether peer supports AIngle service
    pub supports_aingle: bool,
    /// Whether currently connected
    pub connected: bool,
}

impl BlePeer {
    /// Create a new BLE peer from discovery
    pub fn new(address: &str, rssi: i16) -> Self {
        let now = Instant::now();
        Self {
            address: address.to_string(),
            name: None,
            rssi,
            discovered_at: now,
            last_seen: now,
            supports_aingle: false,
            connected: false,
        }
    }

    /// Update peer with new RSSI reading
    pub fn update_rssi(&mut self, rssi: i16) {
        self.rssi = rssi;
        self.last_seen = Instant::now();
    }

    /// Check if peer is stale (not seen recently)
    pub fn is_stale(&self, timeout: Duration) -> bool {
        self.last_seen.elapsed() > timeout
    }
}

/// Statistics for BLE transport
#[derive(Debug, Clone, Default)]
pub struct BleStats {
    /// Number of messages sent
    pub messages_sent: u64,
    /// Number of messages received
    pub messages_received: u64,
    /// Number of bytes sent
    pub bytes_sent: u64,
    /// Number of bytes received
    pub bytes_received: u64,
    /// Number of messages relayed (mesh)
    pub messages_relayed: u64,
    /// Number of connection attempts
    pub connection_attempts: u64,
    /// Number of successful connections
    pub connections_established: u64,
    /// Number of scan cycles completed
    pub scans_completed: u64,
    /// Average RSSI of connected peers
    pub avg_rssi: i16,
}

/// Asynchronous work on the firmware executor. BLE callbacks can be tied to one thread.
#[cfg(feature = "ble-esp32")]
pub type BleFuture<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = Result<T>> + 'a>>;

/// Pass incoming GATT writes and notifications to the manager with `try_send`.
#[cfg(feature = "ble-esp32")]
pub type BleNotifications = Sender<(String, Vec<u8>)>;

/// Hardware operations supplied by firmware through [`BleManager::with_driver`].
///
/// The manager owns peer state, serialization and statistics. See the implementation
/// in `examples/esp32_ble_node/src/nimble.rs` for ESP-IDF.
#[cfg(feature = "ble-esp32")]
pub trait BleDriver {
    /// Configure GATT and return the device's local address.
    fn init(&mut self, notifications: BleNotifications) -> Result<String>;
    fn advertise(&mut self, config: &BleConfig) -> Result<()>;
    fn scan<'a>(&'a mut self, config: &'a BleConfig) -> BleFuture<'a, Vec<BlePeer>>;
    fn connect<'a>(&'a mut self, address: &'a str) -> BleFuture<'a, ()>;
    fn disconnect(&mut self, address: &str) -> Result<()>;
    fn write<'a>(&'a mut self, address: &'a str, payload: &'a [u8]) -> BleFuture<'a, ()>;
    /// Notify local GATT subscribers and return the number of recipients.
    fn notify(&mut self, payload: &[u8]) -> Result<usize>;
    fn stop(&mut self) -> Result<()>;
}

/// BLE transport manager
///
/// Manages Bluetooth Low Energy connections and mesh networking.
///
/// Supports two backends:
/// - `ble` feature: Desktop platforms via btleplug (macOS, Linux, Windows)
/// - `ble-esp32` feature: the hardware driver supplied by the firmware
pub struct BleManager {
    /// Configuration
    config: BleConfig,
    /// Current state
    state: BleState,
    /// Known peers
    peers: HashMap<String, BlePeer>,
    /// Transport statistics
    stats: BleStats,
    /// Local device address
    local_address: Option<String>,
    /// Running state
    running: bool,

    // ========== Desktop (btleplug) fields ==========
    /// BLE adapter (btleplug)
    #[cfg(feature = "ble")]
    adapter: Option<Adapter>,
    /// Connected peripherals (btleplug)
    #[cfg(feature = "ble")]
    peripherals: HashMap<String, Peripheral>,
    /// TX characteristics cache per peripheral
    #[cfg(feature = "ble")]
    tx_chars: HashMap<String, Characteristic>,
    /// Channel for receiving notifications
    notification_rx: Option<Receiver<(String, Vec<u8>)>>,
    /// Channel for sending notifications (used by notification handler)
    #[cfg(feature = "ble")]
    notification_tx: Option<Sender<(String, Vec<u8>)>>,

    #[cfg(feature = "ble-esp32")]
    driver: Option<Box<dyn BleDriver>>,
}

impl BleManager {
    /// Create a new BLE manager
    pub fn new(config: BleConfig) -> Self {
        Self {
            config,
            state: BleState::Uninitialized,
            peers: HashMap::new(),
            stats: BleStats::default(),
            local_address: None,
            running: false,
            // Desktop (btleplug)
            #[cfg(feature = "ble")]
            adapter: None,
            #[cfg(feature = "ble")]
            peripherals: HashMap::new(),
            #[cfg(feature = "ble")]
            tx_chars: HashMap::new(),
            notification_rx: None,
            #[cfg(feature = "ble")]
            notification_tx: None,
            #[cfg(feature = "ble-esp32")]
            driver: None,
        }
    }

    /// Use a firmware driver in place of the desktop adapter.
    #[cfg(feature = "ble-esp32")]
    pub fn with_driver(config: BleConfig, driver: impl BleDriver + 'static) -> Self {
        Self {
            driver: Some(Box::new(driver)),
            ..Self::new(config)
        }
    }

    fn require_init(&self) -> Result<()> {
        if self.state == BleState::Uninitialized {
            return Err(Error::network("BLE manager not initialized"));
        }
        Ok(())
    }

    /// Initialize the BLE stack
    pub async fn init(&mut self) -> Result<()> {
        if self.state != BleState::Uninitialized {
            return Ok(());
        }
        log::info!("Initializing BLE transport: {}", self.config.device_name);

        #[cfg(feature = "ble-esp32")]
        if let Some(driver) = &mut self.driver {
            let (tx, rx) = smol::channel::bounded(16);
            self.local_address = Some(driver.init(tx)?);
            self.notification_rx = Some(rx);
            self.state = BleState::Idle;
            return Ok(());
        }

        #[cfg(not(feature = "ble"))]
        return Err(Error::network(
            "No BLE driver configured. Use BleManager::with_driver",
        ));

        // ========== Desktop (btleplug) ==========
        #[cfg(feature = "ble")]
        {
            // Initialize btleplug manager
            let manager = Manager::new()
                .await
                .map_err(|e| Error::network(format!("Failed to initialize BLE manager: {}", e)))?;

            // Get the first available adapter
            let adapters = manager
                .adapters()
                .await
                .map_err(|e| Error::network(format!("Failed to get BLE adapters: {}", e)))?;

            let adapter = adapters
                .into_iter()
                .next()
                .ok_or_else(|| Error::network("No BLE adapter found".to_string()))?;

            // Get adapter info for local address
            let info = adapter
                .adapter_info()
                .await
                .map_err(|e| Error::network(format!("Failed to get adapter info: {}", e)))?;
            self.local_address = Some(info.to_string());

            log::info!("BLE adapter initialized: {}", info);

            // Create notification channel
            let (tx, rx) = smol::channel::unbounded();
            self.notification_tx = Some(tx);
            self.notification_rx = Some(rx);

            self.adapter = Some(adapter);
            self.state = BleState::Idle;
            Ok(())
        }
    }

    /// Start the BLE transport
    pub async fn start(&mut self) -> Result<()> {
        self.require_init()?;
        if self.running {
            return Ok(());
        }

        log::info!("Starting BLE transport");

        // Start advertising
        self.start_advertising().await?;

        // Release advertising resources if the initial scan fails.
        if let Err(error) = self.start_scanning().await {
            #[cfg(feature = "ble-esp32")]
            if let Some(driver) = &mut self.driver {
                driver.stop()?;
            }
            return Err(error);
        }

        self.running = true;
        Ok(())
    }

    /// Stop the BLE transport
    pub async fn stop(&mut self) -> Result<()> {
        if !self.running {
            return Ok(());
        }

        log::info!("Stopping BLE transport");

        #[cfg(feature = "ble-esp32")]
        if let Some(driver) = &mut self.driver {
            driver.stop()?;
        }

        // Disconnect all peers
        for (addr, peer) in self.peers.iter_mut() {
            if peer.connected {
                log::debug!("Disconnecting from peer: {}", addr);
                peer.connected = false;
            }
        }

        self.running = false;
        self.state = BleState::Idle;
        Ok(())
    }

    /// Start advertising presence
    async fn start_advertising(&mut self) -> Result<()> {
        log::debug!(
            "Starting BLE advertising: {} (interval: {}ms, tx_power: {}dBm)",
            self.config.device_name,
            self.config.advertising_interval_ms,
            self.config.tx_power
        );

        #[cfg(feature = "ble-esp32")]
        if let Some(driver) = &mut self.driver {
            driver.advertise(&self.config)?;
        }

        Ok(())
    }

    /// Start scanning for peers
    pub async fn start_scanning(&mut self) -> Result<()> {
        log::debug!(
            "Starting BLE scan (interval: {}ms, window: {}ms)",
            self.config.scan_interval_ms,
            self.config.scan_window_ms
        );

        self.require_init()?;

        // ========== Desktop (btleplug) ==========
        #[cfg(feature = "ble")]
        if let Some(adapter) = &self.adapter {
            // Create scan filter for AIngle service
            let service_uuid = Uuid::parse_str(AINGLE_SERVICE_UUID)
                .map_err(|e| Error::network(format!("Invalid service UUID: {}", e)))?;

            let filter = ScanFilter {
                services: vec![service_uuid],
            };

            adapter
                .start_scan(filter)
                .await
                .map_err(|e| Error::network(format!("Failed to start BLE scan: {}", e)))?;

            log::info!("BLE scan started with AIngle service filter");

            self.stats.scans_completed += 1;
        }

        #[cfg(feature = "ble-esp32")]
        if let Some(driver) = &mut self.driver {
            for peer in driver.scan(&self.config).await? {
                self.on_peer_discovered(&peer.address, peer.rssi, peer.name.as_deref());
            }
            self.stats.scans_completed += 1;
        }
        self.state = if self.connected_count() == 0 {
            BleState::Scanning
        } else {
            BleState::Connected
        };

        Ok(())
    }

    /// Handle discovered peer
    pub fn on_peer_discovered(&mut self, address: &str, rssi: i16, name: Option<&str>) {
        if let Some(peer) = self.peers.get_mut(address) {
            peer.update_rssi(rssi);
            if name.is_some() {
                peer.name = name.map(String::from);
            }
        } else {
            let mut peer = BlePeer::new(address, rssi);
            peer.name = name.map(String::from);
            log::debug!(
                "Discovered BLE peer: {} ({:?}) RSSI: {}",
                address,
                name,
                rssi
            );
            self.peers.insert(address.to_string(), peer);
        }
    }

    /// Connect to a peer
    pub async fn connect(&mut self, address: &str) -> Result<()> {
        self.require_init()?;
        let peer = self
            .peers
            .get_mut(address)
            .ok_or_else(|| Error::network(format!("Unknown peer: {}", address)))?;

        if peer.connected {
            return Ok(());
        }

        log::info!("Connecting to BLE peer: {}", address);
        self.stats.connection_attempts += 1;

        #[cfg(feature = "ble")]
        if let Some(adapter) = &self.adapter {
            // Find the peripheral by address
            let peripherals = adapter
                .peripherals()
                .await
                .map_err(|e| Error::network(format!("Failed to get peripherals: {}", e)))?;

            let peripheral = peripherals
                .into_iter()
                .find(|p| {
                    if let Ok(Some(props)) = smol::block_on(p.properties()) {
                        props.address.to_string() == address
                    } else {
                        false
                    }
                })
                .ok_or_else(|| Error::network(format!("Peripheral not found: {}", address)))?;

            // Connect to the peripheral
            peripheral
                .connect()
                .await
                .map_err(|e| Error::network(format!("Failed to connect: {}", e)))?;

            // Discover services
            peripheral
                .discover_services()
                .await
                .map_err(|e| Error::network(format!("Failed to discover services: {}", e)))?;

            // Parse UUIDs for characteristics
            let tx_uuid = Uuid::parse_str(TX_CHAR_UUID)
                .map_err(|e| Error::network(format!("Invalid TX UUID: {}", e)))?;
            let rx_uuid = Uuid::parse_str(RX_CHAR_UUID)
                .map_err(|e| Error::network(format!("Invalid RX UUID: {}", e)))?;

            // Find TX and RX characteristics
            for service in peripheral.services() {
                for char in &service.characteristics {
                    if char.uuid == tx_uuid {
                        self.tx_chars.insert(address.to_string(), char.clone());
                        log::debug!("Found TX characteristic for {}", address);
                    }
                    if char.uuid == rx_uuid {
                        // Subscribe to RX notifications
                        peripheral.subscribe(&char).await.map_err(|e| {
                            Error::network(format!("Failed to subscribe to RX: {}", e))
                        })?;
                        log::debug!("Subscribed to RX characteristic for {}", address);
                    }
                }
            }

            // Store the peripheral
            self.peripherals.insert(address.to_string(), peripheral);
        }

        #[cfg(feature = "ble-esp32")]
        if let Some(driver) = &mut self.driver {
            driver.connect(address).await?;
        }

        // Update peer state
        let peer = self.peers.get_mut(address).unwrap();
        peer.connected = true;
        peer.supports_aingle = true;
        self.stats.connections_established += 1;
        self.state = BleState::Connected;

        Ok(())
    }

    /// Disconnect from a peer
    pub async fn disconnect(&mut self, address: &str) -> Result<()> {
        let peer = self
            .peers
            .get_mut(address)
            .ok_or_else(|| Error::network(format!("Unknown peer: {}", address)))?;

        if !peer.connected {
            return Ok(());
        }

        log::info!("Disconnecting from BLE peer: {}", address);

        // ========== Desktop (btleplug) ==========
        #[cfg(feature = "ble")]
        if self.adapter.is_some() {
            // Disconnect the btleplug peripheral
            if let Some(peripheral) = self.peripherals.remove(address) {
                peripheral
                    .disconnect()
                    .await
                    .map_err(|e| Error::network(format!("Failed to disconnect: {}", e)))?;
            }

            // Clean up cached characteristics
            self.tx_chars.remove(address);
        }

        #[cfg(feature = "ble-esp32")]
        if let Some(driver) = &mut self.driver {
            driver.disconnect(address)?;
        }

        peer.connected = false;

        // Update state if no more connections
        if !self.peers.values().any(|p| p.connected) {
            self.state = BleState::Scanning;
        }

        Ok(())
    }

    /// Send message to a peer
    pub async fn send(&mut self, address: &str, message: &Message) -> Result<()> {
        let peer = self
            .peers
            .get(address)
            .ok_or_else(|| Error::network(format!("Unknown peer: {}", address)))?;

        if !peer.connected {
            return Err(Error::network(format!("Peer not connected: {}", address)));
        }

        let payload =
            serde_json::to_vec(message).map_err(|e| Error::Serialization(e.to_string()))?;

        // ========== Desktop (btleplug) ==========
        #[cfg(feature = "ble")]
        if self.adapter.is_some() {
            let peripheral = self
                .peripherals
                .get(address)
                .ok_or_else(|| Error::network(format!("Peripheral not found: {}", address)))?;

            let tx_char = self.tx_chars.get(address).ok_or_else(|| {
                Error::network(format!("TX characteristic not found: {}", address))
            })?;

            // Write to TX characteristic (without response for speed)
            peripheral
                .write(tx_char, &payload, WriteType::WithoutResponse)
                .await
                .map_err(|e| Error::network(format!("Failed to send: {}", e)))?;
        }

        #[cfg(feature = "ble-esp32")]
        if let Some(driver) = &mut self.driver {
            driver.write(address, &payload).await?;
        }

        self.stats.messages_sent += 1;
        self.stats.bytes_sent += payload.len() as u64;

        log::debug!("Sent BLE message to {} ({} bytes)", address, payload.len());
        Ok(())
    }

    /// Broadcast message to all connected peers (mesh)
    pub async fn broadcast(&mut self, message: &Message) -> Result<usize> {
        self.require_init()?;
        let connected_peers: Vec<String> = self
            .peers
            .iter()
            .filter(|(_, p)| p.connected)
            .map(|(addr, _)| addr.clone())
            .collect();

        let mut sent_count = 0;

        #[cfg(feature = "ble-esp32")]
        if let Some(driver) = &mut self.driver {
            let payload = serde_json::to_vec(message)?;
            let subscribers = driver.notify(&payload)?;
            sent_count += subscribers;
            self.stats.messages_sent += subscribers as u64;
            self.stats.bytes_sent += (payload.len() * subscribers) as u64;
        }

        for address in connected_peers {
            match self.send(&address, message).await {
                Ok(()) => {
                    log::debug!("Broadcast to {}", address);
                    sent_count += 1;
                }
                Err(e) => {
                    log::warn!("Failed to broadcast to {}: {}", address, e);
                }
            }
        }

        Ok(sent_count)
    }

    /// Receive message from any peer
    pub async fn recv(&mut self) -> Result<Option<(String, Message)>> {
        let Some(rx) = &self.notification_rx else {
            return Err(Error::network("BLE notifications not initialized"));
        };
        match rx.try_recv() {
            Ok((address, data)) => {
                let message = serde_json::from_slice(&data)?;
                self.stats.messages_received += 1;
                self.stats.bytes_received += data.len() as u64;
                log::debug!(
                    "Received BLE message from {} ({} bytes)",
                    address,
                    data.len()
                );
                Ok(Some((address, message)))
            }
            Err(smol::channel::TryRecvError::Empty) => Ok(None),
            Err(smol::channel::TryRecvError::Closed) => {
                Err(Error::network("Notification channel closed"))
            }
        }
    }

    /// Relay message through mesh (if enabled)
    pub async fn relay(&mut self, source: &str, message: &Message) -> Result<usize> {
        if !self.config.mesh_relay {
            return Ok(0);
        }

        let connected_peers: Vec<String> = self
            .peers
            .iter()
            .filter(|(addr, p)| p.connected && *addr != source)
            .map(|(addr, _)| addr.clone())
            .collect();

        let mut relayed_count = 0;

        for address in connected_peers {
            match self.send(&address, message).await {
                Ok(()) => {
                    log::debug!("Relayed from {} to {}", source, address);
                    relayed_count += 1;
                }
                Err(e) => {
                    log::warn!("Failed to relay to {}: {}", address, e);
                }
            }
        }

        self.stats.messages_relayed += relayed_count as u64;

        Ok(relayed_count)
    }

    /// Get current state
    pub fn state(&self) -> BleState {
        self.state
    }

    /// Check if running
    pub fn is_running(&self) -> bool {
        self.running
    }

    /// Get number of connected peers
    pub fn connected_count(&self) -> usize {
        self.peers.values().filter(|p| p.connected).count()
    }

    /// Get all known peers
    pub fn peers(&self) -> impl Iterator<Item = &BlePeer> {
        self.peers.values()
    }

    /// Get connected peers
    pub fn connected_peers(&self) -> impl Iterator<Item = &BlePeer> {
        self.peers.values().filter(|p| p.connected)
    }

    /// Get peer by address
    pub fn get_peer(&self, address: &str) -> Option<&BlePeer> {
        self.peers.get(address)
    }

    /// Get statistics
    pub fn stats(&self) -> &BleStats {
        &self.stats
    }

    /// Clean up stale peers
    pub fn cleanup_stale_peers(&mut self, timeout: Duration) {
        let stale: Vec<String> = self
            .peers
            .iter()
            .filter(|(_, p)| !p.connected && p.is_stale(timeout))
            .map(|(addr, _)| addr.clone())
            .collect();

        for addr in stale {
            log::debug!("Removing stale peer: {}", addr);
            self.peers.remove(&addr);
        }
    }

    /// Get local device address
    pub fn local_address(&self) -> Option<&str> {
        self.local_address.as_deref()
    }
}

// ============================================================================
// Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_ble_config_default() {
        let config = BleConfig::default();
        assert_eq!(config.device_name, "AIngle-Node");
        assert!(config.mesh_relay);
        assert_eq!(config.tx_power, 0);
        assert_eq!(config.max_connections, 4);
    }

    #[test]
    fn test_ble_config_low_power() {
        let config = BleConfig::low_power();
        assert_eq!(config.device_name, "AIngle-LP");
        assert!(!config.mesh_relay);
        assert_eq!(config.tx_power, -12);
        assert!(config.passive_scan);
    }

    #[test]
    fn test_ble_config_mesh_relay() {
        let config = BleConfig::mesh_relay();
        assert!(config.mesh_relay);
        assert_eq!(config.tx_power, 4);
        assert_eq!(config.max_connections, 8);
    }

    #[test]
    fn test_ble_peer_creation() {
        let peer = BlePeer::new("AA:BB:CC:DD:EE:FF", -50);
        assert_eq!(peer.address, "AA:BB:CC:DD:EE:FF");
        assert_eq!(peer.rssi, -50);
        assert!(!peer.connected);
        assert!(peer.name.is_none());
    }

    #[test]
    fn test_ble_peer_update_rssi() {
        let mut peer = BlePeer::new("AA:BB:CC:DD:EE:FF", -50);
        std::thread::sleep(Duration::from_millis(10));
        peer.update_rssi(-40);
        assert_eq!(peer.rssi, -40);
    }

    #[test]
    fn test_ble_peer_stale() {
        let peer = BlePeer::new("AA:BB:CC:DD:EE:FF", -50);
        assert!(!peer.is_stale(Duration::from_secs(60)));
        // Can't easily test stale=true without sleeping
    }

    #[test]
    fn test_ble_manager_creation() {
        let config = BleConfig::default();
        let manager = BleManager::new(config);
        assert_eq!(manager.state(), BleState::Uninitialized);
        assert!(!manager.is_running());
        assert_eq!(manager.connected_count(), 0);
    }

    #[test]
    fn test_ble_manager_peer_discovery() {
        let mut manager = BleManager::new(BleConfig::default());
        manager.on_peer_discovered("AA:BB:CC:DD:EE:FF", -50, Some("Test Device"));

        assert_eq!(manager.peers().count(), 1);
        let peer = manager.get_peer("AA:BB:CC:DD:EE:FF").unwrap();
        assert_eq!(peer.rssi, -50);
        assert_eq!(peer.name, Some("Test Device".to_string()));
    }

    #[test]
    fn test_ble_manager_peer_update() {
        let mut manager = BleManager::new(BleConfig::default());
        manager.on_peer_discovered("AA:BB:CC:DD:EE:FF", -50, None);
        manager.on_peer_discovered("AA:BB:CC:DD:EE:FF", -40, Some("Updated Name"));

        let peer = manager.get_peer("AA:BB:CC:DD:EE:FF").unwrap();
        assert_eq!(peer.rssi, -40);
        assert_eq!(peer.name, Some("Updated Name".to_string()));
    }

    #[test]
    fn test_ble_receive_notifications() {
        let mut manager = BleManager::new(BleConfig::default());
        let (tx, rx) = smol::channel::bounded(2);
        manager.notification_rx = Some(rx);
        let data = serde_json::to_vec(&Message::Ping {
            node_id: "node".into(),
        })
        .unwrap();
        tx.try_send(("peer".into(), vec![])).unwrap();
        tx.try_send(("peer".into(), data.clone())).unwrap();

        smol::block_on(async {
            assert!(matches!(manager.recv().await, Err(Error::Serialization(_))));
            let (source, message) = manager.recv().await.unwrap().unwrap();
            assert_eq!(source, "peer");
            assert!(matches!(message, Message::Ping { node_id } if node_id == "node"));
            assert!(manager.recv().await.unwrap().is_none());
            assert_eq!(manager.stats().messages_received, 1);
            assert_eq!(manager.stats().bytes_received, data.len() as u64);
        });
    }

    #[cfg(all(feature = "ble-esp32", not(feature = "ble")))]
    #[test]
    fn firmware_requires_a_driver() {
        let mut manager = BleManager::new(BleConfig::default());
        smol::block_on(async {
            assert!(manager
                .init()
                .await
                .unwrap_err()
                .to_string()
                .contains("with_driver"));
            assert!(manager.start().await.is_err());
            assert!(manager.start_scanning().await.is_err());
            assert_eq!(manager.state(), BleState::Uninitialized);
            assert!(!manager.is_running());
        });
    }

    #[cfg(feature = "ble-esp32")]
    #[test]
    fn firmware_driver_round_trip() {
        #[derive(Default)]
        struct Loopback {
            notifications: Option<BleNotifications>,
            advertising: bool,
            connected: bool,
        }

        impl BleDriver for Loopback {
            fn init(&mut self, notifications: BleNotifications) -> Result<String> {
                self.notifications = Some(notifications);
                Ok("local".into())
            }
            fn advertise(&mut self, _: &BleConfig) -> Result<()> {
                assert!(!self.advertising);
                self.advertising = true;
                Ok(())
            }
            fn scan<'a>(&'a mut self, _: &'a BleConfig) -> BleFuture<'a, Vec<BlePeer>> {
                assert!(self.advertising);
                Box::pin(async { Ok(vec![BlePeer::new("remote", -42)]) })
            }
            fn connect<'a>(&'a mut self, address: &'a str) -> BleFuture<'a, ()> {
                assert_eq!(address, "remote");
                self.connected = true;
                Box::pin(async { Ok(()) })
            }
            fn disconnect(&mut self, _: &str) -> Result<()> {
                self.connected = false;
                Ok(())
            }
            fn write<'a>(&'a mut self, address: &'a str, payload: &'a [u8]) -> BleFuture<'a, ()> {
                assert!(self.connected);
                self.notifications
                    .as_ref()
                    .unwrap()
                    .try_send((address.into(), payload.to_vec()))
                    .unwrap();
                Box::pin(async { Ok(()) })
            }
            fn notify(&mut self, _: &[u8]) -> Result<usize> {
                Ok(1)
            }
            fn stop(&mut self) -> Result<()> {
                assert!(!self.connected);
                self.advertising = false;
                Ok(())
            }
        }

        smol::block_on(async {
            let mut manager = BleManager::with_driver(BleConfig::default(), Loopback::default());
            manager.init().await.unwrap();
            assert_eq!(manager.local_address(), Some("local"));
            manager.start().await.unwrap();
            assert_eq!(manager.get_peer("remote").unwrap().rssi, -42);
            manager.connect("remote").await.unwrap();
            let ping = Message::Ping {
                node_id: "local".into(),
            };
            assert_eq!(manager.broadcast(&ping).await.unwrap(), 2);
            let (source, message) = manager.recv().await.unwrap().unwrap();
            assert_eq!(source, "remote");
            assert!(matches!(message, Message::Ping { node_id } if node_id == "local"));
            assert_eq!(manager.stats().messages_sent, 2);
            manager.disconnect("remote").await.unwrap();
            assert!(manager.send("remote", &ping).await.is_err());
            manager.stop().await.unwrap();
            assert_eq!(manager.state(), BleState::Idle);
            manager.start().await.unwrap();
            manager.stop().await.unwrap();
        });
    }

    #[test]
    fn test_ble_stats_default() {
        let stats = BleStats::default();
        assert_eq!(stats.messages_sent, 0);
        assert_eq!(stats.messages_received, 0);
        assert_eq!(stats.messages_relayed, 0);
        assert_eq!(stats.connections_established, 0);
    }

    #[test]
    fn test_ble_state_equality() {
        assert_eq!(BleState::Idle, BleState::Idle);
        assert_ne!(BleState::Connected, BleState::Scanning);
    }
}
