// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! ESP-IDF NimBLE driver for AIngle's BLE transport.

use aingle_minimal::{BleConfig, BleDriver, BleFuture, BleNotifications, BlePeer, Error, Result};
use esp32_nimble::{
    utilities::{mutex::Mutex, BleUuid},
    uuid128, BLEAddress, BLEAddressType, BLEAdvertisementData, BLECharacteristic, BLEClient,
    BLEDevice, BLEScan, NimbleProperties,
};
use std::collections::HashMap;
use std::sync::Arc;

const ESP_SERVICE: BleUuid = uuid128!("6e400001-b5a3-f393-e0a9-e50e24dcca9e");
const ESP_TX: BleUuid = uuid128!("6e400002-b5a3-f393-e0a9-e50e24dcca9e");
const ESP_RX: BleUuid = uuid128!("6e400003-b5a3-f393-e0a9-e50e24dcca9e");

#[derive(Default)]
pub struct NimbleDriver {
    notification_tx: Option<BleNotifications>,
    /// ESP32 BLE device singleton reference
    ble_device: Option<&'static BLEDevice>,
    /// NimBLE retains the client's address for GAP callbacks, even when the map grows.
    esp_clients: HashMap<String, Box<BLEClient>>,
    /// Preserve the scanned address type, including random addresses.
    discovered_devices: HashMap<String, BLEAddress>,
    esp_rx: Option<Arc<Mutex<BLECharacteristic>>>,
}

impl BleDriver for NimbleDriver {
    fn init(&mut self, tx: BleNotifications) -> Result<String> {
        let device = BLEDevice::take();
        let address = device
            .get_addr()
            .map_err(|e| Error::network(format!("Failed to read ESP32 address: {e:?}")))?;

        self.notification_tx = Some(tx.clone());

        let service = device.get_server().create_service(ESP_SERVICE);
        let mut service = service.lock();
        let writable = service.create_characteristic(
            ESP_TX,
            NimbleProperties::WRITE | NimbleProperties::WRITE_NO_RSP,
        );
        writable.lock().on_write(move |args| {
            let address = args.desc().address().to_string();
            if tx.try_send((address, args.recv_data().to_vec())).is_err() {
                args.reject();
            }
        });
        self.esp_rx = Some(service.create_characteristic(ESP_RX, NimbleProperties::NOTIFY));
        self.ble_device = Some(device);
        Ok(address.to_string())
    }

    fn advertise(&mut self, config: &BleConfig) -> Result<()> {
        let device = self
            .ble_device
            .ok_or_else(|| Error::network("ESP32 BLE device not initialized".to_string()))?;

        let mut advertising = device.get_advertising().lock();
        // NimBLE expresses advertising intervals in 0.625 ms units.
        let interval = (config.advertising_interval_ms.clamp(20, 10240) * 8 / 5) as u16;
        advertising
            .scan_response(true)
            .min_interval(interval)
            .max_interval((interval + 80).min(16384))
            .set_data(
                BLEAdvertisementData::new()
                    .name(&config.device_name)
                    .add_service_uuid(ESP_SERVICE),
            )
            .map_err(|e| Error::network(format!("Failed to set advertising data: {e:?}")))?;

        // Start advertising
        advertising
            .start()
            .map_err(|e| Error::network(format!("Failed to start ESP32 advertising: {:?}", e)))?;

        log::info!("ESP32 BLE advertising started: {}", config.device_name);
        Ok(())
    }

    fn scan<'a>(&'a mut self, config: &'a BleConfig) -> BleFuture<'a, Vec<BlePeer>> {
        Box::pin(async move {
            let device = self
                .ble_device
                .ok_or_else(|| Error::network("ESP32 BLE device not initialized".to_string()))?;

            let mut found = Vec::new();
            self.discovered_devices.clear();
            let mut scan = BLEScan::new();
            scan.active_scan(!config.passive_scan)
                .interval(config.scan_interval_ms as u16)
                .window(config.scan_window_ms as u16)
                .start(device, 5000, |peer, data| {
                    if data.is_advertising_service(&ESP_SERVICE) {
                        let address = peer.addr().to_string();
                        let name = data.name().map(ToString::to_string);
                        self.discovered_devices.insert(address.clone(), peer.addr());
                        let mut result = BlePeer::new(&address, peer.rssi().into());
                        result.name = name;
                        found.push(result);
                    }
                    None::<()>
                })
                .await
                .map_err(|e| Error::network(format!("ESP32 BLE scan failed: {e:?}")))?;
            Ok(found)
        })
    }

