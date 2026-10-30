//! Yi provisioning: credentials stay in memory and are never written to settings.
use base64::Engine;
use eframe::egui::{self, Color32, ColorImage, TextureHandle, TextureOptions};
use hmac::{Hmac, Mac};
use qrcode::{Color, QrCode};
use std::{
    sync::mpsc::{self, Receiver},
    time::{Duration, Instant},
};

#[derive(Default)]
pub struct Provisioning {
    pub open: bool,
    ssid: String,
    password: String,
    bind_key: String,
    texture: Option<TextureHandle>,
    request: Option<Receiver<Result<String, String>>>,
    generated: Option<Instant>,
    status: String,
}

impl Provisioning {
    pub fn show(&mut self, ctx: &egui::Context) {
        if !self.open {
            return;
        }
        if let Some(result) = self.request.as_ref().and_then(|r| r.try_recv().ok()) {
            self.request = None;
            match result {
                Ok(key) => {
                    self.bind_key = key;
                    self.generate(ctx);
                }
                Err(e) => self.status = e,
            }
        }
        if self
            .generated
            .is_some_and(|t| t.elapsed() >= Duration::from_secs(120))
        {
            self.texture = None;
            self.generated = None;
            self.bind_key.clear();
            self.status = "Janela de pareamento encerrada. Gere um novo QR.".into();
        }
        let mut open = self.open;
        egui::Window::new("Configurar câmera por QR code").open(&mut open)
            .resizable(false).default_width(460.0).show(ctx, |ui| {
                ui.label("Após resetar a câmera, coloque-a no modo de pareamento e mostre este QR à lente.");
                ui.label("Use a rede Wi-Fi 2,4 GHz. A câmera e o computador precisam de Internet para vincular à conta Yi.");
                ui.separator();
                ui.label("Nome da rede Wi-Fi (SSID)");
                let changed = ui.text_edit_singleline(&mut self.ssid).changed();
                ui.label("Senha do Wi-Fi");
                let changed = ui.add(egui::TextEdit::singleline(&mut self.password).password(true)).changed() || changed;
                if changed { self.texture = None; self.generated = None; }
                if ui.add_enabled(self.request.is_none(), egui::Button::new("Gerar QR com minha conta Yi")).clicked() {
                    if let Err(e) = validate(&self.ssid, &self.password) { self.status = e; }
                    else {
                        self.texture = None;
                        self.status = "Obtendo chave temporária da conta…".into();
                        let (tx, rx) = mpsc::channel();
                        self.request = Some(rx);
                        let repaint = ctx.clone();
                        std::thread::spawn(move || { let _ = tx.send(fetch_bind_key()); repaint.request_repaint(); });
                    }
                }
                ui.collapsing("Chave de pareamento fornecida manualmente", |ui| {
                    if ui.add(egui::TextEdit::singleline(&mut self.bind_key).password(true)).changed() {
                        self.texture = None;
                    }
                    if ui.button("Gerar com esta chave").clicked() { self.generate(ctx); }
                });
                ui.label(&self.status);
                if let Some(texture) = &self.texture {
                    let scale = (360.0 / texture.size()[0] as f32).floor().max(1.0);
                    ui.image((texture.id(), texture.size_vec2() * scale));
                    ui.label("Mantenha esta janela aberta enquanto a câmera lê o código.");
                }
                ui.small("O QR contém o acesso ao Wi-Fi. A senha não é salva. Gerar o código não reseta nenhuma câmera. A leitura e conclusão do pareamento devem ser confirmadas na câmera.");
            });
        if !open {
            *self = Self::default();
        }
    }

    fn generate(&mut self, ctx: &egui::Context) {
        self.texture = None;
        let result = validate(&self.ssid, &self.password).and_then(|()| {
            if self.bind_key.is_empty()
                || !self
                    .bind_key
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
            {
                return Err("Informe uma chave de pareamento Yi válida.".into());
            }
            let payload =
                horys_core::yi_provisioning_qr_payload(&self.bind_key, &self.ssid, &self.password);
            qr_image(&payload)
        });
        match result {
            Ok(image) => {
                self.texture =
                    Some(ctx.load_texture("provisioning-qr", image, TextureOptions::NEAREST));
                self.generated = Some(Instant::now());
                self.status = "QR pronto. Aguardando leitura pela câmera (até 2 minutos).".into();
            }
            Err(e) => self.status = e,
        }
    }
}

fn validate(ssid: &str, password: &str) -> Result<(), String> {
    if ssid.is_empty() || ssid.len() > 32 {
        return Err("O SSID deve ter entre 1 e 32 bytes.".into());
    }
    if !password.is_empty() && !(8..=63).contains(&password.len()) {
        return Err("Use senha Wi-Fi de 8 a 63 bytes, ou deixe vazia para rede aberta.".into());
    }
    Ok(())
}

