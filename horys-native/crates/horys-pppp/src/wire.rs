//! Framing PPPP/CS2 confirmado por análise estática da biblioteca Android ARM64.
//!
//! Esta camada contém apenas campos observados diretamente no binário. O
//! cabeçalho autenticado V2 permanece propositalmente fora daqui até que seu
//! formato completo seja corroborado por captura de tráfego.

use crate::TransportError;

pub const SESSION_HEADER_LEN: usize = 4;
pub const SESSION_MAGIC: u8 = 0xf1;
pub const SESSION_V2_MAGIC: u8 = 0xf2;
pub const DRW_MAGIC: u8 = 0xd1;
pub const DRW_REQUEST_MAGIC: u8 = 0xd2;

/// Cabeçalho reconhecido no início de um datagrama capturado.
///
/// O V2 fica deliberadamente opaco: a análise estática confirmou os quatro
/// primeiros bytes, mas ainda não corroborou o tamanho total nem a assinatura.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DatagramHeader {
    Session(SessionHeader),
    SessionV2 { message_type: u8, data_size: u16 },
    Data(DrwHeader),
    DataRequest(DrwHeader),
}

impl DatagramHeader {
    pub fn data_size(self) -> usize {
        match self {
            Self::Session(header) => header.data_size as usize,
            Self::SessionV2 { data_size, .. } => data_size as usize,
            Self::Data(header) | Self::DataRequest(header) => header.data_size as usize,
        }
    }
}

/// Classifica somente datagramas cujo primeiro byte é um magic PPPP conhecido.
/// Isso evita aceitar coincidências encontradas no meio de payloads cifrados.
pub fn classify_datagram(bytes: &[u8]) -> Result<DatagramHeader, TransportError> {
    let magic = *bytes
        .first()
        .ok_or_else(|| TransportError::Other("datagrama vazio".into()))?;
    match magic {
        SESSION_MAGIC => SessionHeader::decode(bytes).map(DatagramHeader::Session),
        SESSION_V2_MAGIC => {
            let (message_type, data_size) = decode_header(bytes, SESSION_V2_MAGIC)?;
            Ok(DatagramHeader::SessionV2 {
                message_type,
                data_size,
            })
        }
        DRW_MAGIC => DrwHeader::decode(bytes).map(DatagramHeader::Data),
        DRW_REQUEST_MAGIC => DrwHeader::decode_request(bytes).map(DatagramHeader::DataRequest),
        _ => Err(TransportError::Other(format!(
            "magic PPPP desconhecido: 0x{magic:02x}"
        ))),
    }
}

/// Tipos observados nos chamadores ARM64 de `PPPP_Proto_Write_Header`.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageType {
    Hello = 0x00,
    HelloAck = 0x01,
    RelayHelloAck = 0x03,
    P2pRequest = 0x20,
    P2pResponse = 0x21,
    LanSearch = 0x30,
    PunchCandidate = 0x40,
    PunchPacket = 0x41,
    SessionChallenge = 0x50,
    SessionChallengeResponse = 0x51,
    RelayServerHello = 0x70,
    RelayServerHelloAck = 0x71,
    RelayServerLogin = 0x74,
    RelayServerLoginAck = 0x75,
    RelayRequest = 0x80,
    RelayRequestAck = 0x81,
    RelayRoute = 0x82,
    RelayConnect = 0x83,
    RelayReady = 0x84,
    RelayConnectAck = 0x85,
    RelayListRequest = 0x87,
    Status = 0xa0,
    StatusText = 0xa2,
    Data = 0xd0,
    DataAck = 0xd1,
    Alive = 0xe0,
    AliveAck = 0xe1,
    Close = 0xf0,
}

/// Pacote de sessão completo (cabeçalho F1 + payload).
///
/// A captura do `pktmon` confirmou que `data_size` descreve exatamente os
/// bytes depois do cabeçalho de quatro bytes. Manter essa validação na borda
/// evita aceitar datagramas truncados durante o handshake.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionPacket<'a> {
    pub header: SessionHeader,
    pub payload: &'a [u8],
}

