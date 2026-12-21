use super::{Child, Command, Duration, api, egui};
use std::os::windows::process::CommandExt;

#[derive(Default)]
pub(super) struct Panel {
    running: Option<Child>,
    message: String,
}

fn server_ip(url: &str) -> Option<std::net::Ipv4Addr> {
    let host = url.strip_prefix("http://")?.split_once(':')?.0;
    host.parse::<std::net::Ipv4Addr>()
        .ok()
        .filter(|ip| ip.is_private())
}

impl Panel {
    pub(super) fn show(&mut self, ui: &mut egui::Ui) {
        if let Some(child) = &mut self.running {
            ui.ctx().request_repaint_after(Duration::from_millis(500));
            match child.try_wait() {
                Ok(None) => (),
                result => {
                    self.running = None;
                    self.message = match result {
                        Ok(Some(s)) if s.success() => "Operação concluída.".into(),
                        _ => "Operação interrompida ou com erro.".into(),
                    };
                }
            }
        }
        ui.horizontal_wrapped(|ui| {
            let ip = server_ip(api());
            ui.add_enabled_ui(self.running.is_none() && ip.is_some(), |ui| {
                for (action, label, hint) in [
                    ("Reconnect", "Reconectar câmeras", "Renova as credenciais Yi e reinicia o servidor. Informe a senha sudo no terminal se solicitado."),
                    ("Transfer", "Mover gravações para o PC", r"Move vídeos com mais de 2 horas para D:\CAMERA e remove a origem após verificar a cópia."),
                ] {
                    if ui.button(label).on_hover_text(hint).clicked() {
                        let script = concat!(env!("CARGO_MANIFEST_DIR"), r"\..\scripts\desktop-action.ps1");
                        match Command::new("powershell.exe")
                            .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File", script, action])
                            .arg(ip.unwrap().to_string())
                            .creation_flags(0x10) // CREATE_NEW_CONSOLE for SSH/sudo
                            .spawn() {
                            Ok(child) => {
                                self.running = Some(child);
                                self.message = format!("{label} em andamento…");
                            }
                            Err(e) => self.message = e.to_string(),
                        }
                    }
                }
            });
            if ui.button("Abrir gravações").clicked() {
                if let Err(e) = Command::new("explorer.exe").arg(r"D:\CAMERA").spawn() {
                    self.message = e.to_string();
                }
            }
            if ip.is_none() {
                ui.label("Use o IPv4 privado do servidor para habilitar as ações.");
            } else {
                ui.label(&self.message);
            }
        });
    }
}

#[test]
fn only_private_ipv4() {
    assert!(server_ip("http://192.168.68.114:8790").is_some());
    for invalid in [
        "http://localhost:8790",
        "http://127.0.0.1:8790",
        "http://8.8.8.8:8790",
        "http://x;y:8790",
    ] {
        assert!(server_ip(invalid).is_none());
    }
}
