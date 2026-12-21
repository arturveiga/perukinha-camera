use crate::{ConnectionMode, SessionStatus, Transport, TransportError, wire::SessionPacket};
use hmac::{Hmac, Mac};
use sha1::Sha1;
use std::{
    collections::{BTreeMap, VecDeque},
    net::{Ipv4Addr, SocketAddr, SocketAddrV4, ToSocketAddrs, UdpSocket},
    time::{Duration, Instant},
};

const DISCOVERY_SERVERS: [SocketAddrV4; 3] = [
    SocketAddrV4::new(Ipv4Addr::new(8, 209, 100, 220), 32100),
    SocketAddrV4::new(Ipv4Addr::new(8, 219, 169, 125), 32100),
    SocketAddrV4::new(Ipv4Addr::new(47, 88, 103, 138), 32100),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RelayRoute {
    pub address: SocketAddrV4,
    pub token: [u8; 4],
    pub coordinator: SocketAddrV4,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelayData {
    pub channel: u8,
    pub sequence: u16,
    pub payload: Vec<u8>,
}

pub struct RelaySession {
    socket: UdpSocket,
    route: RelayRoute,
    send_sequence: [u16; 8],
}

pub struct RelayTransport {
    connect_key: String,
    discovery_servers: Vec<SocketAddrV4>,
    lan: LanSearch,
    mode: ConnectionMode,
    session: Option<RelaySession>,
    channels: [ChannelState; 8],
}

/// Where to look for the camera before falling back to the relay.
enum LanSearch {
    Disabled,
    /// Broadcast address of every active IPv4 interface.
    Interfaces,
    Targets(Vec<SocketAddrV4>),
}

const LAN_PORT: u16 = 32108;
/// Cameras answer within milliseconds; keep the relay fallback quick.
const LAN_SEARCH_TIMEOUT: Duration = Duration::from_millis(1500);

// A live viewer must prefer the newest image over lossless playback of old
// packets. Once a channel has accumulated this much unread data, the session
// is no longer live and is restarted by the caller.
const MAX_LIVE_BACKLOG_BYTES: usize = 2 * 1024 * 1024;

#[derive(Default)]
struct ChannelState {
    initialized: bool,
    next_sequence: u16,
    pending: BTreeMap<u16, Vec<u8>>,
    ready: VecDeque<u8>,
}

pub struct RelayProbe {
    socket: UdpSocket,
}

impl RelayProbe {
    pub fn bind() -> Result<Self, TransportError> {
        let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
        socket.set_read_timeout(Some(Duration::from_millis(100)))?;
        Ok(Self { socket })
    }

    /// Opens the direct session exposed by Yi cameras while they are running
    /// their temporary `CAM_...` access point.  This firmware signs its LAN
    /// advertisement with a device-side key, so the client must reflect that
    /// authenticated 0x41 payload instead of synthesizing a new one.
    pub fn establish_ap_lan(&self, device_id: &str) -> Result<RelaySession, TransportError> {
        let destination = SocketAddrV4::new(Ipv4Addr::new(192, 168, 10, 255), LAN_PORT);
        // The AP has a single camera and callers may not know its real DID.
        self.search_and_open(device_id, &[destination], Duration::from_secs(5), false)
    }

    /// Opens a direct session with a paired camera on the home network, using
    /// no cloud server. Only the camera whose DID matches is accepted.
    pub fn establish_lan(
        &self,
        device_id: &str,
        destinations: &[SocketAddrV4],
    ) -> Result<RelaySession, TransportError> {
        self.search_and_open(device_id, destinations, LAN_SEARCH_TIMEOUT, true)
    }

    fn search_and_open(
        &self,
        device_id: &str,
        destinations: &[SocketAddrV4],
        timeout: Duration,
        match_device: bool,
    ) -> Result<RelaySession, TransportError> {
        let search = lan_search_request(device_id)?;
        self.socket.set_broadcast(true)?;

        let deadline = Instant::now() + timeout;
        let mut next_send = Instant::now();
        let (punch, peer) = loop {
            if Instant::now() >= deadline {
                return Err(TransportError::Other(
                    "câmera não respondeu à busca LAN".into(),
                ));
            }
            if Instant::now() >= next_send {
                let mut sent = false;
                let mut last_error = None;
                // One interface without a route must not hide the others.
                for destination in destinations {
                    match self.socket.send_to(&search, destination) {
                        Ok(_) => sent = true,
                        Err(error) => last_error = Some(error),
                    }
                }
                if !sent {
                    return Err(last_error.map_or_else(
                        || TransportError::Other("nenhuma rede local para buscar".into()),
                        Into::into,
                    ));
                }
                next_send = Instant::now() + Duration::from_millis(400);
            }
            if let Some((packet, sender)) = self.receive()?
                && packet.header.message_type == 0x41
                && packet.payload.len() == 44
                // Both packets start with the 20-byte binary DID.
                && (!match_device || packet.payload[..20] == search[4..24])
            {
                let SocketAddr::V4(peer) = sender else {
                    continue;
                };
                break (packet.payload, peer);
            }
        };

        // Reflect the camera-authenticated punch. Three copies match the
        // retransmission behavior of the vendor SDK.
        for _ in 0..3 {
            self.send_packet(peer, 0x41, &punch)?;
        }
        let ready_deadline = Instant::now() + Duration::from_secs(4);
        loop {
            if Instant::now() >= ready_deadline {
                return Err(TransportError::Other("P2P READY LAN não recebido".into()));
            }
            if let Some((packet, sender)) = self.receive()?
                && sender == SocketAddr::V4(peer)
                && packet.header.message_type == 0x42
                && packet.payload.len() == 40
            {
                for _ in 0..3 {
                    self.send_packet(peer, 0x43, &[])?;
                }
                // The camera begins the DRW keepalive immediately after READY.
                // Acknowledge its first probe before exposing the session so
                // the caller's initial IOCTRL is not discarded during setup.
                let keepalive_deadline = Instant::now() + Duration::from_secs(2);
                while Instant::now() < keepalive_deadline {
                    if let Some((keepalive, sender)) = self.receive()?
                        && sender == SocketAddr::V4(peer)
                        && keepalive.header.message_type == 0xe0
                    {
                        self.send_packet(peer, 0xe1, &[])?;
                        break;
                    }
                }
                return Ok(RelaySession {
                    socket: self.socket.try_clone()?,
                    route: RelayRoute {
                        address: peer,
                        token: [0; 4],
                        coordinator: peer,
                    },
                    send_sequence: [0; 8],
                });
            }
        }
    }

    pub fn discover_relay_servers(
        &self,
        device_id: &str,
        connect_key: &str,
    ) -> Result<Vec<SocketAddrV4>, TransportError> {
        self.discover_relay_servers_with(device_id, connect_key, &DISCOVERY_SERVERS)
    }

    pub fn discover_relay_servers_with(
        &self,
        device_id: &str,
        connect_key: &str,
        discovery_servers: &[SocketAddrV4],
    ) -> Result<Vec<SocketAddrV4>, TransportError> {
        let first_server = discovery_servers.first().copied().ok_or_else(|| {
            TransportError::Other("configuração não contém servidores PPPP".into())
        })?;
        let request = p2p_request(device_id, self.local_endpoint(first_server)?)?;
        for &server in discovery_servers {
            self.send_packet(server, 0x00, &[])?;
        }
        // A biblioteca Android tenta primeiro o caminho direto e aproveita os
        // candidatos 0x40 para abrir o NAT antes de pedir a lista de relay.
        for _ in 0..8 {
            for &server in discovery_servers {
                self.socket.send_to(&request, server)?;
            }
            let round_deadline = Instant::now() + Duration::from_millis(500);
            while Instant::now() < round_deadline {
                if let Some((packet, _sender)) = self.receive()?
                    && packet.header.message_type == 0x40
                    && packet.payload.len() == 40
                {
                    self.send_punch(device_id, connect_key, &packet.payload)?;
                }
            }
        }
        let relay_list_request = relay_server_request(device_id)?;
        // UDP discovery may lose a request or response. Retry for a bounded
        // period so a transient loss does not fail the connection.
        let deadline = Instant::now() + Duration::from_secs(8);
        let mut next_send = Instant::now();
        let mut last_status = None;
        while Instant::now() < deadline {
            if Instant::now() >= next_send {
                for &server in discovery_servers {
                    self.send_packet(server, 0x87, &relay_list_request)?;
                }
                next_send = Instant::now() + Duration::from_millis(400);
            }
            if let Some((packet, _)) = self.receive()?
                && packet.header.message_type == 0x87
                && packet.payload.len() >= 4
            {
                if let Ok(servers) = decode_relay_list(&packet.payload)
                    && !servers.is_empty()
                {
                    return Ok(servers);
                }
                if packet.payload.len() == 4 {
                    last_status = Some(packet.payload[1]);
                }
            }
        }
        if let Some(status) = last_status {
            return Err(TransportError::Other(format!(
                "servidor PPPP recusou a lista relay (status 0x{status:02x})"
            )));
        }
        Err(TransportError::Other(
            "lista dinâmica de servidores relay 0x87 não recebida".into(),
        ))
    }

    pub fn login(
        &self,
        server: SocketAddrV4,
        device_id: &str,
        license: &str,
    ) -> Result<[u8; 8], TransportError> {
        self.send_packet(server, 0x70, &[])?;
        self.wait_for(server, 0x71, Duration::from_secs(2))?;

        let payload = relay_port_request(device_id, license)?;
        self.send_packet(server, 0x74, &payload)?;
        let response = self.wait_for(server, 0x75, Duration::from_secs(2))?;
        response
            .payload
            .try_into()
            .map_err(|_| TransportError::Other("resposta 0x75 não tem 8 bytes".into()))
    }

    pub fn allocate(
        &self,
        device_id: &str,
        login_server: SocketAddrV4,
        login_route: [u8; 8],
    ) -> Result<RelayRoute, TransportError> {
        self.allocate_with(device_id, login_server, login_route, &DISCOVERY_SERVERS)
    }

    pub fn allocate_with(
        &self,
        device_id: &str,
        login_server: SocketAddrV4,
        login_route: [u8; 8],
        discovery_servers: &[SocketAddrV4],
    ) -> Result<RelayRoute, TransportError> {
        let payload = relay_allocation_request(device_id, login_server, login_route)?;

        let deadline = Instant::now() + Duration::from_secs(3);
        let mut next_send = Instant::now();
        while Instant::now() < deadline {
            if Instant::now() >= next_send {
                for &server in discovery_servers {
                    self.send_packet(server, 0x80, &payload)?;
                }
                next_send = Instant::now() + Duration::from_millis(250);
            }
            if let Some((packet, sender)) = self.receive()? {
                eprintln!(
                    "allocate RX 0x{:02x} {} bytes de {sender}, status={:02x?}",
                    packet.header.message_type,
                    packet.payload.len(),
                    if packet.header.message_type == 0x81 {
                        packet.payload.as_slice()
                    } else {
                        &[]
                    }
                );
                if packet.header.message_type == 0x82 && packet.payload.len() == 36 {
                    return Ok(RelayRoute {
                        address: decode_native_sockaddr(&packet.payload[..16])?,
                        token: packet.payload[16..20].try_into().unwrap(),
                        coordinator: match sender {
                            SocketAddr::V4(address) => address,
                            SocketAddr::V6(_) => continue,
                        },
                    });
                }
            }
        }
        Err(TransportError::Other("rota relay 0x82 não recebida".into()))
    }

    pub fn enter(&self, route: RelayRoute, device_id: &str) -> Result<(), TransportError> {
        let payload = relay_connect_request(route.token, device_id)?;
        self.send_packet(route.address, 0x83, &payload)?;
        self.wait_for(route.address, 0x03, Duration::from_secs(2))?;
        self.send_packet(route.coordinator, 0x85, &payload)?;
        self.wait_for(route.address, 0x84, Duration::from_secs(2))?;
        Ok(())
    }

    pub fn establish(
        &self,
        route: RelayRoute,
        device_id: &str,
        connect_key: &str,
    ) -> Result<RelaySession, TransportError> {
        self.enter(route, device_id)?;
        self.send_packet(route.address, 0xe0, &[0xa2, 0x04, 0x01, 0x00])?;

        let deadline = Instant::now() + Duration::from_secs(4);
        let mut sent_start = false;
        while Instant::now() < deadline {
            if let Some((packet, sender)) = self.receive()? {
                if sender != SocketAddr::V4(route.address) {
                    continue;
                }
                match packet.header.message_type {
                    0xe0 => self.send_packet(route.address, 0xe1, &[])?,
                    0x50 if packet.payload.len() == 56 => {
                        verify_hmac_prefix(
                            &packet.payload[..40],
                            connect_key,
                            &packet.payload[40..],
                        )?;
                        let response = r2p_start_request(&packet.payload[..16], connect_key)?;
                        self.send_packet(route.address, 0x51, &response)?;
                        sent_start = true;
                    }
                    0x51 if sent_start && packet.payload.len() == 40 => {
                        verify_hmac_prefix(
                            &packet.payload[..24],
                            connect_key,
                            &packet.payload[24..],
                        )?;
                        return Ok(RelaySession {
                            socket: self.socket.try_clone()?,
                            route,
                            send_sequence: [0; 8],
                        });
                    }
                    _ => {}
                }
            }
        }
        Err(TransportError::Other(
            "handshake de sessão 0x50/0x51 não concluído".into(),
        ))
    }

    fn send_packet(
        &self,
        destination: SocketAddrV4,
        message_type: u8,
        payload: &[u8],
    ) -> Result<(), TransportError> {
        let size = u16::try_from(payload.len())
            .map_err(|_| TransportError::Other("payload PPPP grande demais".into()))?;
        let mut packet = Vec::with_capacity(4 + payload.len());
        packet.extend_from_slice(&[0xf1, message_type]);
        packet.extend_from_slice(&size.to_be_bytes());
        packet.extend_from_slice(payload);
        self.socket.send_to(&packet, destination)?;
        Ok(())
    }

    fn local_endpoint(
        &self,
        discovery_server: SocketAddrV4,
    ) -> Result<SocketAddrV4, TransportError> {
        let route_probe = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
        route_probe.connect(discovery_server)?;
        let local_ip = match route_probe.local_addr()? {
            SocketAddr::V4(address) => *address.ip(),
            SocketAddr::V6(_) => {
                return Err(TransportError::Other("rota local não é IPv4".into()));
            }
        };
        let port = self.socket.local_addr()?.port();
        Ok(SocketAddrV4::new(local_ip, port))
    }

    fn send_punch(
        &self,
        device_id: &str,
        connect_key: &str,
        candidate: &[u8],
    ) -> Result<(), TransportError> {
        let destination = decode_native_sockaddr(&candidate[..16])?;
        let payload = punch_request(device_id, connect_key)?;
        self.send_packet(destination, 0x41, &payload)
    }

    fn wait_for(
        &self,
        source: SocketAddrV4,
        message_type: u8,
        timeout: Duration,
    ) -> Result<OwnedPacket, TransportError> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if let Some((packet, sender)) = self.receive()?
                && sender == SocketAddr::V4(source)
                && packet.header.message_type == message_type
            {
                return Ok(packet);
            }
        }
        Err(TransportError::Other(format!(
            "timeout aguardando 0x{message_type:02x} de {source}"
        )))
    }

    fn receive(&self) -> Result<Option<(OwnedPacket, SocketAddr)>, TransportError> {
        let mut buffer = [0u8; 2048];
        match self.socket.recv_from(&mut buffer) {
            Ok((size, sender)) => {
                let packet = SessionPacket::decode(&buffer[..size])?;
                Ok(Some((
                    OwnedPacket {
                        header: packet.header,
                        payload: packet.payload.to_vec(),
                    },
                    sender,
                )))
            }
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                Ok(None)
            }
            Err(error) => Err(error.into()),
        }
    }
}

