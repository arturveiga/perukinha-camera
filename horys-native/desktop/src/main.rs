//! Horys Camera para Windows/Linux.
//!
//! A interface e a renderização são nativas (egui). O FFmpeg decodifica o
//! H.264 vindo do horys-server para RGBA; nenhum WebView é usado.

#![cfg_attr(windows, windows_subsystem = "windows")]

mod ai;
#[cfg(windows)]
mod operations;
mod provisioning;

use std::{
    collections::HashMap,
    fs,
    io::Read,
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver},
    },
    thread,
    time::{Duration, Instant},
};

use eframe::egui::{self, ColorImage, TextureHandle, TextureOptions, Vec2};
use serde::{Deserialize, Serialize};

/// Endereço do horys-server. O servidor fica sempre ligado na máquina remota
/// (acessada por SSH); `HORYS_SERVER_URL` ou `server_url` nas configurações
/// trocam o destino. Só um endereço local faz o app iniciar servidor próprio.
const DEFAULT_SERVER: &str = "http://192.168.68.114:8790";
static API_URL: std::sync::RwLock<&'static str> = std::sync::RwLock::new(DEFAULT_SERVER);

fn api() -> &'static str {
    *API_URL.read().unwrap_or_else(|error| error.into_inner())
}

/// Troca o destino em tempo de execução. O endereço é vazado de propósito:
/// trocas são raras (uma por abertura do app) e isso evita clonar `&'static str`
/// nos pontos de chamada.
fn set_api_url(url: &str) {
    let url: &'static str = Box::leak(url.to_string().into_boxed_str());
    *API_URL.write().unwrap_or_else(|error| error.into_inner()) = url;
}

/// Aceita só o IP (`192.168.68.114`), IP com porta ou URL completa. Sem porta,
/// usa a 8790 do servidor.
fn normalize_server(input: &str) -> String {
    let trimmed = input.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return DEFAULT_SERVER.into();
    }
    let with_scheme = if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("http://{trimmed}")
    };
    let host = with_scheme.split("://").nth(1).unwrap_or_default();
    if host.contains(':') {
        with_scheme
    } else {
        format!("{with_scheme}:8790")
    }
}

fn server_is_local() -> bool {
    let url = api();
    url.contains("://127.0.0.1") || url.contains("://localhost")
}
const FRAME_WIDTH: usize = 640;
const FRAME_HEIGHT: usize = 360;
const FRAME_BYTES: usize = FRAME_WIDTH * FRAME_HEIGHT * 4;

#[derive(Debug, Clone, Deserialize)]
struct CameraInfo {
    name: String,
    status: CameraStatus,
}

#[derive(Debug, Clone, Deserialize)]
struct CameraStatus {
    state: String,
    detail: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Settings {
    recording_dir: PathBuf,
    #[serde(default)]
    server_url: Option<String>,
    #[serde(default)]
    ai: HashMap<String, ai::Config>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            ai: HashMap::new(),
            server_url: None,
            recording_dir: user_home()
                .unwrap_or_else(|| PathBuf::from("."))
                .join("Horys Camera")
                .join("Gravacoes"),
        }
    }
}

struct DecodedFrame {
    rgba: Arc<Vec<u8>>,
    captured: Instant,
}

struct CameraView {
    info: CameraInfo,
    texture: Option<TextureHandle>,
    decoder_started: bool,
    ai: ai::View,
}

