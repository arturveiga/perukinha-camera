use std::{env, fs, path::PathBuf, process::ExitCode};

use qrcode::{QrCode, render::svg};

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = env::args_os().skip(1);
    let bind_key = args.next().ok_or("missing bind key")?;
    let ssid = args.next().ok_or("missing SSID")?;
    let output = PathBuf::from(args.next().ok_or("missing output SVG path")?);
    if args.next().is_some() {
        return Err("usage: yi_provisioning_qr <bind-key> <ssid> <output.svg>".into());
    }

    let bind_key = bind_key.to_string_lossy();
    let ssid = ssid.to_string_lossy();
    let password = rpassword::prompt_password("Wi-Fi password: ")?;
    let payload = horys_core::yi_provisioning_qr_payload(&bind_key, &ssid, &password);
    let code = QrCode::new(payload.as_bytes())?;
    let image = code
        .render::<svg::Color>()
        .min_dimensions(768, 768)
        .quiet_zone(true)
        .build();

    fs::write(&output, image)?;
    println!("QR saved to {}", output.display());
    Ok(())
}
