use horys_pppp::relay::{RelayProbe, decode_server_string};
use serde::Deserialize;
use std::{env, fs, path::PathBuf};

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
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .ok_or("uso: relay_probe <yi-devices.json> [nome]")?;
    let wanted = env::args().nth(2).unwrap_or_else(|| "Quintal".into());
    let bytes = fs::read(path)?;
    let json = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes);
    let config: Config = serde_json::from_slice(json)?;
    let device = config
        .devices
        .iter()
        .find(|d| d.name.eq_ignore_ascii_case(&wanted))
        .ok_or("câmera não encontrada")?;
    // A parte anterior aos dois-pontos é a ConnectKey usada nos HMACs; a
    // ponte Android validada aplica a mesma separação antes de PPPP_Connect.
    let license = device.license.split(':').next().unwrap_or(&device.license);

    println!("iniciando probe nativo para {}", device.name);
    let probe = RelayProbe::bind()?;
    let bootstrap = decode_server_string(&device.init_string)?;
    let servers = probe.discover_relay_servers_with(&device.p2pid, license, &bootstrap)?;
    println!("{} servidores relay descobertos", servers.len());
    let (login_server, login) = servers
        .iter()
        .find_map(|server| {
            probe
                .login(*server, &device.p2pid, license)
                .ok()
                .map(|login| (*server, login))
        })
        .ok_or("nenhum servidor relay aceitou o login")?;
    println!("login do relay aceito");
    let route = probe.allocate_with(&device.p2pid, login_server, login, &bootstrap)?;
    println!("rota relay alocada em {}", route.address);
    let session = probe.establish(route, &device.p2pid, license)?;
    println!("SUCESSO: sessão relay confirmada até 0x51");
    session.close()?;
    Ok(())
}
