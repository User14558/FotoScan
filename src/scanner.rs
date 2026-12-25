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

// Backends may write discovery diagnostics or HTML to stdout. Frame the
// actual scanimage -f records so even a prefix on the same line cannot
// become part of a device identifier.
const DEVICE_BEGIN:&str="FOTOSCAN_DEVICE_BEGIN\t";
const DEVICE_END:&str="\tFOTOSCAN_DEVICE_END";
const DEVICE_FORMAT:&str="FOTOSCAN_DEVICE_BEGIN\t%d\t%v\t%m\tFOTOSCAN_DEVICE_END%n";

fn parse_devices(text:&str) -> Vec<Device> {
    let mut devices=Vec::<Device>::new();
    for chunk in text.split(DEVICE_BEGIN).skip(1) {
        let Some((record,_))=chunk.split_once(DEVICE_END) else{continue;};
        let mut parts=record.split('\t');
        let (Some(id),Some(make),Some(model))=(parts.next(),parts.next(),parts.next()) else{continue;};
        if parts.next().is_some() || id.trim().is_empty() ||
            id.chars().any(|c|c.is_control()||matches!(c,'<'|'>'|'\u{fffd}')) ||
            make.chars().any(char::is_control) || model.chars().any(char::is_control) {
            continue;
        }
        // Preserve the exact backend identifier (including spaces/URLs).
        if !devices.iter().any(|d|d.id==id) {
            devices.push(Device{id:id.into(),make:make.trim().into(),model:model.trim().into()});
        }
    }
    devices
}

/// Migrate a device ID saved by the old unframed discovery parser only
/// if the suffix after the accidental HTML exactly matches a listed ID.
pub fn preferred_device<'a>(devices:&'a [Device],saved:&str)->Option<&'a Device>{
    devices.iter().find(|d|d.id==saved).or_else(||{
        if !saved.contains('<'){return None;}
        let (_,id)=saved.rsplit_once('>')?;
        devices.iter().find(|d|d.id==id)
    }).or_else(||devices.first())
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
        .args(["-f", DEVICE_FORMAT])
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
    // Discovery output can contain an entire unrelated HTML document.
    // Read up to a generous explicit limit; avoid silently losing trailing records.
    const LIMIT:usize=8*1024*1024;
    out.seek(SeekFrom::Start(0)).map_err(|e|e.to_string())?;
    let mut bytes=Vec::new();
    out.take((LIMIT+1) as u64).read_to_end(&mut bytes).map_err(|e|e.to_string())?;
    if bytes.len()>LIMIT {return Err("Scanner-Suche lieferte ungewöhnlich viele Daten.".into());}
    Ok(parse_devices(&String::from_utf8_lossy(&bytes)))
}