fn qr_image(payload: &str) -> Result<ColorImage, String> {
    let code = QrCode::new(payload.as_bytes())
        .map_err(|_| "Dados grandes demais para o QR.".to_string())?;
    let side = code.width() + 8;
    let mut image = ColorImage::new([side, side], Color32::WHITE);
    for y in 0..code.width() {
        for x in 0..code.width() {
            if code[(x, y)] == Color::Dark {
                image.pixels[(y + 4) * side + x + 4] = Color32::BLACK;
            }
        }
    }
    Ok(image)
}

fn fetch_bind_key() -> Result<String, String> {
    let path = std::env::var_os("HORYS_CAMERA_CONFIG")
        .map(std::path::PathBuf::from)
        .or_else(|| super::user_home().map(|p| p.join(".horys-camera/yi-devices.json")))
        .ok_or("Configuração da conta não encontrada.")?;
    let bytes = std::fs::read(path).map_err(|_| "Não foi possível ler a sessão Yi local.")?;
    let session: serde_json::Value =
        serde_json::from_slice(bytes.strip_prefix(&[239, 187, 191]).unwrap_or(&bytes))
            .map_err(|_| "Configuração da conta inválida.")?;
    let field = |key: &str| {
        session[key]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                "Sessão Yi ausente. Atualize o login da conta antes de gerar o QR.".to_string()
            })
    };
    let base = field("base")?;
    if ![
        "https://plt-gw-us.xiaoyi.com",
        "https://plt-gw-sg.xiaoyi.com",
        "https://plt-gw-eu.xiaoyi.com",
        "https://plt-gw.xiaoyi.com",
    ]
    .contains(&base)
    {
        return Err("Servidor Yi da configuração não reconhecido.".into());
    }
    let userid = session["userid"]
        .as_str()
        .map(str::to_owned)
        .or_else(|| session["userid"].as_u64().map(|v| v.to_string()))
        .ok_or("Conta Yi ausente.")?;
    // Matches Android C11917w2.m15098p0: epoch milliseconds minus local UTC offset.
    let now = chrono::Local::now();
    let timestamp =
        (now.timestamp_millis() - i64::from(now.offset().local_minus_utc()) * 1000).to_string();
    let raw = format!("seq=1&userid={userid}&timestamp={timestamp}");
    let mut mac = Hmac::<sha1::Sha1>::new_from_slice(
        format!("{}&{}", field("token")?, field("token_secret")?).as_bytes(),
    )
    .map_err(|_| "Sessão inválida.")?;
    mac.update(raw.as_bytes());
    let signature = base64::engine::general_purpose::STANDARD.encode(mac.finalize().into_bytes());
    let url = format!(
        "{base}/v2/qrcode/get_bindkey?seq=1&userid={}&timestamp={timestamp}&hmac={}",
        urlencoding::encode(&userid),
        urlencoding::encode(&signature)
    );
    let response = minreq::get(url)
        .with_timeout(15)
        .with_header(
            "x-xiaoyi-appVersion",
            "android_neutral;3799;5.1.7_20260914;com.yunyi.smartcamera",
        )
        .with_header("x-xiaoyi-appCountryCode", "BR")
        .with_header("x-kamihome-appType", "ANDROID")
        .send()
        .map_err(|_| "Não foi possível acessar a Yi. Verifique a Internet e tente novamente.")?;
    let value: serde_json::Value =
        serde_json::from_slice(response.as_bytes()).map_err(|_| "Resposta Yi inválida.")?;
    if value["code"].as_i64() != Some(20000) && value["code"].as_str() != Some("20000") {
        return Err("A Yi recusou a chave. Atualize o login da conta e tente novamente.".into());
    }
    value["data"]["bindkey"]
        .as_str()
        .or_else(|| value["data"].as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .ok_or("A Yi não retornou uma chave de pareamento.".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "requests a temporary pairing key using the locally configured Yi account"]
    fn live_account_returns_pairing_key() {
        let key = fetch_bind_key().expect("temporary pairing key request failed");
        assert!(!key.is_empty());
    }
    #[test]
    fn validates_wifi_byte_lengths() {
        assert!(validate("Casa", "12345678").is_ok());
        assert!(validate("Casa", "").is_ok());
        assert!(validate("", "12345678").is_err());
        assert!(validate(&"é".repeat(17), "12345678").is_err());
        assert!(validate("Casa", "short").is_err());
    }
    #[test]
    fn qr_has_white_quiet_zone() {
        let image = qr_image(&horys_core::yi_provisioning_qr_payload(
            "test", "Casa", "12345678",
        ))
        .unwrap();
        let side = image.size[0];
        for y in 0..side {
            for x in 0..side {
                if x < 4 || y < 4 || x >= side - 4 || y >= side - 4 {
                    assert_eq!(image.pixels[y * side + x], Color32::WHITE);
                }
            }
        }
        assert!(image.pixels.contains(&Color32::BLACK));
    }
}