impl RelaySession {
    pub fn write(&mut self, channel: u8, data: &[u8]) -> Result<usize, TransportError> {
        let index = channel as usize;
        if index >= self.send_sequence.len() {
            return Err(TransportError::Other("canal DRW fora do intervalo".into()));
        }
        let sequence = self.send_sequence[index];
        self.send_sequence[index] = sequence.wrapping_add(1);
        let mut payload = Vec::with_capacity(4 + data.len());
        payload.extend_from_slice(&[0xd1, channel]);
        payload.extend_from_slice(&sequence.to_be_bytes());
        payload.extend_from_slice(data);
        send_packet(&self.socket, self.route.address, 0xd0, &payload)?;
        Ok(data.len())
    }

    pub fn receive(&self, timeout: Duration) -> Result<Option<RelayData>, TransportError> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            let Some((packet, sender)) = receive_packet(&self.socket)? else {
                continue;
            };
            if sender != SocketAddr::V4(self.route.address) {
                continue;
            }
            match packet.header.message_type {
                0xe0 => send_packet(&self.socket, self.route.address, 0xe1, &[])?,
                0xd0 if packet.payload.len() >= 4 && packet.payload[0] == 0xd1 => {
                    let channel = packet.payload[1];
                    let sequence = u16::from_be_bytes(packet.payload[2..4].try_into().unwrap());
                    self.send_ack(channel, sequence)?;
                    return Ok(Some(RelayData {
                        channel,
                        sequence,
                        payload: packet.payload[4..].to_vec(),
                    }));
                }
                0xd1 | 0xe1 => {}
                other => eprintln!(
                    "PPPP LAN/relay RX 0x{other:02x} ({} bytes): {:02x?}",
                    packet.payload.len(),
                    packet.payload
                ),
            }
        }
        Ok(None)
    }

    pub fn close(&self) -> Result<(), TransportError> {
        send_packet(&self.socket, self.route.address, 0xf0, &[])
    }

    fn send_ack(&self, channel: u8, sequence: u16) -> Result<(), TransportError> {
        let mut payload = Vec::with_capacity(6);
        payload.extend_from_slice(&[0xd1, channel, 0, 1]);
        payload.extend_from_slice(&sequence.to_be_bytes());
        send_packet(&self.socket, self.route.address, 0xd1, &payload)
    }
}

