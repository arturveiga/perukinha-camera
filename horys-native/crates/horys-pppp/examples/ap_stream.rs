use horys_core::{
    CMD_START_REALTIME, IOCTRL_HEADER_LEN, IoCtrlHeader, TNP_HEADER_LEN, TnpHeader, encode_command,
    start_realtime_payload,
};
use horys_pppp::relay::RelayProbe;
use std::{
    collections::{BTreeMap, HashMap},
    env,
    fs::File,
    io::Write,
    path::PathBuf,
    time::{Duration, Instant},
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let did = env::args()
        .nth(1)
        .unwrap_or_else(|| "T000000-000000-00000".into());
    let seconds: u64 = env::args()
        .nth(2)
        .and_then(|v| v.parse().ok())
        .unwrap_or(10);
    let output = env::args_os()
        .nth(3)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("yi-ap-live.h264"));

    println!("buscando {did} no AP da câmera...");
    let probe = RelayProbe::bind()?;
    let mut session = probe.establish_ap_lan(&did)?;
    println!("sessão LAN pronta; enviando START_REALTIME sem credencial de nuvem");
    // P2PDevice normalizes the empty AP account to `admin`; this firmware-local
    // preview credential is independent from both Wi-Fi and cloud auth.
    let control = IoCtrlHeader::new(CMD_START_REALTIME, 1, 4, "admin", "wezTmnPjtF9915l")?;
    let command = encode_command(1, &control, &start_realtime_payload(1));
    for _ in 0..3 {
        session.write(0, &command)?;
        std::thread::sleep(Duration::from_millis(150));
    }

    let mut file = File::create(&output)?;
    let mut streams: HashMap<u8, StreamState> = HashMap::new();
    let deadline = Instant::now() + Duration::from_secs(seconds);
    let mut video_bytes = 0u64;
    let mut frames = 0u64;
    let mut started = false;
    while Instant::now() < deadline {
        let Some(data) = session.receive(Duration::from_millis(500))? else {
            continue;
        };
        let state = streams.entry(data.channel).or_default();
        if !state.initialized {
            state.initialized = true;
            state.next_sequence = data.sequence;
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
                return Err("pacote TNP grande demais".into());
            }
            if state.buffer.len() < packet_len {
                break;
            }
            let body = state.buffer[TNP_HEADER_LEN..packet_len].to_vec();
            state.buffer.drain(..packet_len);
            if header.io_type == 3 && body.len() >= IOCTRL_HEADER_LEN {
                let response = IoCtrlHeader::decode(&body[..IOCTRL_HEADER_LEN])?;
                let status = i32::from_be_bytes(body[8..12].try_into()?);
                println!("IOCTRL cmd={} status={status}", response.command);
            } else if header.io_type == 1 && body.len() > 24 {
                let is_i_frame = body[2] & 1 == 1;
                if !started {
                    if !is_i_frame {
                        continue;
                    }
                    started = true;
                }
                let frame = &body[24..];
                file.write_all(frame)?;
                video_bytes += frame.len() as u64;
                frames += 1;
            }
        }
    }
    session.close()?;
    file.flush()?;
    println!(
        "captura concluída: frames={frames}, bytes={video_bytes}, arquivo={}",
        output.display()
    );
    if video_bytes == 0 {
        return Err("a sessão abriu, mas nenhum frame de vídeo chegou".into());
    }
    Ok(())
}

#[derive(Default)]
struct StreamState {
    initialized: bool,
    next_sequence: u16,
    pending: BTreeMap<u16, Vec<u8>>,
    buffer: Vec<u8>,
}
