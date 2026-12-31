<p align="center">
  <img src="https://raw.githubusercontent.com/ApiliumCode/aingle/main/assets/aingle.svg" alt="AIngle" width="112" height="112"/>
</p>

<p align="center">
  <strong>The Semantic Infrastructure for Intelligent Applications</strong>
</p>

<p align="center">
  <em>Enabling enterprises to build secure, scalable, and intelligent distributed systems</em>
</p>

<p align="center">
  <a href="https://github.com/ApiliumCode/aingle/actions/workflows/ci.yml"><img src="https://github.com/ApiliumCode/aingle/actions/workflows/ci.yml/badge.svg" alt="Build Status"></a>
  <a href="./LICENSE"><img src="https://img.shields.io/badge/License-MPL--2.0-blue.svg" alt="MPL-2.0"></a>
  <a href="https://www.rust-lang.org/"><img src="https://img.shields.io/badge/rust-1.70%2B-orange.svg" alt="Rust"></a>
</p>

<p align="center">
  <a href="#features">Features</a> •
  <a href="#quick-start">Quick Start</a> •
  <a href="#platform-support">Platforms</a> •
  <a href="#esp32-setup">ESP32 Setup</a> •
  <a href="https://apilium.com">Website</a>
</p>

---

# AIngle Minimal

Ultra-lightweight AIngle node for IoT devices with **< 1MB RAM** footprint. Supports ESP32, Raspberry Pi, and desktop platforms.

## WebRTC signaling

The optional signaling server listens on `127.0.0.1:19080` by default.
For remote peers, terminate TLS at a reverse proxy that supports WebSocket
upgrades and configure clients with a `wss://` endpoint. Keep the unencrypted
listener private. Plain WebSocket clients are accepted only for loopback
destinations. An existing remote plaintext deployment needs a TLS endpoint
before upgrading its clients.

## Features

| Feature | Description | Use Case |
|---------|-------------|----------|
| `coap` | CoAP protocol (default) | IoT communication |
| `rest` | REST API server | SDK integration |
| `sqlite` | SQLite storage | Edge devices |
| `rocksdb` | RocksDB storage | High-performance |
| `ble` | Bluetooth LE (Desktop) | macOS/Linux/Windows |
| `ble-esp32` | Portable BLE driver interface | ESP32 firmware |
| `webrtc` | WebRTC transport | Browser nodes |
| `hw_wallet` | Ledger/Trezor support | Secure signing |
| `smart_agents` | Kaneru AI agents | Edge intelligence |

## Quick Start

```toml
# Cargo.toml
[dependencies]
aingle_minimal = "0.3"
```

```rust,ignore
use aingle_minimal::{MinimalNode, Config};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let config = Config::iot_mode();
    let mut node = MinimalNode::new(config)?;
    smol::block_on(node.run())?;
    Ok(())
}
```

## REST API & SDKs

Enable the `rest` feature to expose an HTTP API for SDK integration:

```bash
# Run with REST API on port 19080
aingle-minimal run --rest-port 19080
```

### Endpoints

| Method | Path | Description |
|--------|------|-------------|
| GET | `/api/v1/info` | Node information |
| POST | `/api/v1/entries` | Create entry |
| GET | `/api/v1/entries/:hash` | Get entry |
| GET | `/api/v1/peers` | List peers |
| GET | `/api/v1/stats` | Statistics |

### Official SDKs

| Language | Package |
|----------|---------|
| JavaScript | [@apilium/aingle-sdk](https://github.com/ApiliumCode/aingle-sdk-js) |
| Python | [aingle-sdk](https://github.com/ApiliumCode/aingle-sdk-python) |
| Go | [aingle-sdk-go](https://github.com/ApiliumCode/aingle-sdk-go) |
| Swift | [AIngleSDK](https://github.com/ApiliumCode/aingle-sdk-swift) |
| Kotlin | [aingle-sdk](https://github.com/ApiliumCode/aingle-sdk-kotlin) |

## Platform Support

| Platform | Target | BLE Feature |
|----------|--------|-------------|
| macOS | `aarch64-apple-darwin` | `ble` |
| Linux | `x86_64-unknown-linux-gnu` | `ble` |
| Windows | `x86_64-pc-windows-msvc` | `ble` |
| **ESP32** | `xtensa-esp32-espidf` | `ble-esp32` |
| **ESP32-C3** | `riscv32imc-esp-espidf` | `ble-esp32` |
| **ESP32-S3** | `xtensa-esp32s3-espidf` | `ble-esp32` |

## ESP32 Setup

The `ble-esp32` feature exposes `BleDriver` and `BleManager::with_driver`.
The [firmware example](https://github.com/ApiliumCode/aingle/tree/main/examples/esp32_ble_node)
owns the NimBLE implementation, ESP-IDF configuration and lockfile. Pass
`nimble::NimbleDriver::default()` from the firmware to the startup function.

```rust
# #[cfg(feature = "ble-esp32")]
async fn start_ble(
    driver: impl aingle_minimal::BleDriver + 'static,
) -> aingle_minimal::Result<aingle_minimal::BleManager> {
    use aingle_minimal::{BleConfig, BleManager};

    let mut ble = BleManager::with_driver(BleConfig::default(), driver);
    ble.init().await?;
    ble.start().await?;
    Ok(ble)
}
```

With only the firmware BLE feature enabled, `BleManager::new(...).init()`
returns an error until the application supplies a driver. The example uses
simulated DHT22 readings. Hardware operation remains unverified.

### 1. Install ESP Toolchain

```bash
# Install espup (ESP Rust toolchain installer)
cargo install espup ldproxy espflash
espup install

# Source the environment (add to .bashrc/.zshrc)
. $HOME/export-esp.sh
```

### 2. Check the firmware's `sdkconfig.defaults`

```ini
# Required for BLE
CONFIG_BT_ENABLED=y
CONFIG_BT_BLE_ENABLED=y
CONFIG_BT_BLUEDROID_ENABLED=n
CONFIG_BT_NIMBLE_ENABLED=y

# Optional: Persist bonding info
CONFIG_BT_NIMBLE_NVS_PERSIST=y
```

### 3. Build

```bash
cd examples/esp32_ble_node

# For ESP32
cargo +esp build --locked --release --target xtensa-esp32-espidf

# For ESP32-C3 (RISC-V)
cargo +esp build --locked --release --target riscv32imc-esp-espidf

# For ESP32-S3
cargo +esp build --locked --release --target xtensa-esp32s3-espidf
```

### 4. Flash

```bash
espflash flash target/xtensa-esp32-espidf/release/esp32-ble-node
```

## Memory Budget

| Component | Budget |
|-----------|--------|
| Runtime | 128KB |
| Crypto | 64KB |
| Network | 128KB |
| Storage | 128KB |
| App | 64KB |
| **Total** | **512KB** |

## License

[Mozilla Public License 2.0](LICENSE).

## Links

- [Documentation](https://docs.rs/aingle_minimal)
- [Repository](https://github.com/ApiliumCode/aingle)
- [Apilium](https://apilium.com)