impl RelayTransport {
    pub fn new(connect_key: impl Into<String>) -> Self {
        Self {
            connect_key: connect_key.into(),
            discovery_servers: DISCOVERY_SERVERS.to_vec(),
            lan: LanSearch::Disabled,
            mode: ConnectionMode::Unknown,
            session: None,
            channels: std::array::from_fn(|_| ChannelState::default()),
        }
    }

    pub fn with_server_string(
        connect_key: impl Into<String>,
        server_string: &str,
    ) -> Result<Self, TransportError> {
        Ok(Self {
            connect_key: connect_key.into(),
            discovery_servers: decode_server_string(server_string)?,
            lan: LanSearch::Disabled,
            mode: ConnectionMode::Unknown,
            session: None,
            channels: std::array::from_fn(|_| ChannelState::default()),
        })
    }

    /// Uses explicit discovery servers instead of an encoded `InitString`.
    /// Lets tests point the transport at a local fake camera.
    pub fn with_discovery_servers(
        connect_key: impl Into<String>,
        discovery_servers: Vec<SocketAddrV4>,
    ) -> Self {
        Self {
            connect_key: connect_key.into(),
            discovery_servers,
            lan: LanSearch::Disabled,
            mode: ConnectionMode::Unknown,
            session: None,
            channels: std::array::from_fn(|_| ChannelState::default()),
        }
    }

