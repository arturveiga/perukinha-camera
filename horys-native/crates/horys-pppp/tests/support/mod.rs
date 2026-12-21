//! Câmera YI falsa para testes do transporte PPPP sem hardware.
//!
//! Um único socket UDP em 127.0.0.1 faz os três papéis que a câmera real
//! divide entre máquinas: servidor de discovery (0x87, 0x80), relay (0x70,
//! 0x74, 0x83, 0x85) e a própria câmera (handshake 0x50/0x51 e dados DRW).
//! Cada pacote do cliente é validado como a nuvem validaria: DID, token e
//! HMAC-SHA1 com a connect key. Um erro de formato no cliente aparece aqui
//! como falha de conexão, em vez de só aparecer com a câmera ligada.

#![allow(dead_code)]

use hmac::{Hmac, Mac};
use sha1::Sha1;
use std::{
    net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
    time::Duration,
};

const TOKEN: [u8; 4] = [0x0a, 0xe1, 0xcb, 0x7e];

#[derive(Clone)]
pub struct FakeCameraConfig {
    pub device_id: String,
    pub connect_key: String,
    /// Pedaços enviados no canal de vídeo logo depois do handshake.
    pub video: Vec<Vec<u8>>,
    pub video_channel: u8,
    /// Troca pares vizinhos de pacotes de vídeo para exercitar a reordenação.
    pub reorder: bool,
    /// Reenvia o primeiro pacote de vídeo para exercitar o descarte de duplicata.
    pub duplicate_first: bool,
    /// Atende à busca LAN (0x30) e abre sessão direta, sem relay.
    pub lan: bool,
    /// Responde à busca LAN com o DID de outra câmera.
    pub lan_wrong_did: bool,
}

impl FakeCameraConfig {
    pub fn new(device_id: &str, connect_key: &str) -> Self {
        Self {
            device_id: device_id.into(),
            connect_key: connect_key.into(),
            video: Vec::new(),
            video_channel: 1,
            reorder: false,
            duplicate_first: false,
            lan: false,
            lan_wrong_did: false,
        }
    }
}

/// O que a câmera falsa viu do cliente, para as asserções do teste.
#[derive(Debug, Default, Clone)]
pub struct FakeCameraLog {
    pub received_types: Vec<u8>,
    pub rejections: Vec<String>,
    pub session_open: bool,
    pub client_writes: Vec<(u8, Vec<u8>)>,
    pub acks: Vec<(u8, u16)>,
    pub closed: bool,
}

pub struct FakeCamera {
    address: SocketAddrV4,
    stop: Arc<AtomicBool>,
    log: Arc<Mutex<FakeCameraLog>>,
    thread: Option<JoinHandle<()>>,
}

impl FakeCamera {
    pub fn start(config: FakeCameraConfig) -> Self {
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind da câmera falsa");
        socket
            .set_read_timeout(Some(Duration::from_millis(20)))
            .unwrap();
        let address = match socket.local_addr().unwrap() {
            SocketAddr::V4(address) => address,
            SocketAddr::V6(_) => unreachable!(),
        };
        let stop = Arc::new(AtomicBool::new(false));
        let log = Arc::new(Mutex::new(FakeCameraLog::default()));
        let thread = {
            let stop = stop.clone();
            let log = log.clone();
            std::thread::spawn(move || {
                let mut camera = Worker {
                    socket,
                    address,
                    config,
                    log,
                    send_sequence: [0; 8],
                };
                while !stop.load(Ordering::Relaxed) {
                    camera.step();
                }
            })
        };
        Self {
            address,
            stop,
            log,
            thread: Some(thread),
        }
    }

    pub fn address(&self) -> SocketAddrV4 {
        self.address
    }

    pub fn log(&self) -> FakeCameraLog {
        self.log.lock().unwrap().clone()
    }

