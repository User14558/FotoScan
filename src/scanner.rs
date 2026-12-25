use image::RgbImage;
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

#[derive(Debug, Clone)]
pub struct Device {
    pub id: String,
    pub make: String,
    pub model: String,
}
impl Device {
    pub fn name(&self) -> String {
        format!("{} {}", self.make, self.model).trim().to_string()
    }
}

// Capture metadata alongside the scan, not at export time or from the
// currently selected scanner (which may have changed since scanning).
#[derive(Debug, Clone)]
pub struct ScanInfo {
    pub device: Device,
    pub digitized: chrono::NaiveDateTime,
}

fn parse_devices(text:&str) -> Vec<Device> {
    text.lines().filter_map(|line| {
        let mut parts=line.splitn(3,'\t');
        let id=parts.next()?;
        let make=parts.next()?;
        let model=parts.next()?;
        if id.trim().is_empty() {return None;}
        Some(Device {id:id.into(),make:make.trim().into(),model:model.trim().into()})
    }).collect()
}

fn wait(
    child: &mut std::process::Child,
    cancel: &AtomicBool,
    limit: Duration,
    mut tick: impl FnMut(),
) -> Result<std::process::ExitStatus, String> {
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            return Ok(status);
        }
        if cancel.load(Ordering::Acquire) || start.elapsed() > limit {
            let _ = child.kill();
            let _ = child.wait();
            return Err(if cancel.load(Ordering::Acquire) {
                "Vorgang abgebrochen.".into()
            } else {
                "Zeitlimit für Scanner überschritten.".into()
            });
        }
        tick();
        thread::sleep(Duration::from_millis(100));
    }
}

fn read_text(file: &mut File) -> String {
    let mut text = String::new();
    if file.seek(SeekFrom::Start(0)).is_ok() {
        let _ = file.take(256 * 1024).read_to_string(&mut text);
    }
    text
}

pub fn devices(cancel: &AtomicBool) -> Result<Vec<Device>, String> {
    let mut out = tempfile::tempfile().map_err(|e| e.to_string())?;
    let mut err = tempfile::tempfile().map_err(|e| e.to_string())?;
    let mut child = Command::new("scanimage")
        .args(["-f", "%d\t%v\t%m%n"])
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::from(out.try_clone().map_err(|e| e.to_string())?))
        .stderr(Stdio::from(err.try_clone().map_err(|e| e.to_string())?))
        .spawn()
        .map_err(|e| format!("scanimage konnte nicht gestartet werden: {e}. Ist SANE installiert?"))?;
    let status = wait(&mut child, cancel, Duration::from_secs(60), || {})?;
    if !status.success() {
        return Err(format!("Scanner-Suche fehlgeschlagen: {}", read_text(&mut err)));
    }
    Ok(parse_devices(&read_text(&mut out)))
}

// scanimage writes a lossless PNM to stdout; do not encode to JPEG before cropping.
pub fn scan(
    device: &str,
    dpi: u32,
    cancel: &AtomicBool,
    mut progress: impl FnMut(f64),
) -> Result<RgbImage, String> {
    let data = tempfile::NamedTempFile::new().map_err(|e| e.to_string())?;
    let log = tempfile::NamedTempFile::new().map_err(|e| e.to_string())?;
    let mut read_log = File::open(log.path()).map_err(|e| e.to_string())?;
    let mut child = Command::new("scanimage")
        .args(["-d", device, "--format=pnm", "--mode", "Color", "--resolution", &dpi.to_string(), "--progress"])
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::from(data.reopen().map_err(|e| e.to_string())?))
        .stderr(Stdio::from(log.reopen().map_err(|e| e.to_string())?))
        .spawn()
        .map_err(|e| format!("Scan konnte nicht gestartet werden: {e}"))?;
    let mut last = -1.0;
    let status = wait(&mut child, cancel, Duration::from_secs(20 * 60), || {
        // scanimage reports progress on stderr using carriage returns.
        let text = read_text(&mut read_log);
        if let Some(percent) = text.split('%').rev().nth(1).and_then(|part| {
            part.split_whitespace().last()?.parse::<f64>().ok()
        }) {
            if (0.0..=100.0).contains(&percent) && percent != last {
                last = percent;
                progress(percent / 100.0);
            }
        }
    })?;
    if !status.success() {
        return Err(format!("Scan fehlgeschlagen: {}", read_text(&mut read_log).trim()));
    }
    if cancel.load(Ordering::Acquire) {
        return Err("Scan abgebrochen.".into());
    }
    image::ImageReader::with_format(
        std::io::BufReader::new(File::open(data.path()).map_err(|e| e.to_string())?),
        image::ImageFormat::Pnm,
    )
    .decode()
    .map(|img| img.into_rgb8())
    .map_err(|e| format!("Scanbild konnte nicht gelesen werden: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn separates_sane_vendor_and_model() {
        let devices=parse_devices("pixma:04A91912\tCanon\tCanoScan LiDE 400\nother:0\tExample Brand\tModel with spaces\nunknown:1\t\t\ninvalid\n");
        assert_eq!(devices.len(),3);
        assert_eq!(devices[0].id,"pixma:04A91912");
        assert_eq!(devices[0].make,"Canon");
        assert_eq!(devices[0].model,"CanoScan LiDE 400");
        assert_eq!(devices[1].make,"Example Brand");
        assert_eq!(devices[1].model,"Model with spaces");
        assert!(devices[2].name().is_empty());
    }
}