    /// Tries the local network before the relay on every `connect`.
    pub fn with_lan_discovery(mut self) -> Self {
        self.lan = LanSearch::Interfaces;
        self
    }

    /// Like `with_lan_discovery`, but searches only the given addresses.
    pub fn with_lan_targets(mut self, targets: Vec<SocketAddrV4>) -> Self {
        self.lan = LanSearch::Targets(targets);
        self
    }

    fn connect_lan(&self, device_id: &str) -> Result<Option<RelaySession>, TransportError> {
        let targets = match &self.lan {
            LanSearch::Disabled => return Ok(None),
            LanSearch::Interfaces => lan_broadcast_targets()?,
            LanSearch::Targets(targets) => targets.clone(),
        };
        RelayProbe::bind()?
            .establish_lan(device_id, &targets)
            .map(Some)
    }

    pub fn read_any(&mut self, output: &mut [u8]) -> Result<(u8, usize), TransportError> {
        self.poll_any(output, Duration::from_secs(30))?
            .ok_or_else(|| TransportError::Other("timeout lendo sessão relay".into()))
    }

    /// Bounded polling lets the caller service motor stop deadlines even when
    /// the video connection stops delivering packets.
    pub fn poll_any(
        &mut self,
        output: &mut [u8],
        timeout: Duration,
    ) -> Result<Option<(u8, usize)>, TransportError> {
        if output.is_empty() {
            return Ok(Some((0, 0)));
        }
        let deadline = Instant::now() + timeout;
        if let Some(session) = self.session.as_ref() {
            session
                .socket
                .set_read_timeout(Some(Duration::from_millis(20)))?;
        }
        loop {
            if let Some(result) = self.pop_any_ready(output) {
                return Ok(Some(result));
            }
            if Instant::now() >= deadline {
                return Ok(None);
            }
            let Some(data) = self
                .session
                .as_ref()
                .ok_or(TransportError::Closed)?
                .receive(deadline.saturating_duration_since(Instant::now()))?
            else {
                if Instant::now() >= deadline {
                    return Ok(None);
                }
                continue;
            };
            self.ingest(data);
            if self.channels.iter().any(|channel| {
                channel.ready.len() + channel.pending.values().map(Vec::len).sum::<usize>()
                    > MAX_LIVE_BACKLOG_BYTES
            }) {
                return Err(TransportError::Other(
                    "backlog do stream excedeu 2 MiB; reiniciando para recuperar tempo real".into(),
                ));
            }
        }
    }

    fn pop_any_ready(&mut self, output: &mut [u8]) -> Option<(u8, usize)> {
        let (index, state) = self
            .channels
            .iter_mut()
            .enumerate()
            .find(|(_, state)| !state.ready.is_empty())?;
        let size = output.len().min(state.ready.len());
        for slot in &mut output[..size] {
            *slot = state.ready.pop_front().unwrap();
        }
        Some((index as u8, size))
    }

    fn ingest(&mut self, data: RelayData) {
        let index = data.channel as usize;
        let Some(state) = self.channels.get_mut(index) else {
            return;
        };
        if !state.initialized {
            state.next_sequence = data.sequence;
            state.initialized = true;
        }
        if data.sequence.wrapping_sub(state.next_sequence) < 0x8000 {
            state.pending.entry(data.sequence).or_insert(data.payload);
        }
        while let Some(payload) = state.pending.remove(&state.next_sequence) {
            state.ready.extend(payload);
            state.next_sequence = state.next_sequence.wrapping_add(1);
        }
    }

    fn receive_until_ready(&mut self, channel: u8) -> Result<(), TransportError> {
        let index = channel as usize;
        if index >= self.channels.len() {
            return Err(TransportError::Other("canal DRW fora do intervalo".into()));
        }
        let deadline = Instant::now() + Duration::from_secs(30);
        while self.channels[index].ready.is_empty() {
            let Some(data) = self
                .session
                .as_ref()
                .ok_or(TransportError::Closed)?
                .receive(Duration::from_secs(1))?
            else {
                if Instant::now() >= deadline {
                    return Err(TransportError::Other("timeout lendo sessão relay".into()));
                }
                continue;
            };
            self.ingest(data);
        }
        Ok(())
    }
}