impl<'a> SessionPacket<'a> {
    pub fn decode(bytes: &'a [u8]) -> Result<Self, TransportError> {
        let header = SessionHeader::decode(bytes)?;
        let expected = SESSION_HEADER_LEN + header.data_size as usize;
        if bytes.len() != expected {
            return Err(TransportError::Other(format!(
                "tamanho de datagrama inválido: cabeçalho anuncia {expected}, recebido {}",
                bytes.len()
            )));
        }
        Ok(Self {
            header,
            payload: &bytes[SESSION_HEADER_LEN..],
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionHeader {
    pub message_type: u8,
    pub data_size: u16,
}

impl SessionHeader {
    pub fn encode(self) -> [u8; SESSION_HEADER_LEN] {
        let mut bytes = [0; SESSION_HEADER_LEN];
        bytes[0] = SESSION_MAGIC;
        bytes[1] = self.message_type;
        bytes[2..4].copy_from_slice(&self.data_size.to_be_bytes());
        bytes
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, TransportError> {
        decode_header(bytes, SESSION_MAGIC).map(|(message_type, data_size)| Self {
            message_type,
            data_size,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DrwHeader {
    pub channel: u8,
    pub data_size: u16,
}

impl DrwHeader {
    pub fn encode(self) -> [u8; SESSION_HEADER_LEN] {
        encode_header(DRW_MAGIC, self.channel, self.data_size)
    }

    pub fn encode_request(self) -> [u8; SESSION_HEADER_LEN] {
        encode_header(DRW_REQUEST_MAGIC, self.channel, self.data_size)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, TransportError> {
        decode_drw(bytes, DRW_MAGIC)
    }

    pub fn decode_request(bytes: &[u8]) -> Result<Self, TransportError> {
        decode_drw(bytes, DRW_REQUEST_MAGIC)
    }
}

fn encode_header(magic: u8, kind: u8, data_size: u16) -> [u8; SESSION_HEADER_LEN] {
    let mut bytes = [0; SESSION_HEADER_LEN];
    bytes[0] = magic;
    bytes[1] = kind;
    bytes[2..4].copy_from_slice(&data_size.to_be_bytes());
    bytes
}

fn decode_header(bytes: &[u8], magic: u8) -> Result<(u8, u16), TransportError> {
    if bytes.len() < SESSION_HEADER_LEN {
        return Err(TransportError::Other(format!(
            "cabeçalho curto: {} bytes",
            bytes.len()
        )));
    }
    if bytes[0] != magic {
        return Err(TransportError::Other(format!(
            "magic inválido: esperado 0x{magic:02x}, recebido 0x{:02x}",
            bytes[0]
        )));
    }
    Ok((bytes[1], u16::from_be_bytes([bytes[2], bytes[3]])))
}

fn decode_drw(bytes: &[u8], magic: u8) -> Result<DrwHeader, TransportError> {
    decode_header(bytes, magic).map(|(channel, data_size)| DrwHeader { channel, data_size })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_header_matches_arm64_writer() {
        let header = SessionHeader {
            message_type: MessageType::Data as u8,
            data_size: 0x1234,
        };
        assert_eq!(header.encode(), [0xf1, 0xd0, 0x12, 0x34]);
        assert_eq!(SessionHeader::decode(&header.encode()).unwrap(), header);
    }

    #[test]
    fn observed_message_types_are_stable() {
        assert_eq!(MessageType::Hello as u8, 0x00);
        assert_eq!(MessageType::P2pRequest as u8, 0x20);
        assert_eq!(MessageType::PunchPacket as u8, 0x41);
        assert_eq!(MessageType::RelayRequest as u8, 0x80);
        assert_eq!(MessageType::RelayReady as u8, 0x84);
        assert_eq!(MessageType::Data as u8, 0xd0);
        assert_eq!(MessageType::Alive as u8, 0xe0);
        assert_eq!(MessageType::Close as u8, 0xf0);
    }

    #[test]
    fn decodes_observed_relay_handshake_packets() {
        // Relay allocation returned by 8.209.100.220:32100 in quintal.pcapng.
        let route = hex::decode(
            "f18200240002a15e16eb209800000000000000000ae1cb7e760ee029514dac08304f74977e74879d",
        )
        .unwrap();
        let packet = SessionPacket::decode(&route).unwrap();
        assert_eq!(packet.header.message_type, MessageType::RelayRoute as u8);
        assert_eq!(packet.payload.len(), 36);

        // First datagram sent to the allocated relay port 152.32.235.22:24225.
        let connect =
            hex::decode("f183001c0ae1cb7e544e5058474153000001caa1504d42434e00000000000000")
                .unwrap();
        let packet = SessionPacket::decode(&connect).unwrap();
        assert_eq!(packet.header.message_type, MessageType::RelayConnect as u8);
        assert_eq!(packet.payload.len(), 28);
        assert_eq!(&packet.payload[4..12], b"TNPXGAS\0");
    }

    #[test]
    fn rejects_truncated_or_overlong_session_packets() {
        assert!(SessionPacket::decode(&[0xf1, 0x80, 0, 4, 1, 2, 3]).is_err());
        assert!(SessionPacket::decode(&[0xf1, 0xe0, 0, 0, 0]).is_err());
    }

    #[test]
    fn drw_headers_match_arm64_writers() {
        let header = DrwHeader {
            channel: 3,
            data_size: 1280,
        };
        assert_eq!(header.encode(), [0xd1, 3, 5, 0]);
        assert_eq!(header.encode_request(), [0xd2, 3, 5, 0]);
        assert_eq!(DrwHeader::decode(&header.encode()).unwrap(), header);
        assert_eq!(
            DrwHeader::decode_request(&header.encode_request()).unwrap(),
            header
        );
    }

    #[test]
    fn rejects_wrong_magic_and_short_input() {
        assert!(SessionHeader::decode(&[0xd1, 0, 0, 0]).is_err());
        assert!(DrwHeader::decode(&[0xd1, 0]).is_err());
    }

    #[test]
    fn classifies_all_confirmed_datagram_families() {
        assert_eq!(
            classify_datagram(&[0xf1, 0xe0, 0, 0]).unwrap(),
            DatagramHeader::Session(SessionHeader {
                message_type: MessageType::Alive as u8,
                data_size: 0,
            })
        );
        assert_eq!(
            classify_datagram(&[0xf2, 0x80, 0, 40]).unwrap(),
            DatagramHeader::SessionV2 {
                message_type: MessageType::RelayRequest as u8,
                data_size: 40,
            }
        );
        assert_eq!(
            classify_datagram(&[0xd1, 3, 0, 12]).unwrap(),
            DatagramHeader::Data(DrwHeader {
                channel: 3,
                data_size: 12,
            })
        );
        assert_eq!(
            classify_datagram(&[0xd2, 3, 0, 12]).unwrap(),
            DatagramHeader::DataRequest(DrwHeader {
                channel: 3,
                data_size: 12,
            })
        );
    }

    #[test]
    fn rejects_empty_and_unrelated_datagrams() {
        assert!(classify_datagram(&[]).is_err());
        assert!(classify_datagram(&[0x45, 0, 0, 20]).is_err());
    }
}