// SANE advertises the resolution constraint for the selected device and mode.
// scanimage --help reports either a word list, a range, or a single value.
fn parse_resolutions(text:&str,preferred:u32)->Vec<u32>{
    fn number(s:&str)->Option<f64>{
        let s=s.trim().trim_end_matches("dpi").trim();
        s.parse::<f64>().ok().filter(|n|n.is_finite()&&*n>0.)
    }
    fn integer(n:f64)->Option<u32>{
        if n>=1.&&n<=65535.&&(n-n.round()).abs()<1e-6{Some(n.round() as u32)}else{None}
    }
    for line in text.lines(){
        let line=line.trim_start();
        let Some(rest)=line.strip_prefix("--resolution") else{continue;};
        if !rest.starts_with(char::is_whitespace){continue;}
        if rest.contains("[inactive]"){continue;}
        let spec=rest.split(['[','(']).next().unwrap_or("").trim();
        let mut values=Vec::new();
        if let Some((lo,hi))=spec.split_once(".."){
            let (Some(lo),Some(hi))=(number(lo),number(hi))else{continue;};
            if lo>hi||hi>65535.{continue;}
            let step=rest.split_once("in steps of ").and_then(|(_,s)|s.split(')').next()).and_then(number);
            let valid=|n:u32|{
                let x=n as f64;
                x>=lo-1e-6&&x<=hi+1e-6&&step.is_none_or(|step|{
                    let q=(x-lo)/step;(q-q.round()).abs()<1e-5
                })
            };
            // Include the true first/last supported integer, common photographic
            // densities, current backend default and the saved preference.
            let mut candidates=(lo.ceil() as u32..=hi.floor() as u32).filter(|n|valid(*n));
            if let Some(first)=candidates.next(){
                values.push(first);
                if let Some(last)=candidates.next_back(){values.push(last);}
            }
            values.extend([75,100,150,200,300,400,600,800,1200,1600,2400,3200,4800,6400,9600,19200,preferred].into_iter().filter(|n|valid(*n)));
            if let Some(n)=rest.split_once('[').and_then(|(_,s)|s.split(']').next()).and_then(number).and_then(integer).filter(|n|valid(*n)){values.push(n);}
            if hi-lo<=64.{values.extend((lo.ceil() as u32..=hi.floor() as u32).filter(|n|valid(*n)));}
        }else{
            // A word list must be understood completely, never guess a limit.
            let Some(list)=spec.split('|').map(|s|number(s).and_then(integer)).collect::<Option<Vec<_>>>()else{continue;};
            values=list;
        }
        values.sort_unstable();values.dedup();
        if !values.is_empty(){return values;}
    }
    Vec::new()
}