struct HorysApp {
    #[cfg(windows)]
    operations: operations::Panel,
    provisioning: provisioning::Provisioning,
    settings: Settings,
    cameras: HashMap<String, CameraView>,
    order: Vec<String>,
    selected: Option<String>,
    server: Option<Child>,
    audio_player: Option<(String, Child)>,
    frames: Arc<Mutex<HashMap<String, DecodedFrame>>>,
    camera_rx: Option<Receiver<Result<Vec<CameraInfo>, String>>>,
    ptz: ai::PtzClient,
    ai_sync: ai::Sync,
    last_manual: Instant,
    last_refresh: Instant,
    status_line: String,
    active_ptz: Option<(String, &'static str)>,
    /// Texto da janela que pergunta o IP do servidor. Enquanto existir, nada
    /// é conectado nem iniciado.
    server_prompt: Option<String>,
}

impl HorysApp {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        configure_visuals(&cc.egui_ctx);
        let settings = load_settings();
        let url = std::env::var("HORYS_SERVER_URL")
            .ok()
            .or_else(|| settings.server_url.clone())
            .filter(|url| !url.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_SERVER.into());
        set_api_url(url.trim().trim_end_matches('/'));
        let _ = fs::create_dir_all(&settings.recording_dir);
        let app = Self {
            #[cfg(windows)]
            operations: Default::default(),
            provisioning: provisioning::Provisioning::default(),
            settings,
            cameras: HashMap::new(),
            order: Vec::new(),
            selected: None,
            server: None,
            audio_player: None,
            frames: Arc::new(Mutex::new(HashMap::new())),
            camera_rx: None,
            ptz: ai::PtzClient::new(),
            ai_sync: {
                let ctx = cc.egui_ctx.clone();
                ai::Sync::new(move || ctx.request_repaint())
            },
            last_manual: Instant::now(),
            last_refresh: Instant::now() - Duration::from_secs(10),
            status_line: "Iniciando serviço local…".into(),
            active_ptz: None,
            server_prompt: Some(api().to_string()),
        };
        app
    }

    /// Janela de abertura: pergunta o IP e só então conecta ou sobe o servidor.
    fn show_server_prompt(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default().show(ctx, |_| {});
        let mut connect = false;
        if let Some(text) = self.server_prompt.as_mut() {
            egui::Window::new("Servidor do Horys")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
                .show(ctx, |ui| {
                    ui.label("IP do servidor (porta 8790 se não informar):");
                    let field = ui.add(
                        egui::TextEdit::singleline(text).hint_text("192.168.68.114"),
                    );
                    field.request_focus();
                    let enter = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    connect = ui.button("Conectar").clicked() || enter;
                });
        }
        if connect {
            self.confirm_server();
        }
    }

    fn confirm_server(&mut self) {
        let Some(text) = self.server_prompt.take() else {
            return;
        };
        let url = normalize_server(&text);
        set_api_url(&url);
        self.settings.server_url = Some(url);
        save_settings(&self.settings);
        self.restart_server();
    }

