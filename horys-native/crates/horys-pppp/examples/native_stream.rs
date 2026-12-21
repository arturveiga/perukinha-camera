use horys_core::{
    CMD_START_REALTIME, IOCTRL_HEADER_LEN, IoCtrlHeader, TNP_HEADER_LEN, TnpHeader, decrypt_audio,
    decrypt_iframe, encode_command, password_hmac, start_realtime_payload,
};
use horys_pppp::relay::{RelayProbe, RelaySession, decode_server_string};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, HashMap},
    env, fs,
    io::Write,
    net::SocketAddrV4,
    path::PathBuf,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[derive(Deserialize)]
struct Config {
    devices: Vec<Device>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Device {
    name: String,
    p2pid: String,
    license: String,
    init_string: String,
    view_password: String,
    p2p_encrypt: bool,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .ok_or("uso: native_stream <yi-devices.json> [nome] [segundos] [saida.h264] [--audio|--stop|--lan <ip>]")?;
    let wanted = env::args().nth(2).unwrap_or_else(|| "Quintal".into());
    let seconds = env::args()
        .nth(3)
        .and_then(|s| s.parse().ok())
        .unwrap_or(10);
    let output = env::args_os()
        .nth(4)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("native-live.h264"));
    let bytes = fs::read(path)?;
    let json = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes);
    let config: Config = serde_json::from_slice(json)?;
    let device = config
        .devices
        .iter()
        .find(|d| d.name.eq_ignore_ascii_case(&wanted))
        .ok_or("câmera não encontrada")?;
    let connect_key = device.license.split(':').next().unwrap_or(&device.license);

    println!("conectando nativamente a {}", device.name);
    let lan_only = env::args().nth(5).as_deref() == Some("--lan");
    let mut session = if lan_only {
        // Proves the cloud-free path: no relay fallback here.
        let address = env::args().nth(6).ok_or("--lan exige o IP ou broadcast")?;
        let target = SocketAddrV4::new(address.parse()?, 32108);
        RelayProbe::bind()?.establish_lan(&device.p2pid, &[target])?
    } else {
        relay_session(device, connect_key)?
    };
    println!("sessão PPPP pronta; enviando START_REALTIME");

    let (account, password) = if device.p2p_encrypt {
        let nonce = nonce();
        (nonce.clone(), password_hmac(&nonce, &device.view_password))
    } else {
        ("admin".into(), device.view_password.clone())
    };
    let control = IoCtrlHeader::new(CMD_START_REALTIME, 1, 4, &account, &password)?;
    let command = encode_command(2, &control, &start_realtime_payload(1));
    session.write(0, &command)?;
    let diagnostic_command = env::args().nth(5);
    let test_audio = diagnostic_command.as_deref() == Some("--audio");
    let test_stop = diagnostic_command.as_deref() == Some("--stop");
    let mut audio_sent = false;

    let mut file = fs::File::create(&output)?;
    let mut streams: HashMap<u8, StreamState> = HashMap::new();
    let mut drw_packets: HashMap<u8, (u64, u64)> = HashMap::new();
    let decrypt_key = format!("{}0", device.view_password).into_bytes();
    let deadline = Instant::now() + Duration::from_secs(seconds);
    let audio_start = Instant::now() + Duration::from_secs(2);
    let mut i_frames = 0u64;
    let mut p_frames = 0u64;
    let mut video_bytes = 0u64;
    let mut started = false;
    let mut audio_frames = 0u64;

    while Instant::now() < deadline {
        if (test_audio || test_stop) && !audio_sent && Instant::now() >= audio_start {
            let audio_account = if device.p2p_encrypt {
                format!("{}{:08x}", &account[..7], 2)
            } else {
                account.clone()
            };
            let audio_password = if device.p2p_encrypt {
                password_hmac(&audio_account, &device.view_password)
            } else {
                password.clone()
            };
            println!(
                "nonce prefix stable: {}",
                account[..7] == audio_account[..7]
            );
            let command_type = if test_audio { 768 } else { 16403 };
            let command_payload: &[u8] = if test_audio { &[0; 8] } else { &[0; 4] };
            let control = IoCtrlHeader::new(
                command_type,
                2,
                command_payload.len() as u16,
                &audio_account,
                &audio_password,
            )?;
            session.write(0, &encode_command(2, &control, command_payload))?;
            audio_sent = true;
        }
        let Some(data) = session.receive(Duration::from_millis(500))? else {
            continue;
        };
        let metrics = drw_packets.entry(data.channel).or_default();
        metrics.0 += 1;
        metrics.1 += data.payload.len() as u64;
        let state = streams.entry(data.channel).or_default();
        if !state.initialized {
            state.next_sequence = data.sequence;
            state.initialized = true;
        }
        if data.sequence.wrapping_sub(state.next_sequence) < 0x8000 {
            state.pending.entry(data.sequence).or_insert(data.payload);
        }
        while let Some(payload) = state.pending.remove(&state.next_sequence) {
            state.buffer.extend_from_slice(&payload);
            state.next_sequence = state.next_sequence.wrapping_add(1);
        }

        loop {
            if state.buffer.len() < TNP_HEADER_LEN {
                break;
            }
            let header = TnpHeader::decode(&state.buffer[..TNP_HEADER_LEN])?;
            let packet_len = TNP_HEADER_LEN + header.data_size as usize;
            if packet_len > 8 * 1024 * 1024 {
                return Err("pacote TNP excede 8 MiB".into());
            }
            if state.buffer.len() < packet_len {
                break;
            }
            let mut body = state.buffer[TNP_HEADER_LEN..packet_len].to_vec();
            state.buffer.drain(..packet_len);
            if header.io_type == 3 && body.len() >= IOCTRL_HEADER_LEN {
                let control = IoCtrlHeader::decode(&body[..IOCTRL_HEADER_LEN])?;
                let payload = &body[IOCTRL_HEADER_LEN..];
                println!(
                    "IOCTRL resposta: cmd={} número={} data_size={} auth_result={} payload={:02x?}",
                    control.command,
                    control.command_number,
                    control.data_size,
                    i32::from_be_bytes(body[8..12].try_into().unwrap()),
                    &payload[..payload.len().min(16)]
                );
            }
            if header.io_type == 2 && body.len() > 24 {
                audio_frames += 1;
                if audio_frames <= 3 {
                    let mut decoded = body[24..].to_vec();
                    if device.p2p_encrypt {
                        decrypt_audio(&mut decoded, &decrypt_key)?;
                    }
                    println!(
                        "áudio: canal={} versão={} cabeçalho={:02x?} dados={:02x?}",
                        data.channel,
                        header.version,
                        &body[..24],
                        &decoded[..decoded.len().min(16)]
                    );
                }
            }
            if header.io_type != 1 || body.len() <= 24 {
                continue;
            }
            let is_i_frame = body[2] & 1 == 1;
            let frame = &mut body[24..];
            if device.p2p_encrypt && is_i_frame {
                decrypt_iframe(frame, &decrypt_key)?;
            }
            if !started {
                if !is_i_frame {
                    continue;
                }
                started = true;
            }
            file.write_all(frame)?;
            video_bytes += frame.len() as u64;
            if is_i_frame {
                i_frames += 1;
            } else {
                p_frames += 1;
            }
        }
    }

    session.close()?;
    file.flush()?;
    println!(
        "SUCESSO: I={i_frames} P={p_frames} bytes={video_bytes} audio_frames={audio_frames} DRW={drw_packets:?} arquivo={}",
        output.display(),
    );
    if i_frames == 0 || video_bytes == 0 {
        return Err("nenhum vídeo H.264 recebido".into());
    }
    Ok(())
}

fn relay_session(
    device: &Device,
    connect_key: &str,
) -> Result<RelaySession, Box<dyn std::error::Error>> {
    let probe = RelayProbe::bind()?;
    let bootstrap = decode_server_string(&device.init_string)?;
    let servers = probe.discover_relay_servers_with(&device.p2pid, connect_key, &bootstrap)?;
    let (login_server, login) = servers
        .iter()
        .find_map(|server| {
            probe
                .login(*server, &device.p2pid, connect_key)
                .ok()
                .map(|login| (*server, login))
        })
        .ok_or("nenhum relay aceitou o login")?;
    let route = probe.allocate_with(&device.p2pid, login_server, login, &bootstrap)?;
    Ok(probe.establish(route, &device.p2pid, connect_key)?)
}

#[derive(Default)]
struct StreamState {
    initialized: bool,
    next_sequence: u16,
    pending: BTreeMap<u16, Vec<u8>>,
    buffer: Vec<u8>,
}

fn nonce() -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let mut value = format!("N{:06x}", millis & 0xff_ffff);
    while value.len() < 15 {
        value.push(char::from(b'A' + (value.len() % 26) as u8));
    }
    value.truncate(15);
    value
}
