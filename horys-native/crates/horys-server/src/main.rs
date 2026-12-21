mod ptz;

use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::{Path, Query, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use horys_core::{
    CMD_PTZ_DIRECTION, CMD_PTZ_STOP, CMD_START_AUDIO, CMD_START_REALTIME, CMD_STOP_AUDIO,
    CMD_STOP_REALTIME, IoCtrlHeader, TNP_HEADER_LEN, TnpHeader, decrypt_audio, decrypt_iframe,
    encode_command, password_hmac, ptz_direction_payload, ptz_stop_payload, start_realtime_payload,
    stop_realtime_payload,
};
use horys_pppp::{ConnectionMode, Transport, relay::RelayTransport};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    convert::Infallible,
    env,
    ffi::OsString,
    fs,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::{Path as FsPath, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc as std_mpsc,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::sync::broadcast;
use tokio_stream::{StreamExt, wrappers::BroadcastStream};

#[derive(Clone)]
struct AppState {
    cameras: Arc<Vec<Camera>>,
    sessions: Arc<Mutex<HashMap<String, Arc<CameraSession>>>>,
    live_dir: Arc<PathBuf>,
    record: Arc<RecordConfig>,
    settings: Arc<Mutex<HashMap<String, CameraSettings>>>,
    settings_path: Arc<PathBuf>,
    /// Último estado publicado pelo horys-tracker (pessoas, caixas, texto).
    ai_status: Arc<Mutex<HashMap<String, serde_json::Value>>>,
}

/// Preferências da câmera, incluindo a IA de acompanhamento. Persistem em
/// disco; o horys-tracker lê daqui e o desktop/painel só editam.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
struct CameraSettings {
    ai_tracking: bool,
    /// Zonas privadas [x1, y1, x2, y2] normalizadas, ocultadas antes da inferência.
    zones: Vec<[f32; 4]>,
    schedule_enabled: bool,
    start_hour: u8,
    end_hour: u8,
    pulse_ms: u64,
    invert_x: bool,
    invert_y: bool,
    largest: bool,
    /// Ao perder a pessoa por 30 s, volta para a posição padrão.
    return_home: bool,
    /// Quando a posição padrão foi marcada (ms desde 1970; 0 = nunca). O
    /// horys-tracker tira a foto de referência quando este valor muda.
    home_set_at: u64,
}
impl Default for CameraSettings {
    fn default() -> Self {
        Self {
            ai_tracking: false,
            zones: Vec::new(),
            schedule_enabled: false,
            start_hour: 8,
            end_hour: 18,
            pulse_ms: 120,
            invert_x: false,
            invert_y: false,
            largest: false,
            return_home: false,
            home_set_at: 0,
        }
    }
}

fn load_settings(path: &FsPath) -> HashMap<String, CameraSettings> {
    fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn save_settings(
    path: &FsPath,
    settings: &HashMap<String, CameraSettings>,
) -> Result<(), std::io::Error> {
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, serde_json::to_vec_pretty(settings)?)?;
    fs::rename(tmp, path)
}

/// Configuração de gravação em disco. Quando `dir` é `None` o servidor apenas
/// transmite ao vivo; quando definida, cada câmera grava arquivos MPEG-TS por
/// janela de `segment_seconds` em `dir/<camera>/`, seguindo o mesmo arquivo
/// mesmo quando o FFmpeg reinicia após uma queda.
#[derive(Debug, Clone)]
struct RecordConfig {
    dir: Option<PathBuf>,
    segment_seconds: u64,
    retention_hours: u64,
}

impl RecordConfig {
    /// Lê a configuração a partir do ambiente, sem registrar segredos.
    ///
    /// - `HORYS_RECORD_DIR`: pasta base das gravações. Quando ausente, usa
    ///   `~/Horys Camera/Gravacoes`; valor vazio desativa.
    /// - `HORYS_SEGMENT_SECONDS`: duração de cada segmento (padrão 3600 = 1 h).
    /// - `HORYS_RETENTION_HOURS`: idade máxima antes de apagar (0 = manter tudo).
    fn from_env() -> Self {
        let dir = match env::var_os("HORYS_RECORD_DIR") {
            Some(value) if value.is_empty() => None,
            Some(value) => Some(PathBuf::from(value)),
            None => user_home().map(|home| home.join("Horys Camera").join("Gravacoes")),
        };
        let segment_seconds = env::var("HORYS_SEGMENT_SECONDS")
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .filter(|value| *value > 0)
            .unwrap_or(3600);
        let retention_hours = env::var("HORYS_RETENTION_HOURS")
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .unwrap_or(0);
        Self {
            dir,
            segment_seconds,
            retention_hours,
        }
    }

    /// Diretório de gravação de uma câmera específica, se a gravação estiver ativa.
    fn camera_dir(&self, camera_name: &str) -> Option<PathBuf> {
        self.dir
            .as_ref()
            .map(|base| base.join(safe_camera_name(camera_name)))
    }
}

fn user_home() -> Option<PathBuf> {
    env::var_os("USERPROFILE")
        .or_else(|| env::var_os("HOME"))
        .map(PathBuf::from)
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Camera {
    name: String,
    p2pid: String,
    init_string: String,
    license: String,
    view_password: String,
    p2p_encrypt: bool,
}

#[derive(Deserialize)]
struct CameraConfig {
    devices: Vec<Camera>,
}

struct CameraSession {
    control_epoch: Arc<AtomicU64>,
    /// Movimentos reais desde a posição padrão (direção, ms medidos entre o
    /// início e o stop). A câmera não informa posição absoluta; o retorno
    /// refaz cada movimento ao contrário, do último ao primeiro, com a mesma
    /// duração. Pulsos iguais se anulam mesmo com o motor não linear
    /// (aceleração e inércia), o que somar ms pedidos não garante.
    moves: Arc<Mutex<Vec<(PtzDirection, u64)>>>,
    /// Geração do retorno em andamento; qualquer PTZ externo a incrementa.
    home_run: AtomicU64,
    /// Retorno à posição padrão em andamento (refazendo o diário).
    returning: AtomicBool,
    frames: broadcast::Sender<Vec<u8>>,
    audio: broadcast::Sender<Vec<u8>>,
    bootstrap_frame: Arc<Mutex<Option<Vec<u8>>>>,
    commands: std_mpsc::Sender<CameraCommand>,
    status: Arc<Mutex<CameraStatus>>,
    hls_dir: PathBuf,
}

enum CameraCommand {
    Ptz {
        direction: PtzDirection,
        epoch: u64,
        automatic: bool,
        pulse_ms: u64,
        /// Pulso de retorno à posição padrão: duração exata e fora do diário.
        homing: bool,
        queued: Instant,
        reply: std_mpsc::SyncSender<Result<(), String>>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum PtzDirection {
    Up,
    Down,
    Left,
    Right,
    Stop,
}

impl PtzDirection {
    fn parse(value: &str) -> Option<Self> {
        match value.to_ascii_lowercase().as_str() {
            "up" => Some(Self::Up),
            "down" => Some(Self::Down),
            "left" => Some(Self::Left),
            "right" => Some(Self::Right),
            "stop" => Some(Self::Stop),
            _ => None,
        }
    }

    fn opposite(self) -> Self {
        match self {
            Self::Right => Self::Left,
            Self::Left => Self::Right,
            Self::Down => Self::Up,
            Self::Up => Self::Down,
            Self::Stop => Self::Stop,
        }
    }

    fn value(self) -> Option<u32> {
        match self {
            Self::Up => Some(1),
            Self::Down => Some(2),
            Self::Left => Some(3),
            Self::Right => Some(4),
            Self::Stop => None,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "snake_case", tag = "state", content = "detail")]
enum CameraStatus {
    Connecting,
    Streaming,
    Retrying(String),
    Failed(String),
}

#[derive(Serialize)]
struct Health {
    status: &'static str,
    service: &'static str,
}

#[derive(Serialize)]
struct CameraInfo {
    name: String,
    status: CameraStatus,
    hls_ready: bool,
    ai_tracking: bool,
}

#[derive(Serialize)]
struct PtzResult {
    ok: bool,
    direction: String,
}

const WEB_INDEX: &str = include_str!("../web/index.html");
const WEB_APP_JS: &str = include_str!("../web/app.js");
const WEB_STYLES: &str = include_str!("../web/styles.css");
const WEB_HLS_JS: &str = include_str!("../web/hls.min.js");

fn static_asset(body: &'static str, content_type: &'static str) -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, content_type)
        .body(Body::from(body))
        .expect("resposta de asset estático válida")
}

async fn index() -> Response {
    static_asset(WEB_INDEX, "text/html; charset=utf-8")
}
async fn app_js() -> Response {
    static_asset(WEB_APP_JS, "text/javascript; charset=utf-8")
}
async fn styles_css() -> Response {
    static_asset(WEB_STYLES, "text/css; charset=utf-8")
}
async fn hls_js() -> Response {
    static_asset(WEB_HLS_JS, "text/javascript; charset=utf-8")
}

async fn health() -> Json<Health> {
    Json(Health {
        status: "ok",
        service: "horys-server",
    })
}

async fn cameras(State(state): State<AppState>) -> Json<Vec<CameraInfo>> {
    let sessions = state.sessions.lock().unwrap();
    let settings = state.settings.lock().unwrap();
    Json(
        state
            .cameras
            .iter()
            .map(|camera| CameraInfo {
                name: camera.name.clone(),
                status: sessions
                    .get(&camera.name.to_ascii_lowercase())
                    .map(|session| session.status.lock().unwrap().clone())
                    .unwrap_or(CameraStatus::Failed("desconectada".into())),
                hls_ready: sessions
                    .get(&camera.name.to_ascii_lowercase())
                    .is_some_and(|session| hls_is_ready(&session.hls_dir)),
                ai_tracking: settings
                    .get(&camera.name)
                    .is_some_and(|saved| saved.ai_tracking),
            })
            .collect(),
    )
}

fn known_camera(state: &AppState, name: &str) -> Result<(), ApiError> {
    if state.cameras.iter().any(|camera| camera.name == name) {
        Ok(())
    } else {
        Err(ApiError::not_found("câmera não encontrada"))
    }
}

async fn get_settings(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> Result<Json<CameraSettings>, ApiError> {
    known_camera(&state, &name)?;
    let settings = state.settings.lock().unwrap();
    Ok(Json(settings.get(&name).cloned().unwrap_or_default()))
}

/// Mescla os campos enviados nas configurações salvas: o painel web manda só
/// `ai_tracking`, o desktop manda tudo.
async fn update_settings(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Json(body): Json<serde_json::Value>,
) -> Result<Json<CameraSettings>, ApiError> {
    known_camera(&state, &name)?;
    let serde_json::Value::Object(patch) = body else {
        return Err(ApiError::bad_request("esperado um objeto JSON"));
    };
    let mut settings = state.settings.lock().unwrap();
    let mut merged = serde_json::to_value(settings.get(&name).cloned().unwrap_or_default())
        .map_err(|error| ApiError::internal(error.to_string()))?;
    merged.as_object_mut().unwrap().extend(patch);
    let updated: CameraSettings = serde_json::from_value(merged)
        .map_err(|error| ApiError::bad_request(format!("configuração inválida: {error}")))?;
    settings.insert(name, updated.clone());
    save_settings(&state.settings_path, &settings)
        .map_err(|error| ApiError::internal(format!("falha ao salvar configurações: {error}")))?;
    Ok(Json(updated))
}

async fn get_ai_status(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    known_camera(&state, &name)?;
    let status = state.ai_status.lock().unwrap();
    Ok(Json(status.get(&name).cloned().unwrap_or(serde_json::json!({}))))
}

async fn put_ai_status(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Json(body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, ApiError> {
    known_camera(&state, &name)?;
    state.ai_status.lock().unwrap().insert(name, body);
    Ok(Json(serde_json::json!({"ok":true})))
}

async fn live_h264(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> Result<Response, ApiError> {
    let session = get_or_start_session(&state, &name)?;
    // Subscribe while holding the bootstrap lock. The worker takes the same
    // lock before publishing a new SPS/PPS-bearing I-frame, so a late viewer
    // receives either the cached decoder configuration or that frame live.
    let bootstrap = session.bootstrap_frame.lock().unwrap();
    let receiver = session.frames.subscribe();
    let initial = bootstrap.clone();
    drop(bootstrap);
    let replay = tokio_stream::iter(
        initial
            .into_iter()
            .map(|frame| Ok::<Bytes, Infallible>(Bytes::from(frame))),
    );
    let live = BroadcastStream::new(receiver).filter_map(|item| match item {
        Ok(frame) => Some(Ok::<Bytes, Infallible>(Bytes::from(frame))),
        Err(_) => None,
    });
    let stream = replay.chain(live);
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "video/h264")
        .header(header::CACHE_CONTROL, "no-store")
        .body(Body::from_stream(stream))
        .map_err(|error| ApiError::internal(error.to_string()))
}

async fn live_audio(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> Result<Response, ApiError> {
    let session = get_or_start_session(&state, &name)?;
    let mut receiver = session.audio.subscribe();
    let first = tokio::time::timeout(Duration::from_secs(8), receiver.recv())
        .await
        .map_err(|_| ApiError::bad_gateway("câmera não entregou áudio em 8 segundos"))?
        .map_err(|_| ApiError::bad_gateway("sessão de áudio encerrada"))?;
    let stream = tokio_stream::once(Ok::<Bytes, Infallible>(Bytes::from(first))).chain(
        BroadcastStream::new(receiver).filter_map(|item| match item {
            Ok(frame) => Some(Ok::<Bytes, Infallible>(Bytes::from(frame))),
            Err(_) => None,
        }),
    );
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "audio/aac")
        .header(header::CACHE_CONTROL, "no-store")
        .body(Body::from_stream(stream))
        .map_err(|error| ApiError::internal(error.to_string()))
}

async fn hls_file(
    State(state): State<AppState>,
    Path((name, file)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    if file != "stream.m3u8"
        && !(file.starts_with("segment-") && file.ends_with(".ts") && !file.contains(['/', '\\']))
    {
        return Err(ApiError::not_found("arquivo HLS não encontrado"));
    }
    let session = get_or_start_session(&state, &name)?;
    let path = session.hls_dir.join(&file);
    if file == "stream.m3u8" {
        // A primeira abertura inclui descoberta PPPP, handshake relay,
        // autenticação TNP e probing do FFmpeg. Em conexões reais esse ciclo
        // pode passar de 15 segundos mesmo quando o stream está saudável.
        let deadline = Instant::now() + Duration::from_secs(45);
        while !hls_is_ready(&session.hls_dir) && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
    let bytes =
        fs::read(path).map_err(|_| ApiError::not_found("arquivo HLS ainda não disponível"))?;
    let content_type = if file.ends_with(".m3u8") {
        "application/vnd.apple.mpegurl"
    } else {
        "video/mp2t"
    };
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CACHE_CONTROL, "no-store")
        .body(Body::from(bytes))
        .map_err(|error| ApiError::internal(error.to_string()))
}

#[derive(Default, Deserialize)]
struct PtzOptions {
    epoch: Option<u64>,
    pulse_ms: Option<u64>,
    /// Ajuste fino da IA (comparação com a foto da posição padrão): aceita
    /// pulsos curtos (20 ms) e não entra no diário.
    #[serde(default)]
    fine: bool,
}

async fn tracking_session(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let session = get_or_start_session(&state, &name)?;
    let epoch = session.control_epoch.fetch_add(1, Ordering::SeqCst) + 1;
    Ok(Json(serde_json::json!({"epoch":epoch})))
}

async fn ptz(
    State(state): State<AppState>,
    Path((name, direction)): Path<(String, String)>,
    Query(options): Query<PtzOptions>,
) -> Result<Json<PtzResult>, ApiError> {
    let parsed = PtzDirection::parse(&direction)
        .ok_or_else(|| ApiError::bad_request("direção deve ser up, down, left, right ou stop"))?;
    let session = get_or_start_session(&state, &name)?;
    let automatic = options.epoch.is_some();
    let epoch = options
        .epoch
        .unwrap_or_else(|| session.control_epoch.fetch_add(1, Ordering::SeqCst) + 1);
    // Qualquer PTZ interrompe um retorno em andamento.
    session.home_run.fetch_add(1, Ordering::SeqCst);
    session.returning.store(false, Ordering::SeqCst);
    let fine = automatic && options.fine;
    send_pulse(session, parsed, epoch, automatic, fine, options.pulse_ms.unwrap_or(150)).await?;
    Ok(Json(PtzResult {
        ok: true,
        direction,
    }))
}

/// Envia um pulso PTZ ao worker; o worker registra o movimento real.
async fn send_pulse(
    session: Arc<CameraSession>,
    parsed: PtzDirection,
    epoch: u64,
    automatic: bool,
    homing: bool,
    pulse_ms: u64,
) -> Result<(), ApiError> {
    tokio::task::spawn_blocking(move || {
        let (reply, response) = std_mpsc::sync_channel(1);
        session
            .commands
            .send(CameraCommand::Ptz {
                direction: parsed,
                epoch,
                automatic,
                pulse_ms,
                homing,
                queued: Instant::now(),
                reply,
            })
            .map_err(|_| ApiError::bad_gateway("sessão da câmera encerrada"))?;
        response
            .recv_timeout(Duration::from_millis(500))
            .map_err(|_| ApiError::bad_gateway("timeout enviando PTZ"))?
            .map_err(ApiError::bad_gateway)?;
        Ok(())
    })
    .await
    .map_err(|error| ApiError::internal(format!("tarefa PTZ falhou: {error}")))?
}

/// Marca a posição atual como posição padrão.
async fn set_home(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let session = get_or_start_session(&state, &name)?;
    session.moves.lock().unwrap().clear();
    let set_at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    let mut settings = state.settings.lock().unwrap();
    settings.entry(name).or_default().home_set_at = set_at;
    save_settings(&state.settings_path, &settings)
        .map_err(|error| ApiError::internal(format!("falha ao salvar configurações: {error}")))?;
    Ok(Json(serde_json::json!({"ok":true,"home_set_at":set_at})))
}

/// Estado do retorno à posição padrão, para a IA saber quando o diário
/// terminou e o ajuste fino pela foto pode começar.
async fn home_status(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let session = get_or_start_session(&state, &name)?;
    Ok(Json(serde_json::json!({
        "returning": session.returning.load(Ordering::SeqCst),
        "pending_moves": session.moves.lock().unwrap().len(),
    })))
}

/// Volta para a posição padrão desfazendo o deslocamento acumulado. Qualquer
/// comando PTZ novo (manual ou da IA) interrompe o retorno. A IA passa o
/// próprio `epoch` para continuar no controle depois do retorno.
async fn go_home(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Query(options): Query<PtzOptions>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let session = get_or_start_session(&state, &name)?;
    let epoch = options
        .epoch
        .unwrap_or_else(|| session.control_epoch.fetch_add(1, Ordering::SeqCst) + 1);
    let run = session.home_run.fetch_add(1, Ordering::SeqCst) + 1;
    session.returning.store(true, Ordering::SeqCst);
    tokio::spawn(async move {
        loop {
            if session.control_epoch.load(Ordering::SeqCst) != epoch
                || session.home_run.load(Ordering::SeqCst) != run
            {
                break;
            }
            let Some((direction, millis)) = session.moves.lock().unwrap().pop() else {
                break;
            };
            if send_pulse(session.clone(), direction.opposite(), epoch, false, true, millis)
                .await
                .is_err()
            {
                session.moves.lock().unwrap().push((direction, millis));
                break;
            }
            // Espera o motor parar de vez antes do próximo movimento.
            tokio::time::sleep(Duration::from_millis(millis + 250)).await;
        }
        if session.home_run.load(Ordering::SeqCst) == run {
            session.returning.store(false, Ordering::SeqCst);
        }
    });
    Ok(Json(serde_json::json!({"epoch":epoch})))
}

#[derive(Serialize)]
struct RecordingInfo {
    file: String,
    bytes: u64,
    modified: u64,
}

async fn list_recordings(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> Result<Json<Vec<RecordingInfo>>, ApiError> {
    let camera = state
        .cameras
        .iter()
        .find(|camera| camera.name.eq_ignore_ascii_case(&name))
        .ok_or_else(|| ApiError::not_found("câmera não encontrada"))?;
    let dir = state
        .record
        .camera_dir(&camera.name)
        .ok_or_else(|| ApiError::not_found("gravação não está ativada"))?;
    let mut recordings: Vec<RecordingInfo> = fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| is_recording_file(path))
        .filter_map(|path| {
            let meta = fs::metadata(&path).ok()?;
            let file = path.file_name()?.to_str()?.to_string();
            let modified = meta
                .modified()
                .ok()
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                .map(|value| value.as_secs())
                .unwrap_or(0);
            Some(RecordingInfo {
                file,
                bytes: meta.len(),
                modified,
            })
        })
        .collect();
    // Mais recentes primeiro.
    recordings.sort_by(|a, b| b.modified.cmp(&a.modified));
    Ok(Json(recordings))
}

async fn recording_file(
    State(state): State<AppState>,
    Path((name, file)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    if !is_safe_recording_name(&file) {
        return Err(ApiError::not_found("gravação não encontrada"));
    }
    let camera = state
        .cameras
        .iter()
        .find(|camera| camera.name.eq_ignore_ascii_case(&name))
        .ok_or_else(|| ApiError::not_found("câmera não encontrada"))?;
    let dir = state
        .record
        .camera_dir(&camera.name)
        .ok_or_else(|| ApiError::not_found("gravação não está ativada"))?;
    let path = dir.join(&file);
    let bytes = fs::read(&path).map_err(|_| ApiError::not_found("gravação não encontrada"))?;
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "video/mp2t")
        .header(
            header::CONTENT_DISPOSITION,
            format!("inline; filename=\"{file}\""),
        )
        .body(Body::from(bytes))
        .map_err(|error| ApiError::internal(error.to_string()))
}

fn get_or_start_session(state: &AppState, name: &str) -> Result<Arc<CameraSession>, ApiError> {
    let camera = state
        .cameras
        .iter()
        .find(|camera| camera.name.eq_ignore_ascii_case(name))
        .cloned()
        .ok_or_else(|| ApiError::not_found("câmera não encontrada"))?;
    let key = camera.name.to_ascii_lowercase();
    let mut sessions = state.sessions.lock().unwrap();
    if let Some(session) = sessions.get(&key)
        && !matches!(*session.status.lock().unwrap(), CameraStatus::Failed(_))
    {
        return Ok(session.clone());
    }
    let session = CameraSession::start(camera, &state.live_dir, state.record.clone());
    sessions.insert(key, session.clone());
    Ok(session)
}

impl CameraSession {
    fn start(camera: Camera, live_dir: &std::path::Path, record: Arc<RecordConfig>) -> Arc<Self> {
        let control_epoch = Arc::new(AtomicU64::new(0));
        let (frames, _) = broadcast::channel(128);
        let (audio, _) = broadcast::channel(256);
        let (commands, command_rx) = std_mpsc::channel();
        let moves = Arc::new(Mutex::new(Vec::new()));
        let status = Arc::new(Mutex::new(CameraStatus::Connecting));
        let bootstrap_frame = Arc::new(Mutex::new(None));
        let hls_dir = live_dir.join(safe_camera_name(&camera.name));
        clean_hls_directory(&hls_dir);
        let session = Arc::new(Self {
            control_epoch: control_epoch.clone(),
            moves: moves.clone(),
            home_run: AtomicU64::new(0),
            returning: AtomicBool::new(false),
            frames: frames.clone(),
            audio: audio.clone(),
            bootstrap_frame: bootstrap_frame.clone(),
            commands,
            status: status.clone(),
            hls_dir: hls_dir.clone(),
        });
        std::thread::Builder::new()
            .name(format!("camera-{}", camera.name))
            .spawn(move || {
                camera_worker(
                    control_epoch,
                    camera,
                    frames,
                    audio,
                    bootstrap_frame,
                    command_rx,
                    &moves,
                    &status,
                    hls_dir,
                    record,
                );
            })
            .expect("não foi possível iniciar worker da câmera");
        session
    }
}

fn camera_worker(
    control_epoch: Arc<AtomicU64>,
    camera: Camera,
    frames: broadcast::Sender<Vec<u8>>,
    audio: broadcast::Sender<Vec<u8>>,
    bootstrap_frame: Arc<Mutex<Option<Vec<u8>>>>,
    commands: std_mpsc::Receiver<CameraCommand>,
    moves: &Mutex<Vec<(PtzDirection, u64)>>,
    status: &Mutex<CameraStatus>,
    hls_dir: PathBuf,
    record: Arc<RecordConfig>,
) {
    let mut retry = Duration::from_secs(1);
    // A LAN session that opens but never shows video would otherwise be
    // chosen forever; the attempt right after one goes through the relay.
    let mut allow_lan = true;
    loop {
        control_epoch.fetch_add(1, Ordering::SeqCst);
        *bootstrap_frame.lock().unwrap() = None;
        *status.lock().unwrap() = CameraStatus::Connecting;
        match connect(&camera, std::mem::replace(&mut allow_lan, true)) {
            Ok((mut transport, decrypt_key, auth)) => {
                retry = Duration::from_secs(1);
                let over_lan = transport
                    .check()
                    .is_ok_and(|session| session.mode == ConnectionMode::Lan);
                eprintln!(
                    "{}: sessão aberta {}",
                    camera.name,
                    if over_lan { "pela LAN" } else { "pelo relay" }
                );
                let result = run_connected(
                    &control_epoch,
                    &mut transport,
                    decrypt_key,
                    &auth,
                    &frames,
                    &audio,
                    &bootstrap_frame,
                    &commands,
                    moves,
                    &hls_dir,
                    &camera.name,
                    &record,
                    status,
                );
                let _ = send_ptz(&mut transport, &auth, PtzDirection::Stop, u16::MAX - 2);
                let _ = send_command(
                    &mut transport,
                    &auth,
                    CMD_STOP_REALTIME,
                    u16::MAX,
                    &stop_realtime_payload(),
                );
                let _ = send_command(&mut transport, &auth, CMD_STOP_AUDIO, u16::MAX - 1, &[0; 8]);
                let _ = transport.close();
                let streamed = matches!(*status.lock().unwrap(), CameraStatus::Streaming);
                allow_lan = !over_lan || streamed;
                let detail = result.err().unwrap_or_else(|| "sessão encerrada".into());
                *status.lock().unwrap() = CameraStatus::Retrying(detail.clone());
                eprintln!("{}: reconectando após {detail}", camera.name);
            }
            Err(error) => {
                *status.lock().unwrap() = CameraStatus::Retrying(error.clone());
                eprintln!("{}: conexão falhou, nova tentativa: {error}", camera.name);
            }
        }
        std::thread::sleep(retry);
        retry = (retry * 2).min(Duration::from_secs(30));
    }
}

fn run_connected(
    control_epoch: &AtomicU64,
    transport: &mut RelayTransport,
    decrypt_key: Option<[u8; 16]>,
    auth: &SessionAuth,
    frames: &broadcast::Sender<Vec<u8>>,
    audio: &broadcast::Sender<Vec<u8>>,
    bootstrap_frame: &Mutex<Option<Vec<u8>>>,
    commands: &std_mpsc::Receiver<CameraCommand>,
    moves: &Mutex<Vec<(PtzDirection, u64)>>,
    hls_dir: &std::path::Path,
    camera_name: &str,
    record: &RecordConfig,
    status: &Mutex<CameraStatus>,
) -> Result<(), String> {
    let mut parsers = HashMap::new();
    let mut audio_parser = AudioParser {
        buffered: Vec::new(),
        decrypt_key,
    };
    let mut waiting_for_live_keyframe = true;
    let mut live_clock = LiveClock::default();
    let mut lagging_since: Option<Instant> = None;
    let mut received = [0u8; 64 * 1024];
    let mut command_number = 3u16;
    let mut guard = ptz::PulseGuard::default();
    // Movimento em curso para o diário da posição padrão (None = parado ou
    // pulso de retorno, que não entra no diário).
    let mut moving: Option<(PtzDirection, Instant)> = None;
    let finish = |moving: &mut Option<(PtzDirection, Instant)>| {
        if let Some((direction, started)) = moving.take() {
            let mut moves = moves.lock().unwrap();
            if moves.len() >= 4096 {
                moves.remove(0);
            }
            moves.push((direction, started.elapsed().as_millis() as u64));
        }
    };
    let mut active_epoch = control_epoch.load(Ordering::SeqCst);
    let mut last_packet = Instant::now();
    let mut audio_active = false;
    let mut hls = HlsSink::start(hls_dir, camera_name, record)?;
    loop {
        let wants_audio = audio.receiver_count() > 0;
        if wants_audio != audio_active {
            send_command(
                transport,
                auth,
                if wants_audio {
                    CMD_START_AUDIO
                } else {
                    CMD_STOP_AUDIO
                },
                command_number,
                &[0; 8],
            )?;
            command_number = command_number.wrapping_add(1);
            audio_active = wants_audio;
        }
        if guard.stop_due(Instant::now()) || active_epoch != control_epoch.load(Ordering::SeqCst) {
            send_ptz(transport, auth, PtzDirection::Stop, command_number)?;
            command_number = command_number.wrapping_add(1);
            finish(&mut moving);
            guard.stopped();
            active_epoch = control_epoch.load(Ordering::SeqCst);
        }
        while let Ok(CameraCommand::Ptz {
            direction,
            epoch,
            automatic,
            pulse_ms,
            homing,
            queued,
            reply,
        }) = commands.try_recv()
        {
            // "outro controle assumiu" é o sinal que o horys-tracker usa para
            // pausar; não mude o texto sem mudar ai/tracker.py.
            if epoch != control_epoch.load(Ordering::SeqCst) {
                let _ = reply.send(Err("PTZ cancelado: outro controle assumiu".into()));
                continue;
            }
            if queued.elapsed() > Duration::from_millis(250) {
                let _ = reply.send(Err("comando PTZ expirado".into()));
                continue;
            }
            if direction.value().is_some()
                && !guard.start(Instant::now(), pulse_ms, automatic, homing)
            {
                let _ = reply.send(Err("limite de frequência PTZ".into()));
                continue;
            }
            if direction.value().is_none() {
                guard.stopped();
            }
            active_epoch = epoch;
            // Repetir a mesma direção (botão segurado) não para o motor:
            // continua o mesmo movimento no diário.
            if moving.is_none_or(|(current, _)| current != direction) {
                finish(&mut moving);
                if direction.value().is_some() && !homing {
                    moving = Some((direction, Instant::now()));
                }
            }
            let result = send_ptz(transport, auth, direction, command_number);
            command_number = command_number.wrapping_add(1);
            let _ = reply.send(result);
        }
        let Some((channel, size)) = transport
            .poll_any(&mut received, Duration::from_millis(20))
            .map_err(|error| error.to_string())?
        else {
            if last_packet.elapsed() > Duration::from_secs(30) {
                return Err("sessão sem dados".into());
            }
            hls.check()?;
            continue;
        };
        last_packet = Instant::now();
        if channel == 1 {
            for frame in audio_parser.push(&received[..size])? {
                if !waiting_for_live_keyframe {
                    let _ = audio.send(frame.bytes);
                }
            }
        } else if matches!(channel, 2 | 3) {
            let parser = parsers
                .entry(channel)
                .or_insert_with(|| VideoParser::new(decrypt_key));
            for frame in parser.push(&received[..size])? {
                if !live_clock.accept(frame.timestamp, Instant::now()) {
                    // Reconectar via P2P leva vários segundos; antes disso,
                    // descarta o atraso e retoma no próximo quadro-chave.
                    let since = *lagging_since.get_or_insert_with(Instant::now);
                    if since.elapsed() > Duration::from_secs(15) {
                        return Err("stream com atraso por mais de 15s; reconectando".into());
                    }
                    waiting_for_live_keyframe = true;
                    continue;
                }
                lagging_since = None;
                if waiting_for_live_keyframe {
                    if !frame.is_i_frame {
                        continue;
                    }
                    waiting_for_live_keyframe = false;
                    // A relay session can be established even when the camera
                    // never sends media.  Only advertise `streaming` once a
                    // decodable keyframe has actually arrived.
                    *status.lock().unwrap() = CameraStatus::Streaming;
                }
                if frame.is_i_frame && contains_h264_parameter_sets(&frame.bytes) {
                    *bootstrap_frame.lock().unwrap() = Some(frame.bytes.clone());
                }
                let _ = frames.send(frame.bytes);
            }
        }
        hls.check()?;
    }
}

struct HlsSink {
    child: Child,
}

impl HlsSink {
    fn start(
        directory: &std::path::Path,
        camera_name: &str,
        record: &RecordConfig,
    ) -> Result<Self, String> {
        fs::create_dir_all(directory).map_err(|error| error.to_string())?;
        clean_hls_directory(directory);
        let playlist = directory.join("stream.m3u8");
        let segments = directory.join("segment-%06d.ts");
        let input = format!(
            "http://127.0.0.1:8790/cameras/{}/live.h264",
            percent_encode(camera_name)
        );

        // A gravação sai por stdout e é escrita por `RecordWriter`, que segue
        // no mesmo arquivo quando o FFmpeg é reiniciado após uma queda.
        let record_writer = match record.camera_dir(camera_name) {
            Some(dir) => {
                fs::create_dir_all(&dir).map_err(|error| {
                    format!("não foi possível criar pasta de gravação: {error}")
                })?;
                Some(RecordWriter::new(
                    dir,
                    safe_camera_name(camera_name),
                    record.segment_seconds,
                ))
            }
            None => None,
        };

        let args = build_ffmpeg_args(&input, &playlist, &segments, record_writer.is_some());
        let mut command = Command::new(ffmpeg_path());
        command
            .args(&args)
            .stdin(Stdio::null())
            .stdout(if record_writer.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stderr(Stdio::inherit());
        hide_process_window(&mut command);
        let mut child = command
            .spawn()
            .map_err(|error| format!("não foi possível iniciar FFmpeg: {error}"))?;
        if let (Some(writer), Some(stdout)) = (record_writer, child.stdout.take()) {
            spawn_record_writer(stdout, writer);
        }
        Ok(Self { child })
    }

    fn check(&mut self) -> Result<(), String> {
        if let Some(status) = self.child.try_wait().map_err(|error| error.to_string())? {
            return Err(format!("FFmpeg HLS encerrou com {status}"));
        }
        Ok(())
    }
}

/// Escreve a gravação de uma câmera em arquivos MPEG-TS, um por janela de
/// `segment_seconds`. TS pode ser concatenado byte a byte, então cada novo
/// FFmpeg continua o arquivo da janela atual em vez de criar outro.
struct RecordWriter {
    dir: PathBuf,
    stem: String,
    segment_seconds: u64,
    window: Option<u64>,
    file: Option<fs::File>,
}

impl RecordWriter {
    fn new(dir: PathBuf, stem: String, segment_seconds: u64) -> Self {
        Self {
            dir,
            stem,
            segment_seconds: segment_seconds.max(1),
            window: None,
            file: None,
        }
    }

    fn write(&mut self, chunk: &[u8]) {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        self.write_at(now, chunk);
    }

    fn write_at(&mut self, now: u64, chunk: &[u8]) {
        let window = now / self.segment_seconds;
        if self.window != Some(window) {
            self.open(window);
        }
        if let Some(file) = self.file.as_mut() {
            if let Err(error) = std::io::Write::write_all(file, chunk) {
                eprintln!("gravação: falha ao escrever {}: {error}", self.stem);
                self.file = None;
            }
        }
    }

    fn open(&mut self, window: u64) {
        self.window = Some(window);
        self.file = None;
        let start = (window * self.segment_seconds) as i64;
        let Some(started) = chrono::TimeZone::timestamp_opt(&chrono::Local, start, 0).single()
        else {
            return;
        };
        let path = self.dir.join(format!(
            "{}-{}.ts",
            self.stem,
            started.format("%Y%m%d-%H%M%S")
        ));
        match fs::OpenOptions::new().create(true).append(true).open(&path) {
            Ok(file) => {
                println!("gravação: {}", path.display());
                self.file = Some(file);
            }
            Err(error) => eprintln!("gravação: não foi possível abrir {}: {error}", path.display()),
        }
    }
}

/// Copia a saída de gravação do FFmpeg para `RecordWriter` numa thread própria.
/// Mesmo sem conseguir gravar, a thread continua lendo, para o FFmpeg nunca
/// travar com o pipe cheio e derrubar também o HLS ao vivo.
fn spawn_record_writer(mut stdout: std::process::ChildStdout, mut writer: RecordWriter) {
    std::thread::Builder::new()
        .name("record-writer".into())
        .spawn(move || {
            let mut buffer = vec![0u8; 64 * 1024];
            loop {
                match std::io::Read::read(&mut stdout, &mut buffer) {
                    Ok(0) | Err(_) => break,
                    Ok(read) => writer.write(&buffer[..read]),
                }
            }
        })
        .expect("não foi possível iniciar a gravação");
}

/// Monta os argumentos do FFmpeg: sempre produz HLS ao vivo e, quando
/// `record`, adiciona uma segunda saída em MPEG-TS por cópia (sem recodificar)
/// enviada para stdout.
fn build_ffmpeg_args(
    input: &str,
    playlist: &FsPath,
    hls_segments: &FsPath,
    record: bool,
) -> Vec<OsString> {
    let mut args: Vec<OsString> = Vec::new();
    let common_input = [
        "-hide_banner",
        "-loglevel",
        "warning",
        "-use_wallclock_as_timestamps",
        "1",
        "-fflags",
        "+genpts+discardcorrupt",
        "-f",
        "h264",
        "-i",
        input,
    ];
    args.extend(common_input.iter().map(OsString::from));

    // Saída 1: HLS ao vivo para visualização imediata.
    let hls_output = [
        "-map",
        "0:v:0",
        "-an",
        "-c:v",
        "copy",
        "-f",
        "hls",
        "-hls_time",
        "1",
        "-hls_list_size",
        "6",
        "-hls_flags",
        "delete_segments+omit_endlist+independent_segments+temp_file",
        "-hls_segment_filename",
    ];
    args.extend(hls_output.iter().map(OsString::from));
    args.push(hls_segments.as_os_str().to_os_string());
    args.push(playlist.as_os_str().to_os_string());

    // Saída 2 (opcional): gravação contínua em segmentos MP4.
    if record {
        let record_output = ["-map", "0:v:0", "-an", "-c:v", "copy", "-f", "mpegts", "pipe:1"];
        args.extend(record_output.iter().map(OsString::from));
    }

    args
}

fn clean_hls_directory(directory: &std::path::Path) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if matches!(
            path.extension().and_then(|value| value.to_str()),
            Some("m3u8" | "ts" | "tmp")
        ) {
            let _ = fs::remove_file(path);
        }
    }
}

fn hls_is_ready(directory: &std::path::Path) -> bool {
    let playlist = directory.join("stream.m3u8");
    let Ok(contents) = fs::read_to_string(playlist) else {
        return false;
    };
    contents
        .lines()
        .filter(|line| line.ends_with(".ts"))
        .any(|segment| {
            fs::metadata(directory.join(segment)).is_ok_and(|metadata| metadata.len() > 0)
        })
}

impl Drop for HlsSink {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Um arquivo `.ts` gravado fica na pasta da câmera, separado dos segmentos HLS.
fn is_recording_file(path: &FsPath) -> bool {
    path.extension().and_then(|value| value.to_str()) == Some("ts")
}

/// Nome de arquivo seguro para servir pela API: sem separadores de caminho e
/// terminando em `.ts`.
fn is_safe_recording_name(name: &str) -> bool {
    !name.is_empty()
        && name.ends_with(".ts")
        && !name.contains(['/', '\\'])
        && name != ".."
        && !name.contains('\0')
}

/// Decide se um arquivo gravado deve ser apagado pela política de retenção.
fn is_expired(modified: SystemTime, now: SystemTime, retention: Duration) -> bool {
    now.duration_since(modified)
        .map(|age| age > retention)
        .unwrap_or(false)
}

/// Lista as gravações expiradas de uma pasta de câmera.
fn expired_recordings(dir: &FsPath, now: SystemTime, retention: Duration) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| is_recording_file(path))
        .filter(|path| {
            fs::metadata(path)
                .and_then(|meta| meta.modified())
                .map(|modified| is_expired(modified, now, retention))
                .unwrap_or(false)
        })
        .collect()
}

/// Thread de retenção: periodicamente apaga gravações mais antigas que o limite
/// configurado, em todas as pastas de câmera. Nada acontece quando a retenção é
/// zero (manter tudo) ou quando a gravação está desativada.
fn spawn_retention_sweeper(cameras: Arc<Vec<Camera>>, record: Arc<RecordConfig>) {
    if record.dir.is_none() || record.retention_hours == 0 {
        return;
    }
    std::thread::Builder::new()
        .name("retention-sweeper".into())
        .spawn(move || {
            let retention = Duration::from_secs(record.retention_hours * 3600);
            loop {
                let now = SystemTime::now();
                for camera in cameras.iter() {
                    if let Some(dir) = record.camera_dir(&camera.name) {
                        for path in expired_recordings(&dir, now, retention) {
                            if fs::remove_file(&path).is_ok() {
                                println!("retenção: removido {}", path.display());
                            }
                        }
                    }
                }
                std::thread::sleep(Duration::from_secs(600));
            }
        })
        .expect("não foi possível iniciar a varredura de retenção");
}

#[cfg(windows)]
fn hide_process_window(command: &mut Command) {
    use std::os::windows::process::CommandExt;
    command.creation_flags(0x0800_0000);
}

#[cfg(not(windows))]
fn hide_process_window(_: &mut Command) {}

fn safe_camera_name(name: &str) -> String {
    let value: String = name
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() {
                character.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    value.trim_matches('-').to_string()
}

fn percent_encode(value: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut encoded = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(byte as char);
        } else {
            encoded.push('%');
            encoded.push(HEX[(byte >> 4) as usize] as char);
            encoded.push(HEX[(byte & 0x0f) as usize] as char);
        }
    }
    encoded
}

fn ffmpeg_path() -> PathBuf {
    if let Some(path) = env::var_os("HORYS_FFMPEG") {
        return path.into();
    }
    #[cfg(windows)]
    {
        let native =
            PathBuf::from(r"C:\ProgramData\chocolatey\lib\ffmpeg\tools\ffmpeg\bin\ffmpeg.exe");
        if native.is_file() {
            return native;
        }
    }
    PathBuf::from("ffmpeg")
}

struct SessionAuth {
    view_password: String,
    encrypted: bool,
    nonce_prefix: String,
}

fn connect(
    camera: &Camera,
    allow_lan: bool,
) -> Result<(RelayTransport, Option<[u8; 16]>, SessionAuth), String> {
    let connect_key = camera.license.split(':').next().unwrap_or(&camera.license);
    let mut transport = RelayTransport::with_server_string(connect_key, &camera.init_string)
        .map_err(|error| error.to_string())?;
    if allow_lan {
        transport = transport.with_lan_discovery();
    }
    transport
        .connect(&camera.p2pid)
        .map_err(|error| error.to_string())?;
    let auth = SessionAuth {
        view_password: camera.view_password.clone(),
        encrypted: camera.p2p_encrypt,
        nonce_prefix: nonce_prefix(),
    };
    send_command(
        &mut transport,
        &auth,
        CMD_START_REALTIME,
        1,
        &start_realtime_payload(1),
    )?;
    let decrypt_key = if camera.p2p_encrypt {
        Some(
            format!("{}0", camera.view_password)
                .into_bytes()
                .try_into()
                .map_err(|_| "senha de vídeo não produz chave AES-128")?,
        )
    } else {
        None
    };
    Ok((transport, decrypt_key, auth))
}

fn send_ptz(
    transport: &mut dyn Transport,
    auth: &SessionAuth,
    direction: PtzDirection,
    command_number: u16,
) -> Result<(), String> {
    if let Some(value) = direction.value() {
        send_command(
            transport,
            auth,
            CMD_PTZ_DIRECTION,
            command_number,
            &ptz_direction_payload(value),
        )
    } else {
        send_command(
            transport,
            auth,
            CMD_PTZ_STOP,
            command_number,
            &ptz_stop_payload(),
        )
    }
}

fn send_command(
    transport: &mut dyn Transport,
    auth: &SessionAuth,
    command: u16,
    command_number: u16,
    payload: &[u8],
) -> Result<(), String> {
    // TNP authenticates each IOCTRL independently. Reusing the nonce/HMAC
    // accepted for START_REALTIME causes later commands (including audio and
    // PTZ) to be rejected with auth_result=2.
    let account = if auth.encrypted {
        auth.next_account()
    } else {
        "admin".into()
    };
    let password = if auth.encrypted {
        password_hmac(&account, &auth.view_password)
    } else {
        auth.view_password.clone()
    };
    let header = IoCtrlHeader::new(
        command,
        command_number,
        payload.len() as u16,
        &account,
        &password,
    )
    .map_err(|error| error.to_string())?;
    transport
        .write(0, &encode_command(2, &header, payload))
        .map_err(|error| error.to_string())?;
    Ok(())
}

struct VideoParser {
    buffered: Vec<u8>,
    decrypt_key: Option<[u8; 16]>,
}

#[derive(Default)]
struct AudioParser {
    buffered: Vec<u8>,
    decrypt_key: Option<[u8; 16]>,
}

struct AudioFrame {
    bytes: Vec<u8>,
}

impl AudioParser {
    fn push(&mut self, bytes: &[u8]) -> Result<Vec<AudioFrame>, String> {
        self.buffered.extend_from_slice(bytes);
        let mut frames = Vec::new();
        while self.buffered.len() >= TNP_HEADER_LEN {
            let header = TnpHeader::decode(&self.buffered[..TNP_HEADER_LEN])
                .map_err(|error| error.to_string())?;
            let packet_size = TNP_HEADER_LEN + header.data_size as usize;
            if packet_size > 1024 * 1024 {
                return Err("pacote de áudio TNP excede 1 MiB".into());
            }
            if self.buffered.len() < packet_size {
                break;
            }
            let body = self.buffered[TNP_HEADER_LEN..packet_size].to_vec();
            self.buffered.drain(..packet_size);
            // Frames de mídia TNP carregam um AVFrameHead de 24 bytes antes
            // do payload AAC, assim como o vídeo.
            if header.io_type == 2 && body.len() > 24 {
                let mut bytes = body[24..].to_vec();
                if header.version >= 2 {
                    if let Some(key) = &self.decrypt_key {
                        decrypt_audio(&mut bytes, key).map_err(|error| error.to_string())?;
                    }
                }
                frames.push(AudioFrame { bytes });
            }
        }
        Ok(frames)
    }
}

struct VideoFrame {
    bytes: Vec<u8>,
    is_i_frame: bool,
    timestamp: u32,
}

impl VideoParser {
    fn new(decrypt_key: Option<[u8; 16]>) -> Self {
        Self {
            buffered: Vec::new(),
            decrypt_key,
        }
    }

    fn push(&mut self, bytes: &[u8]) -> Result<Vec<VideoFrame>, String> {
        self.buffered.extend_from_slice(bytes);
        let mut frames = Vec::new();
        while self.buffered.len() >= TNP_HEADER_LEN {
            let header = TnpHeader::decode(&self.buffered[..TNP_HEADER_LEN])
                .map_err(|error| error.to_string())?;
            let packet_size = TNP_HEADER_LEN + header.data_size as usize;
            if packet_size > 8 * 1024 * 1024 {
                return Err("pacote TNP excede 8 MiB".into());
            }
            if self.buffered.len() < packet_size {
                break;
            }
            let mut body = self.buffered[TNP_HEADER_LEN..packet_size].to_vec();
            self.buffered.drain(..packet_size);
            if header.io_type != 1 || body.len() <= 24 {
                continue;
            }
            let is_i_frame = body[2] & 1 == 1;
            let timestamp = u32::from_be_bytes(body[12..16].try_into().unwrap());
            let frame = &mut body[24..];
            if is_i_frame && let Some(key) = self.decrypt_key {
                decrypt_iframe(frame, &key).map_err(|error| error.to_string())?;
            }
            frames.push(VideoFrame {
                bytes: frame.to_vec(),
                is_i_frame,
                timestamp,
            });
        }
        Ok(frames)
    }
}

#[derive(Default)]
struct LiveClock {
    anchor: Option<(u32, Instant)>,
    best_lag: f64,
}

impl LiveClock {
    fn accept(&mut self, timestamp: u32, now: Instant) -> bool {
        if timestamp == 0 {
            return true;
        }
        let Some((first, start)) = self.anchor else {
            self.anchor = Some((timestamp, now));
            return true;
        };
        let media_seconds = timestamp as i64 - first as i64;
        let elapsed = now.duration_since(start).as_secs_f64();
        // A changed device clock cannot be used as an absolute latency meter.
        if (media_seconds as f64 - elapsed).abs() > 3600.0 {
            self.anchor = Some((timestamp, now));
            self.best_lag = 0.0;
            return true;
        }
        let lag = elapsed - media_seconds as f64;
        self.best_lag = self.best_lag.min(lag);
        lag - self.best_lag <= 2.0
    }
}

fn contains_h264_parameter_sets(bytes: &[u8]) -> bool {
    let mut has_sps = false;
    let mut has_pps = false;
    let mut index = 0;
    while index + 4 <= bytes.len() {
        let prefix = if bytes[index..].starts_with(&[0, 0, 0, 1]) {
            4
        } else if bytes[index..].starts_with(&[0, 0, 1]) {
            3
        } else {
            index += 1;
            continue;
        };
        if let Some(header) = bytes.get(index + prefix) {
            match header & 0x1f {
                7 => has_sps = true,
                8 => has_pps = true,
                _ => {}
            }
        }
        if has_sps && has_pps {
            return true;
        }
        index += prefix + 1;
    }
    false
}

#[derive(Debug)]
struct ApiError {
    status: StatusCode,
    message: String,
}

impl ApiError {
    fn bad_request(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            message: message.into(),
        }
    }
    fn not_found(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::NOT_FOUND,
            message: message.into(),
        }
    }
    fn bad_gateway(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_GATEWAY,
            message: message.into(),
        }
    }
    fn internal(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: message.into(),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, self.message).into_response()
    }
}

impl SessionAuth {
    fn next_account(&self) -> String {
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
        format!("{}{:08x}", self.nonce_prefix, sequence & 0xffff_ffff)
    }
}

fn nonce_prefix() -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    format!("N{:06x}", millis & 0xff_ffff)
}