    fn restart_server(&mut self) {
        self.stop_manual_ptz();
        self.stop_audio();
        if let Some(mut child) = self.server.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        // Servidor remoto ou já ouvindo localmente: usa ele em vez de abrir
        // um segundo, que brigaria pelas câmeras.
        if !server_is_local() {
            self.status_line = format!("Usando servidor {}", api());
            self.last_refresh = Instant::now() - Duration::from_secs(10);
            return;
        }
        if minreq::get(format!("{}/health", api()))
            .with_timeout(1)
            .send()
            .is_ok_and(|response| response.status_code == 200)
        {
            self.status_line = "Usando serviço já ativo".into();
            self.last_refresh = Instant::now() - Duration::from_secs(10);
            return;
        }
        let _ = fs::create_dir_all(&self.settings.recording_dir);
        match find_server_binary() {
            Some(binary) => {
                let mut command = Command::new(binary);
                command
                    .env("HORYS_RECORD_DIR", &self.settings.recording_dir)
                    .env("HORYS_SEGMENT_SECONDS", "3600")
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null());
                hide_process_window(&mut command);
                match command.spawn() {
                    Ok(child) => {
                        self.server = Some(child);
                        self.status_line = "Serviço local iniciado".into();
                    }
                    Err(error) => self.status_line = format!("Falha ao iniciar serviço: {error}"),
                }
            }
            None => {
                self.status_line = "horys-server não encontrado; tentando serviço já aberto".into()
            }
        }
        self.last_refresh = Instant::now() - Duration::from_secs(10);
    }

    fn refresh_cameras(&mut self, ctx: &egui::Context) {
        if self.camera_rx.is_none() && self.last_refresh.elapsed() >= Duration::from_secs(2) {
            self.last_refresh = Instant::now();
            let (tx, rx) = mpsc::channel();
            let repaint = ctx.clone();
            thread::spawn(move || {
                let result = minreq::get(format!("{}/api/cameras", api()))
                    .with_timeout(1)
                    .send()
                    .map_err(|e| e.to_string())
                    .and_then(|r| serde_json::from_slice(r.as_bytes()).map_err(|e| e.to_string()));
                let _ = tx.send(result);
                repaint.request_repaint();
            });
            self.camera_rx = Some(rx);
        }
        let Some(result) = self.camera_rx.as_ref().and_then(|rx| rx.try_recv().ok()) else {
            return;
        };
        self.camera_rx = None;
        let list = match result {
            Ok(list) => list,
            Err(_) => {
                self.status_line = "Serviço indisponível".into();
                self.stop_manual_ptz();
                return;
            }
        };
        self.order = list.iter().map(|camera| camera.name.clone()).collect();
        self.ai_sync.set_cameras(&self.order);
        for info in list {
            let name = info.name.clone();
            let view = self
                .cameras
                .entry(name.clone())
                .or_insert_with(|| CameraView {
                    info: info.clone(),
                    texture: None,
                    decoder_started: false,
                    ai: ai::View::default(),
                });
            view.info = info;
            if view.info.status.state == "streaming" && !view.decoder_started {
                view.decoder_started = true;
                spawn_decoder(name, self.frames.clone(), ctx.clone());
            }
        }
        self.status_line = format!("{} câmera(s) encontrada(s)", self.order.len());
    }

    fn receive_frames(&mut self, ctx: &egui::Context) {
        let frames = std::mem::take(&mut *self.frames.lock().unwrap());
        for (camera, frame) in frames {
            if frame.captured.elapsed() > Duration::from_millis(200) {
                continue;
            }
            if let Some(view) = self.cameras.get_mut(&camera) {
                let image =
                    ColorImage::from_rgba_unmultiplied([FRAME_WIDTH, FRAME_HEIGHT], &frame.rgba);
                match &mut view.texture {
                    Some(texture) => texture.set(image, TextureOptions::LINEAR),
                    None => {
                        view.texture = Some(ctx.load_texture(
                            format!("camera-{camera}"),
                            image,
                            TextureOptions::LINEAR,
                        ))
                    }
                }
            }
        }
    }

    fn toolbar(&mut self, ui: &mut egui::Ui) {
        #[cfg(windows)]
        self.operations.show(ui);
        ui.horizontal(|ui| {
            ui.heading("Horys Camera");
            ui.separator();
            ui.label(&self.status_line);
        });
        ui.horizontal_wrapped(|ui| {
            if ui.button("Gerar QR code / configurar câmera").clicked() {
                self.stop_manual_ptz();
                self.provisioning.open = true;
            }
            if ui.button("PARAR TODAS AS CÂMERAS").clicked() {
                self.stop_all_tracking();
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Escolher pasta de gravações").clicked() {
                    if let Some(path) = rfd::FileDialog::new()
                        .set_directory(&self.settings.recording_dir)
                        .pick_folder()
                    {
                        self.settings.recording_dir = path;
                        save_settings(&self.settings);
                        self.restart_server();
                    }
                }
                ui.label(self.settings.recording_dir.display().to_string());
            });
        });
    }

    fn camera_tile(&mut self, ui: &mut egui::Ui, name: &str, size: Vec2) -> bool {
        let Some(view) = self.cameras.get_mut(name) else {
            return false;
        };
        let mut clicked = false;
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.vertical(|ui| {
                ui.set_width(size.x);
                if let Some(texture) = &view.texture {
                    let response =
                        ui.add(egui::Image::new((texture.id(), size)).sense(egui::Sense::click()));
                    let rect = response.rect;
                    let to_screen = |x: f32, y: f32| {
                        egui::pos2(
                            rect.left() + x * rect.width(),
                            rect.top() + y * rect.height(),
                        )
                    };
                    let config = self.settings.ai.entry(name.to_string()).or_default();
                    for zone in &config.zones {
                        let area = egui::Rect::from_min_max(
                            to_screen(zone[0], zone[1]),
                            to_screen(zone[2], zone[3]),
                        );
                        ui.painter()
                            .rect_filled(area, 0.0, egui::Color32::from_black_alpha(210));
                    }
                    for track in &view.ai.tracks {
                        let b = track.bbox;
                        let area =
                            egui::Rect::from_min_max(to_screen(b[0], b[1]), to_screen(b[2], b[3]));
                        let color = if view.ai.target == Some(track.id) {
                            egui::Color32::YELLOW
                        } else {
                            egui::Color32::GREEN
                        };
                        ui.painter().rect_stroke(
                            area,
                            0.0,
                            egui::Stroke::new(2.0_f32, color),
                            egui::StrokeKind::Inside,
                        );
                        ui.painter().text(
                            area.left_top(),
                            egui::Align2::LEFT_TOP,
                            format!("Pessoa {}", track.id),
                            egui::FontId::proportional(14.0),
                            color,
                        );
                    }
                    if response.clicked() {
                        if let Some(pos) = response.interact_pointer_pos() {
                            let point = [
                                ((pos.x - rect.left()) / rect.width()).clamp(0.0, 1.0),
                                ((pos.y - rect.top()) / rect.height()).clamp(0.0, 1.0),
                            ];
                            if view.ai.editing_zone {
                                if let Some(start) = view.ai.zone_start.take() {
                                    let zone = [
                                        start[0].min(point[0]),
                                        start[1].min(point[1]),
                                        start[0].max(point[0]),
                                        start[1].max(point[1]),
                                    ];
                                    if zone[2] - zone[0] > 0.01
                                        && zone[3] - zone[1] > 0.01
                                        && config.zones.len() < 16
                                    {
                                        config.zones.push(zone);
                                    }
                                    view.ai.editing_zone = false;
                                    self.ai_sync.save_config(name, config);
                                    save_settings(&self.settings);
                                } else {
                                    view.ai.zone_start = Some(point);
                                }
                            } else {
                                clicked = true;
                            }
                        }
                    }
                } else {
                    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
                    ui.painter()
                        .rect_filled(rect, 5.0, egui::Color32::from_rgb(8, 13, 20));
                    ui.painter().text(
                        rect.center(),
                        egui::Align2::CENTER_CENTER,
                        status_label(&view.info.status),
                        egui::FontId::proportional(15.0),
                        egui::Color32::LIGHT_GRAY,
                    );
                    clicked |= response.clicked();
                }
                ui.horizontal(|ui| {
                    ui.strong(name);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.colored_label(
                            status_color(&view.info.status.state),
                            &view.info.status.state,
                        );
                    });
                });
            });
        });
        clicked
    }

    fn ptz_controls(&mut self, ui: &mut egui::Ui, name: &str) {
        let mut wanted = None;
        let mut stop = false;
        ui.vertical_centered(|ui| {
            ui.heading(format!("Posição da câmera — {name}"));
            let listening = self
                .audio_player
                .as_ref()
                .is_some_and(|(camera, _)| camera == name);
            if ui
                .button(if listening {
                    "Silenciar"
                } else {
                    "Ouvir câmera"
                })
                .clicked()
            {
                if listening {
                    self.stop_audio();
                } else {
                    self.start_audio(name);
                }
            }
            ui.label("Mantenha pressionado para mover; solte para parar.");
            ui.add_space(4.0);
            egui::Grid::new("ptz-direction-pad")
                .spacing([6.0, 6.0])
                .show(ui, |ui| {
                    ui.label("");
                    if ui
                        .add_sized([52.0, 40.0], egui::Button::new("Cima"))
                        .is_pointer_button_down_on()
                    {
                        wanted = Some("up");
                    }
                    ui.end_row();
                    if ui
                        .add_sized([52.0, 40.0], egui::Button::new("Esq."))
                        .is_pointer_button_down_on()
                    {
                        wanted = Some("left");
                    }
                    if ui
                        .add_sized([52.0, 40.0], egui::Button::new("Parar"))
                        .clicked()
                    {
                        stop = true;
                    }
                    if ui
                        .add_sized([52.0, 40.0], egui::Button::new("Dir."))
                        .is_pointer_button_down_on()
                    {
                        wanted = Some("right");
                    }
                    ui.end_row();
                    ui.label("");
                    if ui
                        .add_sized([52.0, 40.0], egui::Button::new("Baixo"))
                        .is_pointer_button_down_on()
                    {
                        wanted = Some("down");
                    }
                    ui.end_row();
                });
            ui.label("Teclado: setas para mover, espaço para parar");
            let config = self.settings.ai.entry(name.to_string()).or_default();
            if ui
                .checkbox(&mut config.return_home, "Posição padrão (voltar aqui ao perder a pessoa)")
                .changed()
            {
                if config.return_home {
                    // Marcar o check grava a posição atual como padrão.
                    let url = format!("{}/cameras/{}/home", api(), percent_encode(name));
                    thread::spawn(move || {
                        let _ = minreq::post(url).with_timeout(2).send();
                    });
                    self.status_line = "Posição padrão salva".into();
                }
                self.ai_sync.save_config(name, config);
                save_settings(&self.settings);
            }
            if ui.button("Voltar ao padrão agora").clicked() {
                ai::return_home(name);
                self.status_line = "Voltando à posição padrão".into();
            }
        });

        let keyboard_direction = ui.input(|input| {
            if input.key_down(egui::Key::ArrowUp) {
                Some("up")
            } else if input.key_down(egui::Key::ArrowDown) {
                Some("down")
            } else if input.key_down(egui::Key::ArrowLeft) {
                Some("left")
            } else if input.key_down(egui::Key::ArrowRight) {
                Some("right")
            } else {
                None
            }
        });
        if !ui.ctx().wants_keyboard_input() {
            wanted = wanted.or(keyboard_direction);
        }
        stop |= ui.input(|input| input.key_pressed(egui::Key::Space));
        if !ui.input(|input| input.focused) {
            // Losing window focus only halts manual PTZ; AI tracking stays on.
            if self.active_ptz.take().is_some() {
                self.ptz.send(name, "stop", 0);
            }
        } else if stop {
            // O PTZ manual troca o epoch no servidor; a IA de lá pausa sozinha.
            self.ptz.send(name, "stop", 0);
            self.active_ptz = None;
        } else if let Some(direction) = wanted {
            if self.active_ptz.as_ref().map(|(c, d)| (c.as_str(), *d)) != Some((name, direction))
                || self.last_manual.elapsed() >= Duration::from_millis(100)
            {
                self.ptz.send(name, direction, 200);
                self.last_manual = Instant::now();
                self.active_ptz = Some((name.to_string(), direction));
            }
        } else if self.active_ptz.take().is_some() {
            self.ptz.send(name, "stop", 0);
        }
    }

    fn disable_tracking(&mut self, name: &str, reason: &str) {
        self.ai_sync.set_enabled(name, false);
        self.ptz.send(name, "stop", 0);
        audit(name, "stop", reason);
        if let Some(view) = self.cameras.get_mut(name) {
            view.ai.enabled = false;
            view.ai.tracks.clear();
            view.ai.status = reason.into();
        }
    }

    /// "PARAR TODAS": desliga a IA no servidor e para todos os motores.
    fn stop_all_tracking(&mut self) {
        let names: Vec<_> = self.cameras.keys().cloned().collect();
        for name in names {
            self.disable_tracking(&name, "IA desligada");
        }
        self.active_ptz = None;
    }

    fn stop_manual_ptz(&mut self) {
        if let Some((name, _)) = self.active_ptz.take() {
            self.ptz.send(&name, "stop", 0);
        }
    }

    fn tracking_controls(&mut self, ui: &mut egui::Ui, name: &str) {
        let mut enabled = self.cameras[name].ai.enabled;
        if ui
            .checkbox(&mut enabled, "Acompanhar pessoa — IA no servidor")
            .changed()
        {
            if enabled {
                self.ai_sync.set_enabled(name, true);
                let state = &mut self.cameras.get_mut(name).unwrap().ai;
                state.enabled = true;
                state.status = "Ativando IA no servidor…".into();
                audit(name, "start", "ativado pelo usuário");
            } else {
                self.disable_tracking(name, "IA desligada");
            }
        }
        ui.label(&self.cameras[name].ai.status);
        if ui.button("Parada de emergência").clicked() {
            self.disable_tracking(name, "Parada de emergência");
        }
        ui.label("A IA roda no servidor, mesmo com o desktop fechado. PTZ manual pausa a IA por 20 s.");
        let mut changed = false;
        let mut add_zone = false;
        ui.collapsing("Limites, privacidade e horários", |ui| {
            let config = self.settings.ai.entry(name.to_string()).or_default();
            changed |= ui
                .checkbox(
                    &mut config.largest,
                    "Preferir a maior pessoa (desmarcado: mais central)",
                )
                .changed();
            changed |= ui
                .add(egui::Slider::new(&mut config.pulse_ms, 80..=200).text("Pulso (ms)"))
                .changed();
            changed |= ui
                .checkbox(&mut config.invert_x, "Inverter esquerda/direita")
                .changed();
            changed |= ui
                .checkbox(&mut config.invert_y, "Inverter cima/baixo")
                .changed();
            changed |= ui
                .checkbox(&mut config.schedule_enabled, "Restringir por horário local")
                .changed();
            if config.schedule_enabled {
                changed |= ui
                    .add(egui::Slider::new(&mut config.start_hour, 0..=23).text("Início"))
                    .changed();
                changed |= ui
                    .add(egui::Slider::new(&mut config.end_hour, 0..=23).text("Fim (exclusivo)"))
                    .changed();
            }
            ui.label(format!(
                "{} zonas privadas; ocultadas antes da inferência",
                config.zones.len()
            ));
            add_zone = ui
                .button("Adicionar zona: clique em dois cantos no vídeo")
                .clicked();
            if ui.button("Limpar zonas privadas").clicked() {
                config.zones.clear();
                changed = true;
            }
        });
        if changed {
            self.ai_sync.save_config(name, &self.settings.ai[name]);
            save_settings(&self.settings);
        }
        if add_zone {
            let state = &mut self.cameras.get_mut(name).unwrap().ai;
            state.editing_zone = true;
            state.zone_start = None;
        }
    }

    /// Aplica o que a thread de sincronização leu do servidor.
    fn update_tracking(&mut self) {
        while let Ok((name, remote, status)) = self.ai_sync.latest.try_recv() {
            if let Some(view) = self.cameras.get_mut(&name) {
                view.ai.apply(remote.ai_tracking, status);
            }
            if self.settings.ai.get(&name) != Some(&remote.config) {
                self.settings.ai.insert(name, remote.config);
                save_settings(&self.settings);
            }
        }
    }

    fn start_audio(&mut self, name: &str) {
        self.stop_audio();
        let url = format!("{}/cameras/{}/audio.aac", api(), percent_encode(name));
        let mut command = Command::new(ffplay_path());
        command
            .args([
                "-nodisp",
                "-autoexit",
                "-loglevel",
                "error",
                "-fflags",
                "nobuffer",
                "-flags",
                "low_delay",
                "-probesize",
                "32",
                "-analyzeduration",
                "0",
                "-f",
                "aac",
                &url,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        hide_process_window(&mut command);
        match command.spawn() {
            Ok(child) => self.audio_player = Some((name.to_string(), child)),
            Err(error) => self.status_line = format!("Não foi possível iniciar o áudio: {error}"),
        }
    }

    fn stop_audio(&mut self) {
        if let Some((_, mut child)) = self.audio_player.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for HorysApp {
    fn drop(&mut self) {
        // A IA continua no servidor; só o PTZ manual para junto com o app.
        self.stop_manual_ptz();
        self.stop_audio();
        if let Some(mut child) = self.server.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl eframe::App for HorysApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.server_prompt.is_some() {
            self.show_server_prompt(ctx);
            return;
        }
        self.refresh_cameras(ctx);
        self.receive_frames(ctx);
        self.update_tracking();
        if self
            .audio_player
            .as_mut()
            .is_some_and(|(_, child)| child.try_wait().ok().flatten().is_some())
        {
            self.audio_player = None;
            self.status_line =
                "Áudio indisponível: a câmera não entregou um fluxo reproduzível".into();
        }
        if !ctx.input(|input| input.focused) {
            self.stop_manual_ptz();
        }
        egui::TopBottomPanel::top("toolbar").show(ctx, |ui| self.toolbar(ui));
        self.provisioning.show(ctx);
        egui::CentralPanel::default().show(ctx, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                if let Some(selected) = self.selected.clone() {
                    if ui.button("Voltar para a grade").clicked() {
                        if self.active_ptz.take().is_some() {
                            self.ptz.send(&selected, "stop", 0);
                        }
                        self.selected = None;
                        return;
                    }
                    ui.add_space(6.0);
                    if ui.available_width() >= 950.0 {
                        let width = (ui.available_width() - 360.0).max(320.0);
                        ui.horizontal_top(|ui| {
                            self.camera_tile(ui, &selected, Vec2::new(width, width * 9.0 / 16.0));
                            ui.vertical(|ui| {
                                ui.set_width(320.0);
                                self.ptz_controls(ui, &selected);
                                self.tracking_controls(ui, &selected);
                            });
                        });
                    } else {
                        let width = (ui.available_width() - 16.0).max(100.0);
                        self.camera_tile(ui, &selected, Vec2::new(width, width * 9.0 / 16.0));
                        self.ptz_controls(ui, &selected);
                        self.tracking_controls(ui, &selected);
                    }
                } else {
                    let columns = if ui.available_width() > 1100.0 { 3 } else { 2 };
                    let gap = 10.0;
                    let width =
                        (ui.available_width() - gap * (columns - 1) as f32) / columns as f32 - 16.0;
                    let size = Vec2::new(width, width * 9.0 / 16.0);
                    let names = self.order.clone();
                    egui::Grid::new("camera-grid")
                        .spacing(Vec2::splat(gap))
                        .show(ui, |ui| {
                            for (index, name) in names.iter().enumerate() {
                                if self.camera_tile(ui, name, size) {
                                    self.selected = Some(name.clone());
                                }
                                if (index + 1) % columns == 0 {
                                    ui.end_row();
                                }
                            }
                        });
                }
            });
        });
        ctx.request_repaint_after(Duration::from_millis(30));
    }
}

