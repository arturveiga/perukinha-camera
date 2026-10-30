//! Tipos e codecs do protocolo TNP usados pelas câmeras Horys.

use aes::Aes128;
use aes::cipher::{BlockDecrypt, KeyInit, generic_array::GenericArray};
use base64::Engine;
use hmac::{Hmac, Mac};
use sha1::Sha1;
use thiserror::Error;

pub const TNP_HEADER_LEN: usize = 8;
pub const IOCTRL_HEADER_LEN: usize = 40;
pub const AUTH_FIELD_LEN: usize = 32;

pub const CMD_STOP_REALTIME: u16 = 767;
pub const CMD_START_AUDIO: u16 = 768;
pub const CMD_STOP_AUDIO: u16 = 769;
pub const CMD_START_REALTIME: u16 = 9029;
pub const CMD_PTZ_DIRECTION: u16 = 16402;
pub const CMD_PTZ_STOP: u16 = 16403;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum TnpError {
    #[error("buffer curto: esperado ao menos {expected}, recebido {actual}")]
    ShortBuffer { expected: usize, actual: usize },
    #[error("campo de autenticação excede 32 bytes")]
    AuthTooLong,
    #[error("chave AES deve ter exatamente 16 bytes")]
    InvalidAesKey,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TnpHeader {
    pub version: u8,
    pub io_type: u8,
    pub reserved: [u8; 2],
    pub data_size: u32,
}

impl TnpHeader {
    pub fn encode(self) -> [u8; TNP_HEADER_LEN] {
        let mut out = [0; TNP_HEADER_LEN];
        out[0] = self.version;
        out[1] = self.io_type;
        out[2..4].copy_from_slice(&self.reserved);
        out[4..8].copy_from_slice(&self.data_size.to_be_bytes());
        out
    }

    pub fn decode(input: &[u8]) -> Result<Self, TnpError> {
        if input.len() < TNP_HEADER_LEN {
            return Err(TnpError::ShortBuffer {
                expected: TNP_HEADER_LEN,
                actual: input.len(),
            });
        }
        Ok(Self {
            version: input[0],
            io_type: input[1],
            reserved: [input[2], input[3]],
            data_size: u32::from_be_bytes(input[4..8].try_into().unwrap()),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IoCtrlHeader {
    pub command: u16,
    pub command_number: u16,
    pub extended_header_size: u16,
    pub data_size: u16,
    pub auth: [u8; AUTH_FIELD_LEN],
}

impl IoCtrlHeader {
    pub fn new(
        command: u16,
        command_number: u16,
        data_size: u16,
        account: &str,
        password: &str,
    ) -> Result<Self, TnpError> {
        let value = format!("{account},{password}");
        let bytes = value.as_bytes();
        if bytes.len() > AUTH_FIELD_LEN {
            return Err(TnpError::AuthTooLong);
        }
        let mut auth = [0; AUTH_FIELD_LEN];
        auth[..bytes.len()].copy_from_slice(bytes);
        Ok(Self {
            command,
            command_number,
            extended_header_size: 0,
            data_size,
            auth,
        })
    }

    pub fn encode(&self) -> [u8; IOCTRL_HEADER_LEN] {
        let mut out = [0; IOCTRL_HEADER_LEN];
        out[0..2].copy_from_slice(&self.command.to_be_bytes());
        out[2..4].copy_from_slice(&self.command_number.to_be_bytes());
        out[4..6].copy_from_slice(&self.extended_header_size.to_be_bytes());
        out[6..8].copy_from_slice(&self.data_size.to_be_bytes());
        out[8..40].copy_from_slice(&self.auth);
        out
    }

    pub fn decode(input: &[u8]) -> Result<Self, TnpError> {
        if input.len() < IOCTRL_HEADER_LEN {
            return Err(TnpError::ShortBuffer {
                expected: IOCTRL_HEADER_LEN,
                actual: input.len(),
            });
        }
        Ok(Self {
            command: u16::from_be_bytes(input[0..2].try_into().unwrap()),
            command_number: u16::from_be_bytes(input[2..4].try_into().unwrap()),
            extended_header_size: u16::from_be_bytes(input[4..6].try_into().unwrap()),
            data_size: u16::from_be_bytes(input[6..8].try_into().unwrap()),
            auth: input[8..40].try_into().unwrap(),
        })
    }
}

pub fn encode_command(version: u8, header: &IoCtrlHeader, payload: &[u8]) -> Vec<u8> {
    let tnp = TnpHeader {
        version,
        io_type: 3,
        reserved: [0, 0],
        data_size: (IOCTRL_HEADER_LEN + payload.len()) as u32,
    };
    let mut packet = Vec::with_capacity(TNP_HEADER_LEN + IOCTRL_HEADER_LEN + payload.len());
    packet.extend_from_slice(&tnp.encode());
    packet.extend_from_slice(&header.encode());
    packet.extend_from_slice(payload);
    packet
}

pub fn password_hmac(nonce: &str, password: &str) -> String {
    let mut mac = <Hmac<Sha1> as Mac>::new_from_slice(password.as_bytes())
        .expect("HMAC aceita chaves de qualquer tamanho");
    mac.update(format!("user=xiaoyiuser&nonce={nonce}").as_bytes());
    let encoded = base64::engine::general_purpose::STANDARD.encode(mac.finalize().into_bytes());
    encoded.chars().take(15).collect()
}

pub fn decrypt_iframe(frame: &mut [u8], key: &[u8]) -> Result<(), TnpError> {
    if key.len() != 16 {
        return Err(TnpError::InvalidAesKey);
    }
    if frame.len() < 36 {
        return Ok(());
    }
    let cipher = Aes128::new_from_slice(key).map_err(|_| TnpError::InvalidAesKey)?;
    for offset in [4, 20] {
        let block = GenericArray::from_mut_slice(&mut frame[offset..offset + 16]);
        cipher.decrypt_block(block);
    }
    Ok(())
}

pub fn start_realtime_payload(resolution: u8) -> [u8; 4] {
    [1, resolution, 1, 0]
}

/// TNP v2 audio encrypts every complete AES block; the trailing bytes are plain.
pub fn decrypt_audio(frame: &mut [u8], key: &[u8]) -> Result<(), TnpError> {
    let cipher = Aes128::new_from_slice(key).map_err(|_| TnpError::InvalidAesKey)?;
    for block in frame.chunks_exact_mut(16) {
        cipher.decrypt_block(GenericArray::from_mut_slice(block));
    }
    Ok(())
}
pub fn stop_realtime_payload() -> [u8; 8] {
    [0; 8]
}

pub fn ptz_direction_payload(direction: u32) -> [u8; 8] {
    let mut out = [0; 8];
    out[0..4].copy_from_slice(&direction.to_be_bytes());
    out
}

pub fn ptz_stop_payload() -> [u8; 4] {
    [0; 4]
}

/// Fixed obfuscation key used by Yi's Android app before placing the Wi-Fi
/// password in a provisioning QR code. This is obfuscation, not encryption.
const YI_QR_PASSWORD_KEY: &str =
    "89JFSjo8HUbhou5776NJOMp9i90ghg7Y78G78t68899y79HY7g7y87y9ED45Ew30O0jkkl";

/// Builds the exact text encoded by Yi IoT's camera-provisioning QR code.
///
/// The bind key is issued by the Yi service and associates the camera with an
/// account. SSID is plain Base64; password is XOR-obfuscated and then Base64.
pub fn yi_provisioning_qr_payload(bind_key: &str, ssid: &str, password: &str) -> String {
    let ssid = base64::engine::general_purpose::STANDARD.encode(ssid.as_bytes());
    let key = YI_QR_PASSWORD_KEY.as_bytes();
    let obfuscated: Vec<u8> = password
        .as_bytes()
        .iter()
        .enumerate()
        .map(|(index, byte)| {
            let value = byte ^ key[index % 70];
            if value == 0 { *byte } else { value }
        })
        .collect();
    let password = base64::engine::general_purpose::STANDARD.encode(obfuscated);
    format!("b={bind_key}&s={ssid}&p={password}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tnp_header_matches_android_bytes() {
        let header = TnpHeader {
            version: 1,
            io_type: 3,
            reserved: [0, 0],
            data_size: 44,
        };
        let bytes = [1, 3, 0, 0, 0, 0, 0, 44];
        assert_eq!(header.encode(), bytes);
        assert_eq!(TnpHeader::decode(&bytes).unwrap(), header);
    }

    #[test]
    fn command_packet_matches_android_layout() {
        let header = IoCtrlHeader::new(CMD_START_REALTIME, 1, 4, "admin", "secret").unwrap();
        let packet = encode_command(1, &header, &start_realtime_payload(2));
        assert_eq!(packet.len(), 52);
        assert_eq!(&packet[0..8], &[1, 3, 0, 0, 0, 0, 0, 44]);
        assert_eq!(&packet[8..16], &[0x23, 0x45, 0, 1, 0, 0, 0, 4]);
        assert_eq!(&packet[16..29], b"admin,secret\0");
        assert_eq!(&packet[48..52], &[1, 2, 1, 0]);
        assert_eq!(IoCtrlHeader::decode(&packet[8..48]).unwrap(), header);
    }

    #[test]
    fn hmac_is_truncated_like_android_bridge() {
        assert_eq!(
            password_hmac("123456789012345", "camera-password"),
            "uwiXLXLmndoGGJz"
        );
    }

    #[test]
    fn decrypts_two_nist_aes_blocks_and_preserves_prefix() {
        let key = hex("000102030405060708090a0b0c0d0e0f");
        let ciphertext = hex("69c4e0d86a7b0430d8cdb78070b4c55a69c4e0d86a7b0430d8cdb78070b4c55a");
        let plaintext = hex("00112233445566778899aabbccddeeff");
        let mut frame = vec![9, 8, 7, 6];
        frame.extend_from_slice(&ciphertext);
        decrypt_iframe(&mut frame, &key).unwrap();
        assert_eq!(&frame[0..4], &[9, 8, 7, 6]);
        assert_eq!(&frame[4..20], plaintext);
        assert_eq!(&frame[20..36], plaintext);
    }

    #[test]
    fn provisioning_qr_matches_decompiled_android_algorithm() {
        assert_eq!(
            yi_provisioning_qr_payload("CNkurvOGCZKzhEHl", "Casa 2G", "correct horse"),
            "b=CNkurvOGCZKzhEHl&s=Q2FzYSAyRw==&p=W1Y4NDYJGxggOhAbCg=="
        );
    }

    fn hex(value: &str) -> Vec<u8> {
        (0..value.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&value[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn audio_decrypts_all_complete_blocks_and_preserves_tail() {
        let key = hex("2b7e151628aed2a6abf7158809cf4f3c");
        let mut frame = hex("3ad77bb40d7a3660a89ecaf32466ef97f5d3d58503b9699de785895a96fdbaaf");
        frame.extend_from_slice(&[7, 8, 9]);
        decrypt_audio(&mut frame, &key).unwrap();
        let mut expected = hex("6bc1bee22e409f96e93d7e117393172aae2d8a571e03ac9c9eb76fac45af8e51");
        expected.extend_from_slice(&[7, 8, 9]);
        assert_eq!(frame, expected);
        assert!(decrypt_audio(&mut frame, &[0; 15]).is_err());
    }
}