/// Broadcast address of every active, non-loopback IPv4 interface.
fn lan_broadcast_targets() -> Result<Vec<SocketAddrV4>, TransportError> {
    let mut targets: Vec<_> = if_addrs::get_if_addrs()?
        .into_iter()
        .filter_map(|interface| match interface.addr {
            if_addrs::IfAddr::V4(address) => broadcast_address(address.ip, address.netmask),
            if_addrs::IfAddr::V6(_) => None,
        })
        .map(|address| SocketAddrV4::new(address, LAN_PORT))
        .collect();
    targets.sort_unstable();
    targets.dedup();
    Ok(targets)
}

/// Only private networks: the search must never leave the home.
fn broadcast_address(ip: Ipv4Addr, netmask: Ipv4Addr) -> Option<Ipv4Addr> {
    let mask = u32::from(netmask);
    (ip.is_private() && mask.leading_ones() < 31).then(|| Ipv4Addr::from(u32::from(ip) | !mask))
}

impl Transport for RelayTransport {
    fn connect(&mut self, device_id: &str) -> Result<(), TransportError> {
        if self.session.is_some() {
            return Err(TransportError::Other("transporte já conectado".into()));
        }
        match self.connect_lan(device_id) {
            Ok(Some(session)) => {
                self.session = Some(session);
                self.mode = ConnectionMode::Lan;
                self.channels = std::array::from_fn(|_| ChannelState::default());
                return Ok(());
            }
            Ok(None) => {}
            Err(error) => eprintln!("LAN indisponível, usando relay: {error}"),
        }
        // Fresh socket: late LAN packets must not reach the relay handshake.
        let probe = RelayProbe::bind()?;
        let servers = probe.discover_relay_servers_with(
            device_id,
            &self.connect_key,
            &self.discovery_servers,
        )?;
        let (login_server, login_route) = servers
            .into_iter()
            .find_map(|server| {
                probe
                    .login(server, device_id, &self.connect_key)
                    .ok()
                    .map(|route| (server, route))
            })
            .ok_or_else(|| TransportError::Other("nenhum relay aceitou o login".into()))?;
        let route = probe.allocate_with(
            device_id,
            login_server,
            login_route,
            &self.discovery_servers,
        )?;
        self.session = Some(probe.establish(route, device_id, &self.connect_key)?);
        self.mode = ConnectionMode::Relay;
        self.channels = std::array::from_fn(|_| ChannelState::default());
        Ok(())
    }

    fn check(&self) -> Result<SessionStatus, TransportError> {
        Ok(SessionStatus {
            connected: self.session.is_some(),
            mode: if self.session.is_some() {
                self.mode
            } else {
                ConnectionMode::Unknown
            },
        })
    }

    fn read(&mut self, channel: u8, output: &mut [u8]) -> Result<usize, TransportError> {
        if output.is_empty() {
            return Ok(0);
        }
        self.receive_until_ready(channel)?;
        let ready = &mut self.channels[channel as usize].ready;
        let size = output.len().min(ready.len());
        for slot in &mut output[..size] {
            *slot = ready.pop_front().unwrap();
        }
        Ok(size)
    }

    fn write(&mut self, channel: u8, input: &[u8]) -> Result<usize, TransportError> {
        self.session
            .as_mut()
            .ok_or(TransportError::Closed)?
            .write(channel, input)
    }

    fn close(&mut self) -> Result<(), TransportError> {
        if let Some(session) = self.session.take() {
            session.close()?;
        }
        Ok(())
    }
}

fn send_packet(
    socket: &UdpSocket,
    destination: SocketAddrV4,
    message_type: u8,
    payload: &[u8],
) -> Result<(), TransportError> {
    let size = u16::try_from(payload.len())
        .map_err(|_| TransportError::Other("payload PPPP grande demais".into()))?;
    let mut packet = Vec::with_capacity(4 + payload.len());
    packet.extend_from_slice(&[0xf1, message_type]);
    packet.extend_from_slice(&size.to_be_bytes());
    packet.extend_from_slice(payload);
    socket.send_to(&packet, destination)?;
    Ok(())
}

fn receive_packet(socket: &UdpSocket) -> Result<Option<(OwnedPacket, SocketAddr)>, TransportError> {
    let mut buffer = [0u8; 2048];
    match socket.recv_from(&mut buffer) {
        Ok((size, sender)) => {
            let packet = SessionPacket::decode(&buffer[..size])?;
            Ok(Some((
                OwnedPacket {
                    header: packet.header,
                    payload: packet.payload.to_vec(),
                },
                sender,
            )))
        }
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
            ) =>
        {
            Ok(None)
        }
        Err(error) => Err(error.into()),
    }
}

#[derive(Debug)]
struct OwnedPacket {
    header: crate::wire::SessionHeader,
    payload: Vec<u8>,
}

fn p2p_request(device_id: &str, local_endpoint: SocketAddrV4) -> Result<Vec<u8>, TransportError> {
    let mut packet = vec![0xf1, 0x20, 0, 36];
    let (prefix, serial, suffix) = parse_device_id(device_id)?;
    let mut did = [0u8; 20];
    copy_bounded(&mut did[0..8], prefix.as_bytes(), 7);
    did[8..12].copy_from_slice(&serial.to_be_bytes());
    copy_bounded(&mut did[12..20], suffix.as_bytes(), 7);
    packet.extend_from_slice(&did);
    packet.extend_from_slice(&[0, 2]);
    packet.extend_from_slice(&local_endpoint.port().to_be_bytes());
    let mut ip = local_endpoint.ip().octets();
    ip.reverse();
    packet.extend_from_slice(&ip);
    packet.extend_from_slice(&[0; 8]);
    Ok(packet)
}