fn spawn_decoder(
    camera: String,
    frames: Arc<Mutex<HashMap<String, DecodedFrame>>>,
    ctx: egui::Context,
) {
    thread::spawn(move || {
        loop {
            let url = format!("{}/cameras/{}/live.h264", api(), percent_encode(&camera));
            let mut command = Command::new(ffmpeg_path());
            command
                .args([
                    "-hide_banner",
                    "-loglevel",
                    "error",
                    "-probesize",
                    "32",
                    "-analyzeduration",
                    "0",
                    "-threads",
                    "1",
                    "-flags",
                    "low_delay",
                    "-f",
                    "h264",
                    "-i",
                    &url,
                    "-vf",
                    "scale=640:360",
                    "-pix_fmt",
                    "rgba",
                    "-fps_mode",
                    "passthrough",
                    "-f",
                    "rawvideo",
                    "pipe:1",
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null());
            hide_process_window(&mut command);
            let Ok(mut child) = command.spawn() else {
                thread::sleep(Duration::from_secs(3));
                continue;
            };
            let Some(mut stdout) = child.stdout.take() else {
                return;
            };
            loop {
                let mut rgba = vec![0u8; FRAME_BYTES];
                if stdout.read_exact(&mut rgba).is_err() {
                    break;
                }
                frames.lock().unwrap().insert(
                    camera.clone(),
                    DecodedFrame {
                        rgba: Arc::new(rgba),
                        captured: Instant::now(),
                    },
                );
                ctx.request_repaint();
            }
            let _ = child.kill();
            let _ = child.wait();
            thread::sleep(Duration::from_secs(2));
        }
    });
}

fn audit(camera: &str, action: &str, reason: &str) {
    use std::io::Write;
    let path = config_path().with_file_name("tracking-events.jsonl");
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if fs::metadata(&path).is_ok_and(|m| m.len() > 1024 * 1024) {
        let _ = fs::rename(&path, path.with_extension("previous.jsonl"));
    }
    if let Ok(mut file) = fs::OpenOptions::new().create(true).append(true).open(path) {
        let event = serde_json::json!({"at":chrono::Local::now().to_rfc3339(),"camera":camera,"action":action,"reason":reason});
        let _ = writeln!(file, "{event}");
    }
}

fn status_label(status: &CameraStatus) -> String {
    status
        .detail
        .clone()
        .unwrap_or_else(|| match status.state.as_str() {
            "streaming" => "Aguardando o primeiro quadro…".into(),
            "connecting" => "Conectando…".into(),
            "retrying" => "Reconectando…".into(),
            _ => "Offline".into(),
        })
}

fn status_color(state: &str) -> egui::Color32 {
    match state {
        "streaming" => egui::Color32::from_rgb(61, 214, 140),
        "connecting" | "retrying" => egui::Color32::from_rgb(246, 193, 72),
        _ => egui::Color32::from_rgb(240, 90, 100),
    }
}

fn configure_visuals(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = egui::Color32::from_rgb(13, 18, 25);
    visuals.window_fill = egui::Color32::from_rgb(17, 24, 33);
    ctx.set_visuals(visuals);
}

fn config_path() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .or_else(|| user_home().map(|home| home.join(".config")))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("HorysCamera").join("desktop.json")
}

