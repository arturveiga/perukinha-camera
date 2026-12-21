//! Conecta o `RelayTransport` real a uma câmera YI falsa em 127.0.0.1.
//! Cada teste leva ~4 s por causa das rodadas fixas de discovery do cliente.

mod support;

use horys_pppp::{ConnectionMode, Transport, relay::RelayTransport};
use std::time::Duration;
use support::{FakeCamera, FakeCameraConfig};

const DID: &str = "TNPXGAS-000000-XXXXX";
const KEY: &str = "RELAY1:8080";

fn connected(config: FakeCameraConfig) -> (FakeCamera, RelayTransport) {
    let camera = FakeCamera::start(config);
    let mut transport = RelayTransport::with_discovery_servers(KEY, vec![camera.address()]);
    if let Err(error) = transport.connect(DID) {
        panic!("connect falhou: {error}; log: {:?}", camera.log());
    }
    (camera, transport)
}

#[test]
fn receives_video_in_order_despite_reorder_and_duplicate() {
    let chunks: Vec<Vec<u8>> = (0..10u8).map(|i| vec![i; 100 + i as usize]).collect();
    let expected: Vec<u8> = chunks.concat();
    let mut config = FakeCameraConfig::new(DID, KEY);
    config.video = chunks;
    config.reorder = true;
    config.duplicate_first = true;
    let (camera, mut transport) = connected(config);

    let status = transport.check().unwrap();
    assert!(status.connected);
    assert_eq!(status.mode, ConnectionMode::Relay);

    let mut received = Vec::new();
    let mut buffer = [0u8; 256];
    while received.len() < expected.len() {
        let size = transport.read(1, &mut buffer).unwrap();
        received.extend_from_slice(&buffer[..size]);
    }
    assert_eq!(received, expected);
    assert!(camera.log().rejections.is_empty(), "{:?}", camera.log());
}

#[test]
fn client_write_reaches_camera_and_is_acked() {
    let (camera, mut transport) = connected(FakeCameraConfig::new(DID, KEY));
    assert_eq!(transport.write(0, b"IOCTRL").unwrap(), 6);
    let log = camera.wait_for(Duration::from_secs(2), |log| !log.client_writes.is_empty());
    assert_eq!(log.client_writes, vec![(0, b"IOCTRL".to_vec())]);
    assert!(log.session_open);
    assert!(log.rejections.is_empty(), "{log:?}");
}

#[test]
fn camera_acks_are_sent_by_client_for_video() {
    let mut config = FakeCameraConfig::new(DID, KEY);
    config.video = vec![vec![1; 10], vec![2; 10]];
    let (camera, mut transport) = connected(config);
    let mut buffer = [0u8; 20];
    let mut total = 0;
    while total < 20 {
        total += transport.read(1, &mut buffer[total..]).unwrap();
    }
    let log = camera.wait_for(Duration::from_secs(2), |log| log.acks.len() >= 2);
    assert!(log.acks.contains(&(1, 0)) && log.acks.contains(&(1, 1)), "{log:?}");
}

#[test]
fn wrong_connect_key_fails_login() {
    let camera = FakeCamera::start(FakeCameraConfig::new(DID, KEY));
    let mut transport = RelayTransport::with_discovery_servers("ERRADA", vec![camera.address()]);
    let error = transport.connect(DID).unwrap_err().to_string();
    assert!(error.contains("nenhum relay aceitou o login"), "{error}");
    let log = camera.log();
    assert!(
        log.rejections.iter().any(|r| r.contains("HMAC do login")),
        "{log:?}"
    );
    assert!(!log.session_open);
}

fn connected_with_lan(config: FakeCameraConfig) -> (FakeCamera, RelayTransport) {
    let camera = FakeCamera::start(config);
    let mut transport = RelayTransport::with_discovery_servers(KEY, vec![camera.address()])
        .with_lan_targets(vec![camera.address()]);
    if let Err(error) = transport.connect(DID) {
        panic!("connect falhou: {error}; log: {:?}", camera.log());
    }
    (camera, transport)
}

#[test]
fn lan_session_never_contacts_cloud_servers() {
    let mut config = FakeCameraConfig::new(DID, KEY);
    config.lan = true;
    let (camera, mut transport) = connected_with_lan(config);
    assert_eq!(transport.check().unwrap().mode, ConnectionMode::Lan);
    transport.write(0, b"IOCTRL").unwrap();
    let log = camera.wait_for(Duration::from_secs(2), |log| !log.client_writes.is_empty());
    assert_eq!(log.client_writes, vec![(0, b"IOCTRL".to_vec())]);
    assert!(log.rejections.is_empty(), "{log:?}");
    let cloud = [0x00, 0x20, 0x70, 0x74, 0x80, 0x83, 0x85, 0x87];
    assert!(!log.received_types.iter().any(|kind| cloud.contains(kind)), "{log:?}");
}

#[test]
fn falls_back_to_relay_when_lan_is_silent() {
    let (camera, transport) = connected_with_lan(FakeCameraConfig::new(DID, KEY));
    assert_eq!(transport.check().unwrap().mode, ConnectionMode::Relay);
    assert!(camera.log().received_types.contains(&0x30));
}

#[test]
fn ignores_lan_answer_from_another_camera() {
    let mut config = FakeCameraConfig::new(DID, KEY);
    config.lan = true;
    config.lan_wrong_did = true;
    let (_camera, transport) = connected_with_lan(config);
    assert_eq!(transport.check().unwrap().mode, ConnectionMode::Relay);
}

#[test]
fn close_notifies_camera() {
    let (camera, mut transport) = connected(FakeCameraConfig::new(DID, KEY));
    transport.close().unwrap();
    let log = camera.wait_for(Duration::from_secs(2), |log| log.closed);
    assert!(log.closed);
    assert!(!transport.check().unwrap().connected);
}