    fn connect<'a>(&'a mut self, address: &'a str) -> BleFuture<'a, ()> {
        Box::pin(async move {
            let device = self
                .ble_device
                .ok_or_else(|| Error::network("ESP32 BLE device not initialized"))?;
            let addr = self
                .discovered_devices
                .get(address)
                .copied()
                .or_else(|| BLEAddress::from_str(address, BLEAddressType::Public))
                .ok_or_else(|| Error::network(format!("Invalid BLE address: {address}")))?;
            let tx = self
                .notification_tx
                .clone()
                .ok_or_else(|| Error::network("BLE notifications not initialized"))?;
            let mut client = Box::new(device.new_client());
            client
                .connect(&addr)
                .await
                .map_err(|e| Error::network(format!("ESP32 BLE connect failed: {:?}", e)))?;

            let source = address.to_owned();
            let subscribe = async {
                let service = client.get_service(ESP_SERVICE).await?;
                service.get_characteristic(ESP_TX).await?;
                service
                    .get_characteristic(ESP_RX)
                    .await?
                    .on_notify(move |data| {
                        if tx.try_send((source.clone(), data.to_vec())).is_err() {
                            log::warn!("Dropped ESP32 notification: receive queue unavailable");
                        }
                    })
                    .subscribe_notify(false)
                    .await
            }
            .await;
            if let Err(e) = subscribe {
                let _ = client.disconnect();
                return Err(Error::network(format!("ESP32 GATT setup failed: {e:?}")));
            }

            self.esp_clients.insert(address.to_string(), client);
            Ok(())
        })
    }

    fn disconnect(&mut self, address: &str) -> Result<()> {
        // Disconnect and remove the ESP32 BLE client
        if let Some(mut client) = self.esp_clients.remove(address) {
            client
                .disconnect()
                .map_err(|e| Error::network(format!("ESP32 BLE disconnect failed: {:?}", e)))?;
        }
        Ok(())
    }

    fn write<'a>(&'a mut self, address: &'a str, payload: &'a [u8]) -> BleFuture<'a, ()> {
        Box::pin(async move {
            let client = self
                .esp_clients
                .get_mut(address)
                .ok_or_else(|| Error::network(format!("ESP32 client not found: {}", address)))?;

            client
                .get_service(ESP_SERVICE)
                .await
                .map_err(|e| Error::network(format!("AIngle service not found: {e:?}")))?
                .get_characteristic(ESP_TX)
                .await
                .map_err(|e| Error::network(format!("TX characteristic not found: {e:?}")))?
                .write_value(payload, false)
                .await
                .map_err(|e| Error::network(format!("ESP32 BLE write failed: {e:?}")))?;
            Ok(())
        })
    }

    fn notify(&mut self, payload: &[u8]) -> Result<usize> {
        let rx = self
            .esp_rx
            .as_ref()
            .ok_or_else(|| Error::network("ESP32 service not initialized"))?;
        let mut rx = rx.lock();
        let subscribers = rx.subscribed_count();
        if subscribers > 0 {
            rx.set_value(payload).notify();
        }
        Ok(subscribers)
    }

    fn stop(&mut self) -> Result<()> {
        if let Some(device) = self.ble_device {
            let advertising = device.get_advertising().lock();
            if advertising.is_advertising() {
                advertising.stop().map_err(|e| {
                    Error::network(format!("Failed to stop ESP32 advertising: {e:?}"))
                })?;
            }
        }
        for client in self.esp_clients.values_mut() {
            client
                .disconnect()
                .map_err(|e| Error::network(format!("ESP32 BLE disconnect failed: {e:?}")))?;
        }
        self.esp_clients.clear();
        Ok(())
    }
}