fn load_settings() -> Settings {
    fs::read(config_path())
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn save_settings(settings: &Settings) {
    let path = config_path();
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(bytes) = serde_json::to_vec_pretty(settings) {
        let _ = fs::write(path, bytes);
    }
}

fn user_home() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
}

fn find_server_binary() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("HORYS_SERVER") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Some(path);
        }
    }
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    let name = if cfg!(windows) {
        "horys-server.exe"
    } else {
        "horys-server"
    };
    [
        dir.join(name),
        dir.join("..")
            .join("..")
            .join("..")
            .join("target")
            .join("release")
            .join(name),
        PathBuf::from("target").join("release").join(name),
        PathBuf::from("..")
            .join("target")
            .join("release")
            .join(name),
    ]
    .into_iter()
    .find(|path| path.is_file())
}

fn ffmpeg_path() -> PathBuf {
    if let Some(path) = std::env::var_os("HORYS_FFMPEG") {
        return path.into();
    }
    #[cfg(windows)]
    {
        let path =
            PathBuf::from(r"C:\ProgramData\chocolatey\lib\ffmpeg\tools\ffmpeg\bin\ffmpeg.exe");
        if path.is_file() {
            return path;
        }
    }
    PathBuf::from("ffmpeg")
}

fn ffplay_path() -> PathBuf {
    if let Some(path) = std::env::var_os("HORYS_FFPLAY") {
        return path.into();
    }
    let ffmpeg = ffmpeg_path();
    if let Some(parent) = ffmpeg.parent() {
        let name = if cfg!(windows) {
            "ffplay.exe"
        } else {
            "ffplay"
        };
        let sibling = parent.join(name);
        if sibling.is_file() {
            return sibling;
        }
    }
    PathBuf::from(if cfg!(windows) {
        "ffplay.exe"
    } else {
        "ffplay"
    })
}

fn percent_encode(value: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut output = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            output.push(byte as char);
        } else {
            output.push('%');
            output.push(HEX[(byte >> 4) as usize] as char);
            output.push(HEX[(byte & 15) as usize] as char);
        }
    }
    output
}

#[cfg(windows)]
fn hide_process_window(command: &mut Command) {
    use std::os::windows::process::CommandExt;
    command.creation_flags(0x0800_0000);
}

#[cfg(not(windows))]
fn hide_process_window(_command: &mut Command) {}

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Horys Camera")
            .with_inner_size([1280.0, 820.0])
            .with_min_inner_size([900.0, 600.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Horys Camera",
        options,
        Box::new(|cc| Ok(Box::new(HorysApp::new(cc)))),
    )
}