    /// Espera até `predicate` valer ou o prazo acabar; devolve o último log.
    pub fn wait_for(
        &self,
        timeout: Duration,
        predicate: impl Fn(&FakeCameraLog) -> bool,
    ) -> FakeCameraLog {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            let log = self.log();
            if predicate(&log) || std::time::Instant::now() >= deadline {
                return log;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for FakeCamera {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct Worker {
    socket: UdpSocket,
    address: SocketAddrV4,
    config: FakeCameraConfig,
    log: Arc<Mutex<FakeCameraLog>>,
    send_sequence: [u16; 8],
}

impl Worker {
    fn step(&mut self) {
        let mut buffer = [0u8; 2048];
        let Ok((size, SocketAddr::V4(peer))) = self.socket.recv_from(&mut buffer) else {
            return;
        };
        let datagram = &buffer[..size];
        if size < 4 || datagram[0] != 0xf1 {
            self.reject(format!("datagrama sem cabeçalho F1: {datagram:02x?}"));
            return;
        }
        let kind = datagram[1];
        let declared = u16::from_be_bytes([datagram[2], datagram[3]]) as usize;
        let payload = &datagram[4..];
        self.log.lock().unwrap().received_types.push(kind);
        if declared != payload.len() {
            self.reject(format!(
                "0x{kind:02x}: cabeçalho anuncia {declared} bytes, payload tem {}",
                payload.len()
            ));
            return;
        }
        self.handle(peer, kind, payload);
    }

    fn handle(&mut self, peer: SocketAddrV4, kind: u8, payload: &[u8]) {
        match kind {
            // Hello e pedido P2P: o caminho direto não é simulado, então a
            // câmera falsa só deixa o cliente cair no relay.
            0x00 | 0x20 | 0xe1 => {}
            0x30 if self.config.lan => {
                if self.check_did(kind, payload) {
                    let mut punch = [0x5a; 44];
                    punch[..20].copy_from_slice(&payload[..20]);
                    if self.config.lan_wrong_did {
                        punch[11] ^= 1;
                    }
                    self.send(peer, 0x41, &punch);
                }
            }
            0x30 => {}
            // O cliente precisa devolver o punch assinado sem alterar nada.
            0x41 if self.config.lan => {
                if payload.len() != 44 || payload[20..] != [0x5a; 24] {
                    return self.reject("0x41: punch LAN alterado".into());
                }
                self.send(peer, 0x42, &[0; 40]);
            }
            0x43 if self.config.lan => {
                if !std::mem::replace(&mut self.log.lock().unwrap().session_open, true) {
                    self.send(peer, 0xe0, &[]);
                    self.send_video(peer);
                }
            }
            0x87 => {
                if self.check_did(kind, payload) {
                    let mut list = 1u32.to_le_bytes().to_vec();
                    list.extend_from_slice(&self.sockaddr_be());
                    list.extend_from_slice(&[0; 12]);
                    self.send(peer, 0x87, &list);
                }
            }
            0x70 => self.send(peer, 0x71, &[]),
            0x74 => {
                if payload.len() != 84 {
                    return self.reject(format!("0x74 com {} bytes", payload.len()));
                }
                if !self.check_did(kind, payload) {
                    return;
                }
                if !self.login_signature_ok(payload) {
                    return self.reject("0x74: HMAC do login não confere".into());
                }
                let mut route = [0u8; 8];
                route[..4].copy_from_slice(&TOKEN);
                route[4..6].copy_from_slice(&self.address.port().to_be_bytes());
                self.send(peer, 0x75, &route);
            }
            0x80 => {
                if payload.len() != 40 {
                    return self.reject(format!("0x80 com {} bytes", payload.len()));
                }
                if !self.check_did(kind, payload) {
                    return;
                }
                if payload[36..40] != TOKEN {
                    return self.reject("0x80: token da rota não confere".into());
                }
                let mut route = [0u8; 36];
                route[..8].copy_from_slice(&self.sockaddr_be());
                route[16..20].copy_from_slice(&TOKEN);
                self.send(peer, 0x82, &route);
            }
            0x83 => {
                if payload.len() != 28 || payload[..4] != TOKEN {
                    return self.reject("0x83: token ou tamanho inválido".into());
                }
                if !self.did_field_ok(&payload[4..]) {
                    return self.reject("0x83: DID inválido".into());
                }
                self.send(peer, 0x03, &[]);
            }
            0x85 => self.send(peer, 0x84, &[]),
            0xe0 => {
                self.send(peer, 0xe1, &[]);
                // O primeiro alive depois da entrada no relay abre o desafio.
                if !self.log.lock().unwrap().session_open {
                    let mut challenge = [0u8; 56];
                    challenge[..8].copy_from_slice(&self.sockaddr_be());
                    challenge[16] = 2;
                    challenge[20..24].copy_from_slice(&0x6000_0000u32.to_be_bytes());
                    let digest = hmac_sha1(&challenge[..40], &self.config.connect_key);
                    challenge[40..56].copy_from_slice(&digest[..16]);
                    self.send(peer, 0x50, &challenge);
                }
            }
            0x51 => {
                if payload.len() != 40 {
                    return self.reject(format!("0x51 com {} bytes", payload.len()));
                }
                let digest = hmac_sha1(&payload[..24], &self.config.connect_key);
                if payload[24..40] != digest[..16] {
                    return self.reject("0x51: HMAC do R2P não confere".into());
                }
                let mut answer = [0u8; 40];
                answer[..24].copy_from_slice(&payload[..24]);
                let digest = hmac_sha1(&answer[..24], &self.config.connect_key);
                answer[24..40].copy_from_slice(&digest[..16]);
                self.send(peer, 0x51, &answer);
                self.log.lock().unwrap().session_open = true;
                self.send_video(peer);
            }
            0xd0 => {
                if payload.len() < 4 || payload[0] != 0xd1 {
                    return self.reject("0xd0: DRW sem marcador 0xd1".into());
                }
                let channel = payload[1];
                let sequence = u16::from_be_bytes([payload[2], payload[3]]);
                let mut ack = vec![0xd1, channel, 0, 1];
                ack.extend_from_slice(&sequence.to_be_bytes());
                self.send(peer, 0xd1, &ack);
                self.log
                    .lock()
                    .unwrap()
                    .client_writes
                    .push((channel, payload[4..].to_vec()));
            }
            0xd1 => {
                if payload.len() >= 6 && payload[0] == 0xd1 {
                    let count = u16::from_be_bytes([payload[2], payload[3]]) as usize;
                    let mut log = self.log.lock().unwrap();
                    for index in 0..count {
                        let start = 4 + index * 2;
                        if let Some(bytes) = payload.get(start..start + 2) {
                            log.acks
                                .push((payload[1], u16::from_be_bytes([bytes[0], bytes[1]])));
                        }
                    }
                }
            }
            0xf0 => self.log.lock().unwrap().closed = true,
            other => self.reject(format!("tipo inesperado 0x{other:02x}")),
        }
    }

    fn send_video(&mut self, peer: SocketAddrV4) {
        let channel = self.config.video_channel;
        let mut packets: Vec<Vec<u8>> = self
            .config
            .video
            .clone()
            .into_iter()
            .map(|chunk| self.drw(channel, &chunk))
            .collect();
        if self.config.duplicate_first
            && let Some(first) = packets.first().cloned()
        {
            packets.push(first);
        }
        if self.config.reorder {
            for pair in packets.chunks_mut(2) {
                pair.reverse();
            }
            // O primeiro pacote precisa chegar primeiro: o cliente usa a
            // sequência dele como início do canal.
            if packets.len() >= 2 {
                packets.swap(0, 1);
            }
        }
        for packet in packets {
            self.send(peer, 0xd0, &packet);
        }
    }

    fn drw(&mut self, channel: u8, data: &[u8]) -> Vec<u8> {
        let sequence = self.send_sequence[channel as usize];
        self.send_sequence[channel as usize] = sequence.wrapping_add(1);
        let mut payload = vec![0xd1, channel];
        payload.extend_from_slice(&sequence.to_be_bytes());
        payload.extend_from_slice(data);
        payload
    }

    fn send(&self, peer: SocketAddrV4, kind: u8, payload: &[u8]) {
        let mut packet = vec![0xf1, kind];
        packet.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        packet.extend_from_slice(payload);
        let _ = self.socket.send_to(&packet, peer);
    }

    fn reject(&self, reason: String) {
        self.log.lock().unwrap().rejections.push(reason);
    }

    /// sockaddr nativo IPv4 em ordem de rede: família [2, 0], porta, IP.
    fn sockaddr_be(&self) -> [u8; 8] {
        let mut bytes = [2, 0, 0, 0, 0, 0, 0, 0];
        bytes[2..4].copy_from_slice(&self.address.port().to_be_bytes());
        bytes[4..8].copy_from_slice(&self.address.ip().octets());
        bytes
    }

    fn did_parts(&self) -> (String, u32, String) {
        let mut parts = self.config.device_id.split('-');
        let prefix = parts.next().unwrap().to_string();
        let serial = parts.next().unwrap().parse().unwrap();
        let suffix = parts.next().unwrap().to_string();
        (prefix, serial, suffix)
    }

    /// Os 20 primeiros bytes de 0x87, 0x74 e 0x80: prefixo[8], serial BE, sufixo[8].
    fn check_did(&self, kind: u8, payload: &[u8]) -> bool {
        let (prefix, serial, suffix) = self.did_parts();
        let mut expected = [0u8; 20];
        expected[..prefix.len()].copy_from_slice(prefix.as_bytes());
        expected[8..12].copy_from_slice(&serial.to_be_bytes());
        expected[12..12 + suffix.len()].copy_from_slice(suffix.as_bytes());
        if payload.len() < 20 || payload[..20] != expected {
            self.reject(format!("0x{kind:02x}: DID não confere"));
            return false;
        }
        true
    }

    /// 0x83 leva o DID em texto, completado com zeros até 24 bytes.
    fn did_field_ok(&self, field: &[u8]) -> bool {
        let did = self.config.device_id.as_bytes();
        field.len() == 24
            && &field[..did.len()] == did
            && field[did.len()..].iter().all(|byte| *byte == 0)
    }

    fn login_signature_ok(&self, payload: &[u8]) -> bool {
        let (prefix, serial, suffix) = self.did_parts();
        let Ok(nonce) = std::str::from_utf8(&payload[20..52]) else {
            return false;
        };
        let signed = format!("{nonce}:{prefix}-{serial:06}-{suffix}");
        let digest = hmac_sha1(signed.as_bytes(), &self.config.connect_key);
        let hex: String = digest.iter().map(|byte| format!("{byte:02X}")).collect();
        payload[52..84] == hex.as_bytes()[..32]
    }
}

fn hmac_sha1(data: &[u8], key: &str) -> [u8; 20] {
    let mut mac = Hmac::<Sha1>::new_from_slice(key.as_bytes()).unwrap();
    mac.update(data);
    mac.finalize().into_bytes().into()
}