fn lan_search_request(device_id: &str) -> Result<Vec<u8>, TransportError> {
    let (prefix, serial, suffix) = parse_device_id(device_id)?;
    let mut packet = vec![0xf1, 0x30, 0, 24];
    let mut payload = [0u8; 24];
    copy_bounded(&mut payload[0..8], prefix.as_bytes(), 7);
    payload[8..12].copy_from_slice(&serial.to_be_bytes());
    copy_bounded(&mut payload[12..20], suffix.as_bytes(), 7);
    payload[20..24].copy_from_slice(&[0xa2, 0x04, 0x01, 0]);
    packet.extend_from_slice(&payload);
    Ok(packet)
}

fn device_field(device_id: &str) -> Result<Vec<u8>, TransportError> {
    let bytes = device_id.as_bytes();
    if bytes.len() > 24 {
        return Err(TransportError::Other("DID excede 24 bytes".into()));
    }
    let mut field = vec![0u8; 24];
    field[..bytes.len()].copy_from_slice(bytes);
    Ok(field)
}

fn relay_connect_request(token: [u8; 4], device_id: &str) -> Result<Vec<u8>, TransportError> {
    let mut payload = Vec::with_capacity(28);
    payload.extend_from_slice(&token);
    payload.extend_from_slice(&device_field(device_id)?);
    Ok(payload)
}

fn r2p_start_request(address: &[u8], connect_key: &str) -> Result<[u8; 40], TransportError> {
    if address.len() < 16 {
        return Err(TransportError::Other("endereço R2P curto".into()));
    }
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as u32;
    let mut payload = [0u8; 40];
    payload[..16].copy_from_slice(&address[..16]);
    payload[16] = 2;
    payload[20..24].copy_from_slice(&seconds.to_be_bytes());
    let digest = hmac_sha1(&payload[..24], connect_key)?;
    payload[24..40].copy_from_slice(&digest[..16]);
    Ok(payload)
}

fn verify_hmac_prefix(
    data: &[u8],
    connect_key: &str,
    expected: &[u8],
) -> Result<(), TransportError> {
    let digest = hmac_sha1(data, connect_key)?;
    let length = expected.len().min(digest.len());
    if length < 15 || digest[..length] != expected[..length] {
        return Err(TransportError::Other(
            "HMAC do handshake R2P inválido".into(),
        ));
    }
    Ok(())
}

fn hmac_sha1(data: &[u8], key: &str) -> Result<[u8; 20], TransportError> {
    let mut mac = Hmac::<Sha1>::new_from_slice(key.as_bytes())
        .map_err(|_| TransportError::Other("chave HMAC inválida".into()))?;
    mac.update(data);
    Ok(mac.finalize().into_bytes().into())
}

fn relay_server_request(device_id: &str) -> Result<[u8; 20], TransportError> {
    let (prefix, serial, suffix) = parse_device_id(device_id)?;
    let mut payload = [0u8; 20];
    copy_bounded(&mut payload[0..8], prefix.as_bytes(), 7);
    payload[8..12].copy_from_slice(&serial.to_be_bytes());
    copy_bounded(&mut payload[12..20], suffix.as_bytes(), 7);
    Ok(payload)
}

fn relay_port_request(device_id: &str, connect_key: &str) -> Result<[u8; 84], TransportError> {
    let (prefix, serial, suffix) = parse_device_id(device_id)?;
    let nonce = make_nonce();
    let signed = format!("{nonce}:{prefix}-{serial:06}-{suffix}");
    let mut mac = Hmac::<Sha1>::new_from_slice(connect_key.as_bytes())
        .map_err(|_| TransportError::Other("chave HMAC inválida".into()))?;
    mac.update(signed.as_bytes());
    let digest = mac.finalize().into_bytes();
    let mut digest_hex = [0u8; 40];
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for (index, byte) in digest.iter().enumerate() {
        digest_hex[index * 2] = HEX[(byte >> 4) as usize];
        digest_hex[index * 2 + 1] = HEX[(byte & 0x0f) as usize];
    }

    let mut payload = [0u8; 84];
    copy_bounded(&mut payload[0..8], prefix.as_bytes(), 7);
    payload[8..12].copy_from_slice(&serial.to_be_bytes());
    copy_bounded(&mut payload[12..20], suffix.as_bytes(), 7);
    payload[20..52].copy_from_slice(nonce.as_bytes());
    payload[52..84].copy_from_slice(&digest_hex[..32]);
    Ok(payload)
}

fn relay_allocation_request(
    device_id: &str,
    login_server: SocketAddrV4,
    login_route: [u8; 8],
) -> Result<[u8; 40], TransportError> {
    let (prefix, serial, suffix) = parse_device_id(device_id)?;
    let mut payload = [0u8; 40];
    copy_bounded(&mut payload[0..8], prefix.as_bytes(), 7);
    payload[8..12].copy_from_slice(&serial.to_be_bytes());
    copy_bounded(&mut payload[12..20], suffix.as_bytes(), 7);
    // The 0x75 reply is token[4] + assigned-port[2] + padding[2]. The 0x80
    // request expands it to the relay's native endpoint (16 bytes) + token.
    payload[20..22].copy_from_slice(&[0, 2]);
    payload[22..24].copy_from_slice(&[login_route[5], login_route[4]]);
    let mut ip = login_server.ip().octets();
    ip.reverse();
    payload[24..28].copy_from_slice(&ip);
    payload[36..40].copy_from_slice(&login_route[..4]);
    Ok(payload)
}