pub fn resolutions(device:&str,preferred:u32,cancel:&AtomicBool)->Result<Vec<u32>,String>{
    let mut out=tempfile::tempfile().map_err(|e|e.to_string())?;
    let mut err=tempfile::tempfile().map_err(|e|e.to_string())?;
    let mut child=Command::new("scanimage")
        .args(["-d",device,"--mode","Color","--help"])
        .env("LC_ALL","C").stdin(Stdio::null())
        .stdout(Stdio::from(out.try_clone().map_err(|e|e.to_string())?))
        .stderr(Stdio::from(err.try_clone().map_err(|e|e.to_string())?))
        .spawn().map_err(|e|format!("Scanner-Auflösungen konnten nicht abgefragt werden: {e}"))?;
    let status=wait(&mut child,cancel,Duration::from_secs(60),||{})?;
    if !status.success(){return Err(format!("Scanner-Auflösungen konnten nicht abgefragt werden: {}",read_text(&mut err).trim()));}
    let mut help=read_text(&mut out);help.push('\n');help.push_str(&read_text(&mut err));
    let values=parse_resolutions(&help,preferred);
    if values.is_empty(){Err("Der Scanner meldet keine auswertbaren Farbscan-Auflösungen. Bitte Scanner erneut suchen.".into())}else{Ok(values)}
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
    // Large high-DPI PNM scans can exceed image's default 512 MiB limit.
    // Raise it only when Linux reports enough available RAM for decoding,
    // the original image, and subsequent processing.
    let bytes=data.as_file().metadata().map_err(|e|e.to_string())?.len();
    let mut limits=image::Limits::default();
    if let Some(available)=std::fs::read_to_string("/proc/meminfo").ok().and_then(|s|{
        s.lines().find(|l|l.starts_with("MemAvailable:"))?.split_whitespace().nth(1)?.parse::<u64>().ok()
    }).map(|kb|kb.saturating_mul(1024)){
        let budget=available/3;
        if bytes>budget{
            return Err(format!("Der Scan benötigt zu viel Arbeitsspeicher ({} MiB Rohdaten). Bitte niedrigere Scanauflösung wählen.",bytes/(1024*1024)));
        }
        limits.max_alloc=Some(budget.max(limits.max_alloc.unwrap_or(0)));
    }
    let mut reader=image::ImageReader::with_format(
        std::io::BufReader::new(File::open(data.path()).map_err(|e| e.to_string())?),
        image::ImageFormat::Pnm,
    );
    reader.limits(limits);
    reader.decode()
    .map(|img| img.into_rgb8())
    .map_err(|e| format!("Scanbild konnte nicht gelesen werden: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scanner_resolution_lists_and_ranges(){
        assert_eq!(parse_resolutions("  --resolution 75|150|300|600|1200|2400|4800dpi [300]",600),vec![75,150,300,600,1200,2400,4800]);
        assert_eq!(parse_resolutions("  --resolution 150|300dpi [300]",4800),vec![150,300]);
        assert_eq!(parse_resolutions("  --resolution 300.0dpi [300]",600),vec![300]);
        let range=parse_resolutions("  --resolution 50..1200dpi (in steps of 1) [100]",350);
        assert!(range.contains(&350));assert_eq!(range.first(),Some(&50));assert_eq!(range.last(),Some(&1200));
        let stepped=parse_resolutions("  --resolution 100..1050dpi (in steps of 100) [300]",450);
        assert_eq!(stepped.last(),Some(&1000));assert!(!stepped.contains(&450));
        assert!(parse_resolutions("  --resolution 75|bad|600dpi [300]",600).is_empty());
        assert!(parse_resolutions("  --resolution 300dpi [inactive]",600).is_empty());
        assert!(parse_resolutions("  --x-resolution 300dpi [300]",600).is_empty());
    }
    fn record(id:&str,make:&str,model:&str)->String{
        format!("{DEVICE_BEGIN}{id}\t{make}\t{model}{DEVICE_END}\n")
    }
    #[test]
    fn separates_sane_vendor_and_model() {
        let input=format!("{}{}{}invalid\n",
            record("pixma:04A91912","Canon","CanoScan LiDE 400"),
            record("other:0","Example Brand","Model with spaces"),
            record("unknown:1","",""));
        let devices=parse_devices(&input);
        assert_eq!(devices.len(),3);
        assert_eq!(devices[0].id,"pixma:04A91912");
        assert_eq!(devices[0].make,"Canon");
        assert_eq!(devices[0].model,"CanoScan LiDE 400");
        assert_eq!(devices[1].make,"Example Brand");
        assert_eq!(devices[1].model,"Model with spaces");
        assert!(devices[2].name().is_empty());
    }
    #[test]
    fn excludes_html_and_diagnostics_without_losing_usb_or_network_devices() {
        let html="<HTML>\n<body><noscript>Aktivieren Sie die JavaScript-Einstellung des Browsers.</noscript></body></HTML>";
        let usb=record("pixma:04A91912_TEST001","CANON","CanoScan LiDE 400");
        let network=record("escl:https://192.0.2.10:443","Epson","XP-7100 Series");
        let input=format!("warning\twith\ttabs\n{html}{usb}unexpected text{network}{usb}trailing diagnostic\n");
        let devices=parse_devices(&input);
        assert_eq!(devices.len(),2);
        assert_eq!(devices[0].id,"pixma:04A91912_TEST001");
        assert_eq!(devices[0].name(),"CANON CanoScan LiDE 400");
        assert_eq!(devices[1].id,"escl:https://192.0.2.10:443");
        assert_eq!(devices[1].name(),"Epson XP-7100 Series");
        assert_eq!(preferred_device(&devices,"escl:https://192.0.2.10:443").unwrap().id,devices[1].id);
        let reversed=vec![devices[1].clone(),devices[0].clone()];
        assert_eq!(preferred_device(&reversed,&format!("{html}pixma:04A91912_TEST001")).unwrap().id,devices[0].id);
    }
    #[test]
    fn ignores_incomplete_or_corrupt_records_but_preserves_full_backend_names() {
        let valid=record("airscan:e0:Epson XP-7100 Series","Epson","XP-7100 Series");
        let input=format!("{DEVICE_BEGIN}broken\n{}{}{}",record("<HTML>pixma:wrong","Canon","Model"),record("","Unknown","Empty"),valid);
        let devices=parse_devices(&input);
        assert_eq!(devices.len(),1);
        assert_eq!(devices[0].id,"airscan:e0:Epson XP-7100 Series");
    }
}