fn load_cameras(path: PathBuf) -> Result<Vec<Camera>, Box<dyn std::error::Error>> {
    let bytes = fs::read(path)?;
    let json = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes);
    Ok(serde_json::from_slice::<CameraConfig>(json)?.devices)
}

fn app(state: AppState) -> Router {
    Router::new()
        .route("/", get(index))
        .route("/app.js", get(app_js))
        .route("/styles.css", get(styles_css))
        .route("/hls.min.js", get(hls_js))
        .route("/health", get(health))
        .route("/api/cameras", get(cameras))
        .route("/cameras/{name}/live.h264", get(live_h264))
        .route("/cameras/{name}/audio.aac", get(live_audio))
        .route("/cameras/{name}/tracking", post(tracking_session))
        .route("/cameras/{name}/hls/{file}", get(hls_file))
        .route("/cameras/{name}/settings", get(get_settings).put(update_settings))
        .route("/cameras/{name}/ai/status", get(get_ai_status).put(put_ai_status))
        .route("/cameras/{name}/recordings", get(list_recordings))
        .route("/cameras/{name}/recordings/{file}", get(recording_file))
        .route("/cameras/{name}/ptz/{direction}", post(ptz))
        .route("/cameras/{name}/home", get(home_status).post(set_home))
        .route("/cameras/{name}/home/return", post(go_home))
        .with_state(state)
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let config_path = env::var_os("HORYS_CAMERA_CONFIG")
        .map(PathBuf::from)
        .or_else(|| user_home().map(|home| home.join(".horys-camera").join("yi-devices.json")))
        .unwrap_or_else(|| PathBuf::from("yi-devices.json"));
    if !config_path.is_file() {
        return Err(format!(
            "configuração de câmeras não encontrada em {} (defina HORYS_CAMERA_CONFIG)",
            config_path.display()
        )
        .into());
    }
    let settings_path = Arc::new(
        env::var_os("HORYS_SETTINGS_FILE")
            .map(PathBuf::from)
            .unwrap_or_else(|| config_path.with_file_name("horys-settings.json")),
    );
    let settings = Arc::new(Mutex::new(load_settings(&settings_path)));
    let cameras = Arc::new(load_cameras(config_path)?);
    let record = Arc::new(RecordConfig::from_env());
    match record.dir.as_ref() {
        Some(dir) => println!(
            "gravação ativa em {} (segmentos de {}s, retenção {})",
            dir.display(),
            record.segment_seconds,
            if record.retention_hours == 0 {
                "ilimitada".to_string()
            } else {
                format!("{} h", record.retention_hours)
            }
        ),
        None => println!("gravação desativada (defina HORYS_RECORD_DIR para gravar em disco)"),
    }
    spawn_retention_sweeper(cameras.clone(), record.clone());
    let state = AppState {
        cameras,
        sessions: Arc::new(Mutex::new(HashMap::new())),
        live_dir: Arc::new(
            env::var_os("HORYS_LIVE_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../live")),
        ),
        record,
        settings,
        settings_path,
        ai_status: Arc::default(),
    };
    // Host de bind configurável: 127.0.0.1 (padrão, só local) ou 0.0.0.0 para
    // acesso pela rede (Ubuntu Server / app desktop remoto). A porta é fixa em
    // 8790 porque a saída HLS do FFmpeg consome o stream por 127.0.0.1:8790.
    let bind_host = env::var("HORYS_BIND_HOST").unwrap_or_else(|_| "127.0.0.1".to_string());
    let host: IpAddr = bind_host.parse().unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST));
    let address = SocketAddr::new(host, 8790);
    let listener = tokio::net::TcpListener::bind(address).await?;
    println!("horys-server ouvindo em http://{address}  (painel em /)");

    // Inicia todas as câmeras automaticamente, sem esperar um espectador. Isso
    // garante gravação 24 h (Ubuntu headless) e faz o painel já abrir com as
    // câmeras conectando. Pequeno atraso para o servidor começar a aceitar as
    // conexões HTTP que o FFmpeg usa para ler o stream ao vivo.
    {
        let state = state.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(1500)).await;
            for camera in state.cameras.iter() {
                if let Err(error) = get_or_start_session(&state, &camera.name) {
                    eprintln!(
                        "{}: não foi possível iniciar sessão: {}",
                        camera.name, error.message
                    );
                }
                // Space out the discovery requests of multiple cameras.
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        });
    }

    axum::serve(listener, app(state)).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn p_frames_are_not_discarded_by_independent_channel_parser() {
        let mut body = vec![0; 24];
        body.extend_from_slice(&[0, 0, 0, 1, 0x41, 1, 2]);
        let header = TnpHeader {
            version: 2,
            io_type: 1,
            reserved: [0, 0],
            data_size: body.len() as u32,
        };
        let mut packet = header.encode().to_vec();
        packet.extend_from_slice(&body);
        let mut parser = VideoParser::new(None);
        assert!(parser.push(&packet[..12]).unwrap().is_empty());
        let frames = parser.push(&packet[12..]).unwrap();
        assert_eq!(frames.len(), 1);
        assert!(!frames[0].is_i_frame);
    }

    #[test]
    fn latency_detection_tolerates_clock_offset_but_detects_growing_queue() {
        let t = Instant::now();
        let mut clock = LiveClock::default();
        assert!(clock.accept(1_000_000_000, t));
        assert!(clock.accept(1_000_000_001, t + Duration::from_secs(1)));
        assert!(!clock.accept(1_000_000_002, t + Duration::from_secs(5)));
    }

    #[tokio::test]
    async fn health_payload_is_stable() {
        let Json(value) = health().await;
        assert_eq!(value.status, "ok");
        assert_eq!(value.service, "horys-server");
    }

    #[test]
    fn ptz_directions_match_camera_values() {
        assert_eq!(PtzDirection::parse("up").unwrap().value(), Some(1));
        assert_eq!(PtzDirection::parse("down").unwrap().value(), Some(2));
        assert_eq!(PtzDirection::parse("left").unwrap().value(), Some(3));
        assert_eq!(PtzDirection::parse("right").unwrap().value(), Some(4));
        assert_eq!(PtzDirection::parse("stop").unwrap().value(), None);
        assert!(PtzDirection::parse("invalid").is_none());
    }

    #[test]
    fn camera_names_are_safe_for_urls_and_directories() {
        assert_eq!(safe_camera_name("Escritório"), "escrit-rio");
        assert_eq!(percent_encode("Escritório"), "Escrit%C3%B3rio");
    }

    #[test]
    fn ffmpeg_args_omit_recording_when_disabled() {
        let args = build_ffmpeg_args(
            "http://127.0.0.1:8790/cameras/Quintal/live.h264",
            FsPath::new("live/quintal/stream.m3u8"),
            FsPath::new("live/quintal/segment-%06d.ts"),
            false,
        );
        assert!(args.iter().any(|a| a == "hls"));
        assert!(!args.iter().any(|a| a == "mpegts"));
    }

    #[test]
    fn ffmpeg_args_add_recording_output_when_enabled() {
        let args = build_ffmpeg_args(
            "http://127.0.0.1:8790/cameras/Quintal/live.h264",
            FsPath::new("live/quintal/stream.m3u8"),
            FsPath::new("live/quintal/segment-%06d.ts"),
            true,
        );
        // Gravação vai para stdout em MPEG-TS, sem recodificar.
        assert!(args.iter().any(|a| a == "mpegts"));
        assert!(args.iter().any(|a| a == "pipe:1"));
        // Mantém a saída HLS ao vivo além da gravação.
        assert!(args.iter().any(|a| a == "hls"));
    }

    #[test]
    fn record_writer_keeps_one_file_per_window() {
        let dir = std::env::temp_dir().join(format!("horys-rec-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let mut writer = RecordWriter::new(dir.clone(), "quintal".into(), 3600);
        let now = 1_728_000_000;
        writer.write_at(now, b"primeiro ");
        // Simula reinício do FFmpeg na mesma janela: o escritor reabre o mesmo
        // arquivo e continua do ponto em que parou.
        writer = RecordWriter::new(dir.clone(), "quintal".into(), 3600);
        writer.write_at(now + 60, b"segundo");
        let files: Vec<_> = fs::read_dir(&dir).unwrap().flatten().collect();
        assert_eq!(files.len(), 1);
        assert_eq!(fs::read(files[0].path()).unwrap(), b"primeiro segundo");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn recording_names_reject_path_traversal() {
        assert!(is_safe_recording_name("quintal-20261024-120000.ts"));
        assert!(!is_safe_recording_name("../secrets.ts"));
        assert!(!is_safe_recording_name("sub/dir.ts"));
        assert!(!is_safe_recording_name("sub\\dir.ts"));
        assert!(!is_safe_recording_name("quintal.mp4"));
        assert!(!is_safe_recording_name("stream.m3u8"));
        assert!(!is_safe_recording_name(".."));
        assert!(!is_safe_recording_name(""));
    }

    #[test]
    fn retention_expires_only_old_files() {
        let now = UNIX_EPOCH + Duration::from_secs(1_000_000);
        let retention = Duration::from_secs(3600);
        let fresh = now - Duration::from_secs(60);
        let old = now - Duration::from_secs(7200);
        assert!(!is_expired(fresh, now, retention));
        assert!(is_expired(old, now, retention));
        // Timestamp no futuro nunca é considerado expirado.
        assert!(!is_expired(now + Duration::from_secs(60), now, retention));
    }

    #[test]
    fn record_config_disabled_without_env_dir() {
        let config = RecordConfig {
            dir: None,
            segment_seconds: 3600,
            retention_hours: 0,
        };
        assert!(config.camera_dir("Quintal").is_none());
    }

    #[test]
    fn record_config_builds_camera_dir() {
        let config = RecordConfig {
            dir: Some(PathBuf::from("/data/rec")),
            segment_seconds: 3600,
            retention_hours: 24,
        };
        assert_eq!(
            config.camera_dir("Escritório"),
            Some(PathBuf::from("/data/rec/escrit-rio"))
        );
    }

    #[test]
    fn detects_sps_and_pps_in_annex_b_frames() {
        assert!(contains_h264_parameter_sets(&[
            0, 0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x68, 3, 4,
        ]));
        assert!(!contains_h264_parameter_sets(&[0, 0, 0, 1, 0x65, 1, 2, 3,]));
        assert!(!contains_h264_parameter_sets(&[0, 0, 1, 0x67, 1, 2, 3,]));
    }
}