fn punch_request(device_id: &str, connect_key: &str) -> Result<[u8; 44], TransportError> {
    let (prefix, serial, suffix) = parse_device_id(device_id)?;
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as u32;
    let mut payload = [0u8; 44];
    copy_bounded(&mut payload[0..8], prefix.as_bytes(), 7);
    payload[8..12].copy_from_slice(&serial.to_be_bytes());
    copy_bounded(&mut payload[12..20], suffix.as_bytes(), 7);
    // Three protocol capability/version bytes read by the ARM64 client from
    // its global configuration. These are stable in the captured 5.1.8 SDK.
    payload[20..24].copy_from_slice(&[0xa2, 0x04, 0x01, 0x00]);
    payload[24..28].copy_from_slice(&seconds.to_be_bytes());
    let mut mac = Hmac::<Sha1>::new_from_slice(connect_key.as_bytes())
        .map_err(|_| TransportError::Other("chave HMAC inválida".into()))?;
    mac.update(&payload[..28]);
    payload[28..44].copy_from_slice(&mac.finalize().into_bytes()[..16]);
    Ok(payload)
}

/// Decodes the per-device `InitString` accepted by the Android PPPP SDK.
///
/// The SDK turns pairs in the `A..P` alphabet into bytes, then applies a
/// rolling XOR and a fixed 54-byte table. The plaintext is a comma-separated
/// list of bootstrap hosts. This is a direct port of `PPPP_DecodeString` and
/// `PPPP__Decode_ServerString` from the ARM64 library used as our test oracle.
pub fn decode_server_string(server_string: &str) -> Result<Vec<SocketAddrV4>, TransportError> {
    const KEY: [u8; 54] = [
        0xc1, 0x6b, 0x8b, 0x95, 0x97, 0x6d, 0xa3, 0x47, 0xe3, 0x71, 0xe9, 0x67, 0x7f, 0x11, 0x53,
        0x4f, 0x61, 0x65, 0xad, 0xb3, 0x89, 0x2b, 0x2f, 0x35, 0xe5, 0xa7, 0x0d, 0xef, 0xf1, 0x05,
        0x07, 0x83, 0xfb, 0x9d, 0x3b, 0xc5, 0xc7, 0x13, 0x17, 0x1d, 0x1f, 0x25, 0x29, 0xd3, 0xdf,
        0x49, 0x59, 0x43, 0x3d, 0xb5, 0xbf, 0x02, 0x03, 0x0b,
    ];

    let encoded = server_string.as_bytes();
    if encoded.is_empty() || !encoded.len().is_multiple_of(2) {
        return Err(TransportError::Other(
            "InitString PPPP vazio ou com tamanho ímpar".into(),
        ));
    }

    let mut decoded = Vec::with_capacity(encoded.len() / 2);
    let mut rolling_xor = 0u8;
    for (index, pair) in encoded.chunks_exact(2).enumerate() {
        if !pair.iter().all(|byte| (b'A'..=b'P').contains(byte)) {
            return Err(TransportError::Other(
                "InitString PPPP contém caractere fora de A..P".into(),
            ));
        }
        let packed = (pair[0] - b'A') << 4 | (pair[1] - b'A');
        let byte = packed ^ KEY[index % KEY.len()] ^ rolling_xor ^ 0x39;
        decoded.push(byte);
        rolling_xor ^= byte;
    }

    let plaintext = std::str::from_utf8(&decoded)
        .map_err(|_| TransportError::Other("InitString PPPP decodificou texto inválido".into()))?
        .trim_end_matches('\0');
    let mut servers = Vec::new();
    for host in plaintext.split(',').filter(|host| !host.is_empty()) {
        let addresses: Vec<SocketAddrV4> = if let Ok(ip) = host.parse::<Ipv4Addr>() {
            vec![SocketAddrV4::new(ip, 32100)]
        } else {
            (host, 32100)
                .to_socket_addrs()?
                .filter_map(|address| match address {
                    SocketAddr::V4(address) => Some(address),
                    SocketAddr::V6(_) => None,
                })
                .collect()
        };
        for address in addresses {
            if !servers.contains(&address) {
                servers.push(address);
            }
        }
    }
    if servers.is_empty() {
        return Err(TransportError::Other(
            "InitString PPPP não contém servidores IPv4".into(),
        ));
    }
    Ok(servers)
}

fn parse_device_id(device_id: &str) -> Result<(&str, u32, &str), TransportError> {
    let mut parts = device_id.split('-');
    let prefix = parts.next().unwrap_or_default();
    let serial = parts
        .next()
        .ok_or_else(|| TransportError::Other("DID sem número serial".into()))?
        .parse::<u32>()
        .map_err(|_| TransportError::Other("serial do DID inválido".into()))?;
    let suffix = parts
        .next()
        .ok_or_else(|| TransportError::Other("DID sem sufixo".into()))?;
    if parts.next().is_some() || prefix.len() > 7 || suffix.len() > 7 {
        return Err(TransportError::Other("formato de DID não suportado".into()));
    }
    Ok((prefix, serial, suffix))
}

fn make_nonce() -> String {
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let mut nonce = format!("{millis}:");
    let mut state = millis ^ ((std::process::id() as u64) << 32);
    const ALPHABET: &[u8; 62] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    while nonce.len() < 32 {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        nonce.push(ALPHABET[(state % 62) as usize] as char);
    }
    nonce.truncate(32);
    nonce
}

fn copy_bounded(destination: &mut [u8], source: &[u8], max: usize) {
    let length = source.len().min(max).min(destination.len());
    destination[..length].copy_from_slice(&source[..length]);
}

fn decode_relay_list(payload: &[u8]) -> Result<Vec<SocketAddrV4>, TransportError> {
    let count = u32::from_le_bytes(payload[..4].try_into().unwrap()) as usize;
    if payload.len() != 4 + count * 20 {
        return Err(TransportError::Other(format!(
            "lista 0x87 com tamanho inválido: count={count}, bytes={}",
            payload.len()
        )));
    }
    (0..count)
        .map(|index| decode_native_sockaddr(&payload[4 + index * 20..12 + index * 20]))
        .collect()
}

