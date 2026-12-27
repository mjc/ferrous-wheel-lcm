//! Offline factory packaging and direct bench UART sender. No SWD writes.
use lcm_fw::recovery::{KEY_OFFSET, Key, REQUEST, SLOT, Slots, image, reply, selected};
use std::{
    env, fs,
    io::{Read, Write},
    time::{Duration, Instant},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn package(key: &Key, version: u32, a: &str, b: &str) -> Result<Slots> {
    let make = |slot, path: &str| -> Result<_> {
        let body = fs::read(path)?;
        if body.get(192..200) != Some(b"PVAPP001") {
            return Err("wrong PintV app marker".into());
        }
        image(key, slot, version, &body)
            .ok_or_else(|| format!("invalid slot {slot} image or version").into())
    };
    Ok([make(0, a)?, make(1, b)?])
}

fn create(loader: &str, output: &str, version: u32, a: &str, b: &str) -> Result<()> {
    let mut boot = fs::read(loader)?;
    if !(200..=KEY_OFFSET).contains(&boot.len()) || &boot[192..200] != b"PVLDR001" {
        return Err("invalid PintV loader".into());
    }
    let mut key = [0; 32];
    getrandom::fill(&mut key).map_err(|_| "key generation failed")?;
    let images = package(&key, version, a, b)?;
    boot.resize(KEY_OFFSET, 0xff);
    boot.extend(key);
    boot.extend(images[0]);
    boot.extend([0xff; SLOT]);
    let mut options = fs::OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.create_new(true).write(true).open(output)?;
    file.write_all(&boot)?;
    file.sync_all()?;
    eprintln!("Private factory image created. Keep it offline. It contains the device key.");
    Ok(())
}

fn send(mut port: impl Read + Write, key: &Key, images: &Slots) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(90);
    let mut r = [0; REQUEST];
    let mut used = 0;
    let mut sent = false;
    while Instant::now() < deadline {
        match port.read_exact(&mut r[used..=used]) {
            Ok(()) => (),
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                ) =>
            {
                used = 0;
                continue;
            }
            Err(e) => return Err(e.into()),
        }
        if used == 0 && r[0] != 2 {
            continue;
        }
        used += 1;
        if used < REQUEST {
            continue;
        }
        used = 0;
        match reply(key, images, &r) {
            Err("invalid loader request") => continue,
            Err(reason) => return Err(reason.into()),
            Ok(None) if sent => {
                eprintln!("Loader reported installation. Verify the running board separately.");
                return Ok(());
            }
            Ok(None) => continue,
            Ok(Some(frame)) => {
                port.write_all(&frame)?;
                port.flush()?;
                sent = true;
            }
        }
    }
    Err("no installation confirmation before timeout".into())
}

fn main() -> Result<()> {
    let args: Vec<_> = env::args().collect();
    let [_, cmd, source, version, a, b, dest] = args.as_slice() else {
        return Err("expected factory LOADER VERSION APP_A APP_B PRIVATE_BIN or uart PRIVATE_BIN VERSION APP_A APP_B PORT".into());
    };
    let version = version.parse()?;
    match cmd.as_str() {
        "factory" => create(source, dest, version, a, b),
        "uart" => {
            let factory = fs::read(source)?;
            if factory.len() != 16384 || &factory[192..200] != b"PVLDR001" {
                return Err("invalid factory image".into());
            }
            let key: &Key = factory[KEY_OFFSET..8192].try_into()?;
            let mut initial = [[0; SLOT]; 2];
            initial[0].copy_from_slice(&factory[8192..8192 + SLOT]);
            selected(key, &initial).ok_or("factory image verification failed")?;
            let images = package(key, version, a, b)?;
            #[cfg(unix)]
            if let Some(path) = dest.strip_prefix("unix:") {
                let socket = std::os::unix::net::UnixStream::connect(path)?;
                socket.set_read_timeout(Some(Duration::from_millis(250)))?;
                return send(socket, key, &images);
            }
            let port = serialport::new(dest, 115200)
                .timeout(Duration::from_millis(250))
                .open()?;
            send(port, key, &images)
        }
        _ => Err("expected factory or uart".into()),
    }
}
