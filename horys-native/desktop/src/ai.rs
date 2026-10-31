//! Cliente da IA de acompanhamento. A IA roda no servidor Linux
//! (ai/tracker.py); aqui só gravamos a configuração e lemos o status pela API.
use serde::{Deserialize, Serialize};
use std::{
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, Sender},
    },
    time::{Duration, Instant},
};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub zones: Vec<[f32; 4]>,
    pub schedule_enabled: bool,
    pub start_hour: u8,
    pub end_hour: u8,
    pub pulse_ms: u64,
    pub invert_x: bool,
    pub invert_y: bool,
    pub largest: bool,
    /// Posição atual marcada como padrão; ao perder a pessoa, volta para ela.
    pub return_home: bool,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            zones: Vec::new(),
            schedule_enabled: false,
            start_hour: 8,
            end_hour: 18,
            pulse_ms: 120,
            invert_x: false,
            invert_y: false,
            largest: false,
            return_home: false,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct Track {
    pub id: u64,
    pub bbox: [f32; 4],
}

/// O que o horys-tracker publicou por último em `/ai/status`.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Status {
    pub text: String,
    pub tracks: Vec<Track>,
    pub target: Option<u64>,
    pub updated: f64,
}

/// Configuração salva no servidor (`/settings`).
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Remote {
    pub ai_tracking: bool,
    #[serde(flatten)]
    pub config: Config,
}

pub struct View {
    pub enabled: bool,
    pub tracks: Vec<Track>,
    pub target: Option<u64>,
    pub status: String,
    /// Quando o `updated` do status mudou pela última vez; parado = tracker fora.
    last_update: (f64, Instant),
    pub editing_zone: bool,
    pub zone_start: Option<[f32; 2]>,
}
impl Default for View {
    fn default() -> Self {
        Self {
            enabled: false,
            tracks: Vec::new(),
            target: None,
            status: "IA desligada".into(),
            last_update: (0.0, Instant::now()),
            editing_zone: false,
            zone_start: None,
        }
    }
}
impl View {
    pub fn apply(&mut self, enabled: bool, status: Option<Status>) {
        self.enabled = enabled;
        let status = status.unwrap_or_default();
        if status.updated != self.last_update.0 {
            self.last_update = (status.updated, Instant::now());
        }
        let fresh = self.last_update.1.elapsed() < Duration::from_secs(3);
        if !enabled {
            self.tracks.clear();
            self.target = None;
            self.status = "IA desligada".into();
        } else if !fresh {
            self.tracks.clear();
            self.target = None;
            self.status = "IA do servidor sem resposta (horys-tracker parado?)".into();
        } else {
            self.tracks = status.tracks;
            self.target = status.target;
            self.status = status.text;
        }
    }
}

/// Uma thread só, em ordem: primeiro envia as alterações pendentes, depois lê
/// configuração e status. Assim uma leitura nunca desfaz uma gravação.
pub struct Sync {
    names: Arc<Mutex<Vec<String>>>,
    push: Sender<(String, serde_json::Value)>,
    pub latest: Receiver<(String, Remote, Option<Status>)>,
}
impl Sync {
    pub fn new(repaint: impl Fn() + Send + 'static) -> Self {
        let names = Arc::new(Mutex::new(Vec::<String>::new()));
        let (push, pending) = mpsc::channel::<(String, serde_json::Value)>();
        let (tx, latest) = mpsc::channel();
        let shared = names.clone();
        std::thread::spawn(move || {
            loop {
                while let Ok((camera, body)) = pending.try_recv() {
                    let _ = minreq::put(camera_url(&camera, "settings"))
                        .with_header("Content-Type", "application/json")
                        .with_body(body.to_string())
                        .with_timeout(2)
                        .send();
                }
                let list = shared.lock().unwrap().clone();
                for camera in list {
                    let Some(remote) = get::<Remote>(&camera_url(&camera, "settings")) else {
                        continue;
                    };
                    let status = remote
                        .ai_tracking
                        .then(|| get::<Status>(&camera_url(&camera, "ai/status")))
                        .flatten();
                    if tx.send((camera, remote, status)).is_err() {
                        return;
                    }
                }
                repaint();
                std::thread::sleep(Duration::from_millis(300));
            }
        });
        Self {
            names,
            push,
            latest,
        }
    }
    pub fn set_cameras(&self, names: &[String]) {
        *self.names.lock().unwrap() = names.to_vec();
    }
    pub fn set_enabled(&self, camera: &str, enabled: bool) {
        let _ = self
            .push
            .send((camera.into(), serde_json::json!({ "ai_tracking": enabled })));
    }
    pub fn save_config(&self, camera: &str, config: &Config) {
        if let Ok(body) = serde_json::to_value(config) {
            let _ = self.push.send((camera.into(), body));
        }
    }
}

fn camera_url(camera: &str, path: &str) -> String {
    format!(
        "{}/cameras/{}/{}",
        super::api(),
        super::percent_encode(camera),
        path
    )
}

fn get<T: for<'de> Deserialize<'de>>(url: &str) -> Option<T> {
    let response = minreq::get(url).with_timeout(1).send().ok()?;
    (response.status_code == 200)
        .then(|| serde_json::from_slice(response.as_bytes()).ok())
        .flatten()
}

/// Pede ao servidor para voltar à posição padrão.
pub fn return_home(camera: &str) {
    let url = camera_url(camera, "home/return");
    std::thread::spawn(move || {
        let _ = minreq::post(url).with_timeout(2).send();
    });
}

/// Fila HTTP única e ordenada para o PTZ manual. Um comando manual troca o
/// epoch no servidor, e a IA de lá pausa por conta própria.
pub struct PtzClient {
    tx: mpsc::Sender<(String, String, u64, Instant)>,
}
impl PtzClient {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel::<(String, String, u64, Instant)>();
        std::thread::spawn(move || {
            while let Ok((camera, direction, millis, queued)) = rx.recv() {
                if queued.elapsed() > Duration::from_millis(250) && direction != "stop" {
                    continue;
                }
                let url = format!(
                    "{}?pulse_ms={}",
                    camera_url(&camera, &format!("ptz/{direction}")),
                    millis
                );
                let _ = minreq::post(url).with_timeout(1).send();
            }
        });
        Self { tx }
    }
    pub fn send(&self, camera: &str, direction: &str, millis: u64) {
        let _ = self
            .tx
            .send((camera.into(), direction.into(), millis, Instant::now()));
    }
}