fn decode_native_sockaddr(bytes: &[u8]) -> Result<SocketAddrV4, TransportError> {
    if bytes.len() < 8 {
        return Err(TransportError::Other("sockaddr IPv4 inválido".into()));
    }
    match bytes[0..2] {
        [2, 0] => Ok(SocketAddrV4::new(
            Ipv4Addr::new(bytes[4], bytes[5], bytes[6], bytes[7]),
            u16::from_be_bytes([bytes[2], bytes[3]]),
        )),
        [0, 2] => Ok(SocketAddrV4::new(
            Ipv4Addr::new(bytes[7], bytes[6], bytes[5], bytes[4]),
            u16::from_le_bytes([bytes[2], bytes[3]]),
        )),
        _ => Err(TransportError::Other("família sockaddr não é IPv4".into())),
    }
}

impl From<std::io::Error> for TransportError {
    fn from(value: std::io::Error) -> Self {
        Self::Other(value.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_arm64_server_string_vector() {
        let servers =
            decode_server_string("MJENJPKPJOEKLAHIOJFFPLFLHEDEEOHOGJEDLKJEIABDCGBCPDIDAF").unwrap();
        assert_eq!(
            servers,
            [
                "1.2.3.4:32100".parse().unwrap(),
                "5.6.7.8:32100".parse().unwrap(),
                "9.10.11.12:32100".parse().unwrap(),
            ]
        );
    }

    #[test]
    fn rejects_malformed_server_strings() {
        assert!(decode_server_string("").is_err());
        assert!(decode_server_string("ABC").is_err());
        assert!(decode_server_string("ZZ").is_err());
    }

    #[test]
    fn decodes_observed_relay_list_and_route() {
        let payload = hex::decode("03000000020001bb9820eb16000000000000000000000000020001bb6b9675b7000000000000000000000000020001bb9820eb16000000000000000001000000").unwrap();
        let servers = decode_relay_list(&payload).unwrap();
        assert_eq!(servers[0], "152.32.235.22:443".parse().unwrap());
        assert_eq!(servers.len(), 3);
        assert_eq!(
            decode_native_sockaddr(&hex::decode("0002a15e16eb2098").unwrap()).unwrap(),
            "152.32.235.22:24225".parse().unwrap()
        );
    }

    #[test]
    fn builds_captured_r2p_start_layout() {
        let address = hex::decode("020045842dbe79300000000000000000").unwrap();
        let payload = r2p_start_request(&address, "RELAY1").unwrap();
        assert_eq!(&payload[..16], address);
        assert_eq!(payload[16], 2);
        assert_eq!(&payload[17..20], &[0; 3]);
        assert_ne!(&payload[20..24], &[0; 4]);
        verify_hmac_prefix(&payload[..24], "RELAY1", &payload[24..]).unwrap();
    }

    #[test]
    fn builds_relay_port_request_like_arm64_writer() {
        let payload = relay_port_request("TNPXGAS-000000-XXXXX", "RELAY1:8080").unwrap();
        assert_eq!(&payload[..8], b"TNPXGAS\0");
        assert_eq!(u32::from_be_bytes(payload[8..12].try_into().unwrap()), 0);
        assert_eq!(&payload[12..20], b"XXXXX\0\0\0");
        assert_eq!(payload[20..52].len(), 32);
        assert!(payload[20..52].contains(&b':'));
        assert!(
            payload[52..84]
                .iter()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_lowercase())
        );
    }

    #[test]
    fn builds_relay_server_request_like_arm64_writer() {
        let payload = relay_server_request("TNPXGAS-000000-XXXXX").unwrap();
        assert_eq!(&payload[..8], b"TNPXGAS\0");
        assert_eq!(&payload[8..12], &[0; 4]);
        assert_eq!(&payload[12..20], b"XXXXX\0\0\0");
    }

    #[test]
    fn builds_relay_allocation_from_login_route() {
        let route = [0x0a, 0xe1, 0xcb, 0x7e, 0x5e, 0xa1, 0, 0];
        let payload = relay_allocation_request(
            "TNPXGAS-000000-XXXXX",
            "152.32.235.22:443".parse().unwrap(),
            route,
        )
        .unwrap();
        assert_eq!(&payload[..8], b"TNPXGAS\0");
        assert_eq!(u32::from_be_bytes(payload[8..12].try_into().unwrap()), 0);
        assert_eq!(&payload[12..20], b"XXXXX\0\0\0");
        assert_eq!(
            &payload[20..28],
            &[0x00, 0x02, 0xa1, 0x5e, 0x16, 0xeb, 0x20, 0x98]
        );
        assert_eq!(&payload[28..36], &[0; 8]);
        assert_eq!(&payload[36..40], &[0x0a, 0xe1, 0xcb, 0x7e]);
    }

    #[test]
    fn builds_authenticated_extended_punch_request() {
        let payload = punch_request("TNPXGAS-000000-XXXXX", "RELAY1").unwrap();
        assert_eq!(&payload[..8], b"TNPXGAS\0");
        assert_eq!(u32::from_be_bytes(payload[8..12].try_into().unwrap()), 0);
        assert_eq!(&payload[12..20], b"XXXXX\0\0\0");
        assert_eq!(&payload[20..24], &[0xa2, 0x04, 0x01, 0x00]);
        assert_ne!(&payload[24..28], &[0; 4]);
        assert_ne!(&payload[28..44], &[0; 16]);
    }

    #[test]
    fn broadcast_covers_private_networks_only() {
        let mask = Ipv4Addr::new(255, 255, 252, 0);
        assert_eq!(
            broadcast_address(Ipv4Addr::new(192, 168, 68, 115), mask),
            Some(Ipv4Addr::new(192, 168, 71, 255))
        );
        assert_eq!(broadcast_address(Ipv4Addr::new(54, 232, 189, 113), mask), None);
        assert_eq!(broadcast_address(Ipv4Addr::LOCALHOST, mask), None);
        assert_eq!(
            broadcast_address(Ipv4Addr::new(10, 0, 0, 1), Ipv4Addr::BROADCAST),
            None
        );
    }
}
