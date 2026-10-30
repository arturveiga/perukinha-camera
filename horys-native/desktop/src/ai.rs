use serde::{Deserialize, Serialize};
use std::{
    io::{BufRead, BufReader, Write},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, SyncSender},
    },
    time::{Duration, Instant},
};

#[derive(Clone, Debug, Serialize, Deserialize)]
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
        }
    }
}
impl Config {
    pub fn allowed(&self, hour: u8) -> bool {
        if !self.schedule_enabled {
            return true;
        }
        if self.start_hour == self.end_hour {
            return false;
        }
        if self.start_hour < self.end_hour {
            hour >= self.start_hour && hour < self.end_hour
        } else {
            hour >= self.start_hour || hour < self.end_hour
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct Track {
    pub id: u64,
    pub bbox: [f32; 4],
    pub confidence: f32,
}
impl Track {
    fn center(&self) -> [f32; 2] {
        [
            (self.bbox[0] + self.bbox[2]) / 2.0,
            (self.bbox[1] + self.bbox[3]) / 2.0,
        ]
    }
    pub fn valid(&self) -> bool {
        self.bbox
            .iter()
            .all(|x| x.is_finite() && (0.0..=1.0).contains(x))
            && self.bbox[0] < self.bbox[2]
            && self.bbox[1] < self.bbox[3]
            && self.confidence.is_finite()
            && (0.0..=1.0).contains(&self.confidence)
    }
}

#[derive(Default)]
pub struct Controller {
    pub target: Option<u64>,
    pub pinned: bool,
    last_seen: Option<Instant>,
    smooth: Option<[f32; 2]>,
    moving: bool,
    last_pulse: Option<Instant>,
}
impl Controller {
    pub fn pin(&mut self, id: u64) {
        self.target = Some(id);
        self.pinned = true;
        self.last_seen = Some(Instant::now());
        self.smooth = None;
        self.moving = false;
    }
    pub fn update(
        &mut self,
        tracks: &[Track],
        now: Instant,
        config: &Config,
    ) -> Option<&'static str> {
        let tracked = self
            .target
            .and_then(|id| tracks.iter().find(|t| t.id == id && t.valid()));
        let target = if tracked.is_some() {
            tracked
        } else {
            self.smooth = None;
            self.moving = false;
            if self.pinned
                || self
                    .last_seen
                    .is_some_and(|t| now.duration_since(t) < Duration::from_millis(1200))
            {
                return None;
            }
            tracks
                .iter()
                .filter(|t| t.valid() && t.confidence >= 0.4)
                .min_by(|a, b| {
                    let score = |t: &Track| {
                        if config.largest {
                            -(t.bbox[2] - t.bbox[0]) * (t.bbox[3] - t.bbox[1])
                        } else {
                            let c = t.center();
                            (c[0] - 0.5).powi(2) + (c[1] - 0.5).powi(2)
                        }
                    };
                    score(a).total_cmp(&score(b))
                })
        }?;
        self.target = Some(target.id);
        self.last_seen = Some(now);
        let center = target.center();
        let smooth = self.smooth.map_or(center, |old| {
            [
                old[0] * 0.65 + center[0] * 0.35,
                old[1] * 0.65 + center[1] * 0.35,
            ]
        });
        self.smooth = Some(smooth);
        let dx = smooth[0] - 0.5;
        let dy = smooth[1] - 0.5;
        let threshold = if self.moving { 0.075 } else { 0.095 };
        self.moving = dx.abs().max(dy.abs()) > threshold;
        if !self.moving
            || self
                .last_pulse
                .is_some_and(|t| now.duration_since(t) < Duration::from_millis(550))
        {
            return None;
        }
        self.last_pulse = Some(now);
        Some(if dx.abs() >= dy.abs() {
            if (dx > 0.0) ^ config.invert_x {
                "right"
            } else {
                "left"
            }
        } else if (dy > 0.0) ^ config.invert_y {
            "down"
        } else {
            "up"
        })
    }
    pub fn visible(&self, tracks: &[Track]) -> bool {
        self.target
            .is_some_and(|id| tracks.iter().any(|t| t.id == id && t.valid()))
    }
}

pub struct Input {
    pub rgba: Arc<Vec<u8>>,
    pub captured: Instant,
    pub zones: Vec<[f32; 4]>,
}
pub enum Event {
    Ready(u64, String),
    Frame {
        tracks: Vec<Track>,
        inference_ms: f64,
        captured: Instant,
    },
    Error(String),
}

pub struct View {
    pub engine: Option<Engine>,
    pub epoch: Option<u64>,
    pub controller: Controller,
    pub tracks: Vec<Track>,
    pub status: String,
    pub last_result: Instant,
    pub started: Instant,
    pub moving_until: Option<Instant>,
    pub editing_zone: bool,
    pub zone_start: Option<[f32; 2]>,
}
impl Default for View {
    fn default() -> Self {
        Self {
            engine: None,
            epoch: None,
            controller: Controller::default(),
            tracks: Vec::new(),
            status: "IA desligada".into(),
            last_result: Instant::now(),
            started: Instant::now(),
            moving_until: None,
            editing_zone: false,
            zone_start: None,
        }
    }
}
#[derive(Deserialize, Default)]
struct Reply {
    #[serde(default)]
    tracks: Vec<Track>,
    #[serde(default)]
    inference_ms: f64,
    error: Option<String>,
    ready: Option<bool>,
    provider: Option<String>,
}

pub struct Engine {
    tx: Option<SyncSender<Input>>,
    pub events: Receiver<Event>,
    child: Arc<Mutex<Child>>,
    last_submit: Instant,
}

fn root() -> PathBuf {
    if let Some(path) = std::env::var_os("HORYS_AI_DIR") {
        return path.into();
    }
    if let Ok(exe) = std::env::current_exe() {
        let path = exe.parent().unwrap().join("ai");
        if path.join("worker.py").is_file() {
            return path;
        }
    }
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../ai")
}

impl Engine {
    pub fn start(camera: String) -> Result<Self, String> {
        let root = root();
        let python = std::env::var_os("HORYS_AI_PYTHON")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                root.join(if cfg!(windows) {
                    ".venv/Scripts/python.exe"
                } else {
                    ".venv/bin/python"
                })
            });
        if !root.join("models/yolox_nano.onnx").is_file() || !python.is_file() {
            return Err(
                "Instale a IA local executando ai/setup.ps1 (modelo e dependências).".into(),
            );
        }
        let mut command = Command::new(python);
        command
            .arg("-u")
            .arg(root.join("worker.py"))
            .arg("--provider")
            .arg(std::env::var("HORYS_AI_PROVIDER").unwrap_or("CPUExecutionProvider".into()))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        super::hide_process_window(&mut command);
        let mut child = command.spawn().map_err(|e| e.to_string())?;
        let mut input = child.stdin.take().unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap());
        let child = Arc::new(Mutex::new(child));
        let (tx, rx) = mpsc::sync_channel::<Input>(1);
        let (events_tx, events) = mpsc::sync_channel(2);
        std::thread::spawn(move || {
            let result = (|| -> Result<(), String> {
                let reply = read_reply(&mut output)?;
                if reply.ready != Some(true) {
                    return Err("Detector não inicializou".into());
                }
                let response = minreq::post(format!(
                    "{}/cameras/{}/tracking",
                    super::API,
                    super::percent_encode(&camera)
                ))
                .with_timeout(1)
                .send()
                .map_err(|e| e.to_string())?;
                if response.status_code != 200 {
                    return Err("Câmera indisponível para IA".into());
                }
                let value: serde_json::Value =
                    serde_json::from_slice(response.as_bytes()).map_err(|e| e.to_string())?;
                let epoch = value["epoch"]
                    .as_u64()
                    .ok_or("Sessão de controle inválida")?;
                events_tx
                    .send(Event::Ready(epoch, reply.provider.unwrap_or_default()))
                    .map_err(|e| e.to_string())?;
                while let Ok(frame) = rx.recv() {
                    if frame.captured.elapsed() > Duration::from_millis(200) {
                        continue;
                    }
                    let header = serde_json::json!({"width":640,"height":360,"zones":frame.zones});
                    writeln!(input, "{header}").map_err(|e| e.to_string())?;
                    input
                        .write_all(&frame.rgba)
                        .and_then(|_| input.flush())
                        .map_err(|e| e.to_string())?;
                    let reply = read_reply(&mut output)?;
                    events_tx
                        .send(Event::Frame {
                            tracks: reply.tracks.into_iter().filter(Track::valid).collect(),
                            inference_ms: reply.inference_ms,
                            captured: frame.captured,
                        })
                        .map_err(|e| e.to_string())?;
                }
                Ok(())
            })();
            if let Err(error) = result {
                let _ = events_tx.try_send(Event::Error(error));
            }
        });
        Ok(Self {
            tx: Some(tx),
            events,
            child,
            last_submit: Instant::now() - Duration::from_secs(1),
        })
    }
    pub fn submit(&mut self, frame: Input) {
        if self.last_submit.elapsed() < Duration::from_millis(100) {
            return;
        }
        if self
            .tx
            .as_ref()
            .is_some_and(|tx| tx.try_send(frame).is_ok())
        {
            self.last_submit = Instant::now();
        }
    }
}
impl Drop for Engine {
    fn drop(&mut self) {
        self.tx.take();
        if let Ok(mut child) = self.child.lock() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}
fn read_reply(reader: &mut impl BufRead) -> Result<Reply, String> {
    let mut line = Vec::new();
    // Bound protocol output; a broken worker cannot grow memory without limit.
    std::io::Read::take(reader, 65537)
        .read_until(b'\n', &mut line)
        .map_err(|e| e.to_string())?;
    if line.len() > 65536 || line.last() != Some(&b'\n') {
        return Err("Resposta inválida do detector".into());
    }
    let reply: Reply = serde_json::from_slice(&line).map_err(|e| e.to_string())?;
    if let Some(error) = reply.error.as_ref() {
        return Err(error.clone());
    }
    Ok(reply)
}

/// Single ordered HTTP queue; motor stop itself remains enforced by the server.
pub struct PtzClient {
    tx: mpsc::Sender<(String, String, Option<u64>, u64, Instant)>,
}
impl PtzClient {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel::<(String, String, Option<u64>, u64, Instant)>();
        std::thread::spawn(move || {
            while let Ok((camera, direction, epoch, millis, queued)) = rx.recv() {
                if queued.elapsed() > Duration::from_millis(250) && direction != "stop" {
                    continue;
                }
                let mut url = format!(
                    "{}/cameras/{}/ptz/{}?pulse_ms={}",
                    super::API,
                    super::percent_encode(&camera),
                    direction,
                    millis
                );
                if let Some(epoch) = epoch {
                    url.push_str(&format!("&epoch={epoch}"));
                }
                let _ = minreq::post(url).with_timeout(1).send();
            }
        });
        Self { tx }
    }
    pub fn send(&self, camera: &str, direction: &str, epoch: Option<u64>, millis: u64) {
        let _ = self.tx.send((
            camera.into(),
            direction.into(),
            epoch,
            millis,
            Instant::now(),
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn person(id: u64, x: f32) -> Track {
        Track {
            id,
            bbox: [x - 0.05, 0.3, x + 0.05, 0.7],
            confidence: 0.9,
        }
    }
    #[test]
    fn dead_zone_lost_target_and_rate_limit() {
        let t = Instant::now();
        let c = Config::default();
        let mut control = Controller::default();
        assert_eq!(control.update(&[person(1, 0.8)], t, &c), Some("right"));
        assert_eq!(
            control.update(&[person(1, 0.8)], t + Duration::from_millis(100), &c),
            None
        );
        assert_eq!(
            control.update(&[], t + Duration::from_millis(600), &c),
            None
        );
        assert_eq!(
            control.update(&[person(2, 0.2)], t + Duration::from_millis(800), &c),
            None
        );
        assert_eq!(
            control.update(&[person(2, 0.2)], t + Duration::from_millis(1500), &c),
            Some("left")
        );
        assert_eq!(
            control.update(&[person(2, 0.5)], t + Duration::from_millis(1600), &c),
            None
        );
    }
    #[test]
    fn pinned_identity_never_switches_to_someone_else() {
        let mut c = Controller::default();
        c.pin(1);
        assert_eq!(
            c.update(
                &[person(2, 0.8)],
                Instant::now() + Duration::from_secs(60),
                &Config::default()
            ),
            None
        );
        assert_eq!(c.target, Some(1));
    }
    #[test]
    fn schedule_handles_midnight_and_equal_hours() {
        let mut c = Config {
            schedule_enabled: true,
            start_hour: 22,
            end_hour: 6,
            ..Default::default()
        };
        assert!(c.allowed(23));
        assert!(c.allowed(5));
        assert!(!c.allowed(12));
        c.end_hour = 22;
        assert!(!c.allowed(22));
    }
}
