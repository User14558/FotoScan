use image::RgbImage;
use serde::{Deserialize,Serialize};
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

// scanimage prefixes automatically selectable options with "auto|".
// Its word-list renderer may add another separator: "auto||75|150|...".
// Strip only this known prefix, never discard arbitrary unknown list values.
fn manual_constraint(spec:&str)->&str{
    let spec=spec.trim();
    if let Some(rest)=spec.strip_prefix("auto|"){
        let rest=rest.trim_start();
        rest.strip_prefix('|').unwrap_or(rest).trim()
    }else{spec}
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
        let spec=manual_constraint(rest.split(['[','(']).next().unwrap_or(""));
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

/// Physical scan area, relative to the scanner's own top-left origin.
#[derive(Clone,Copy,Debug,Default,PartialEq,Eq)]
pub enum ScanArea {
    #[default]
    Full,
    Half,
    Quarter,
}
impl ScanArea {
    pub fn from_id(id:&str)->Self{match id{"half"=>Self::Half,"quarter"=>Self::Quarter,_=>Self::Full}}
    pub fn id(self)->&'static str{match self{Self::Full=>"full",Self::Half=>"half",Self::Quarter=>"quarter"}}
    fn fractions(self)->(f64,f64){match self{Self::Full=>(1.,1.),Self::Half=>(1.,0.5),Self::Quarter=>(0.5,0.5)}}
}
#[derive(Clone,Copy,Debug,PartialEq,Eq,Serialize,Deserialize)]
enum GeometryUnit{Mm,Pixels}
#[derive(Clone,Copy,Debug,Serialize,Deserialize)]
struct Range{
    min:f64,
    max:f64,
    step:f64,
    unit:GeometryUnit,
}
impl Range {
    fn nearest(self,value:f64)->f64{
        let value=value.clamp(self.min,self.max);
        if self.step>0. {
            let last=((self.max-self.min)/self.step+1e-5).floor();
            let index=((value-self.min)/self.step).round().clamp(0.,last.max(0.));
            (self.min+index*self.step).clamp(self.min,self.max)
        }else{value}
    }
}
#[derive(Clone,Copy,Debug,Serialize,Deserialize)]
pub struct Geometry{left:Range,top:Range,right:Range,bottom:Range}
impl Geometry {
    pub fn is_pixels(self)->bool{self.right.unit==GeometryUnit::Pixels}
    pub fn valid(self)->bool{
        if [self.left,self.top,self.right,self.bottom].iter().any(|r|{
            !r.min.is_finite()||!r.max.is_finite()||!r.step.is_finite()||r.max<r.min||r.step<0.||r.unit!=self.right.unit
        })||self.right.max<=self.left.min||self.bottom.max<=self.top.min{return false;}
        let (w,h)=self.size(ScanArea::Quarter);
        let (fw,fh)=self.size(ScanArea::Full);
        w.is_finite()&&h.is_finite()&&fw.is_finite()&&fh.is_finite()&&w>0.&&h>0.&&w<fw&&h<fh
    }
    fn size(self,area:ScanArea)->(f64,f64){
        let (fx,fy)=area.fractions();
        let x=self.left.min;let y=self.top.min;
        let width=(self.right.max-x)*fx;let height=(self.bottom.max-y)*fy;
        // The constraints are for bottom-right coordinates; scanimage's
        // -x/-y switches expect distances from the selected top-left.
        (self.right.nearest(x+width)-x,self.bottom.nearest(y+height)-y)
    }
    fn args(self,area:ScanArea)->Result<Vec<String>,String>{
        let (width,height)=self.size(area);
        if width<=0.||height<=0.{
            return Err("Der gewählte Scanbereich kann vom Scanner nicht eingestellt werden.".into());
        }
        let number=|n:f64|{
            // No unit suffix: scanimage interprets its own option's native unit.
            let s=format!("{n:.6}");
            s.trim_end_matches('0').trim_end_matches('.').to_string()
        };
        Ok(vec!["-l".into(),number(self.left.min),"-t".into(),number(self.top.min),
            "-x".into(),number(width),"-y".into(),number(height)])
    }
    pub fn description(self,area:ScanArea)->String{
        let (w,h)=self.size(area);
        let unit=match self.right.unit{GeometryUnit::Mm=>"mm",GeometryUnit::Pixels=>"px"};
        format!("{w:.1} × {h:.1} {unit}").replace('.',",")
    }
}

// scanimage prints geometry as native numeric ranges, e.g.
// -l 0..216mm [0], -t 0..297mm [0], -x 0..216mm [216].
// Never guess dimensions from a scanner model, paper size, or defaults.
pub(crate) fn parse_geometry(help:&str)->Option<Geometry>{
    fn range(help:&str,option:&str)->Option<Range>{
        for line in help.lines(){
            let Some(rest)=line.trim_start().strip_prefix(option)else{continue;};
            if !rest.starts_with(char::is_whitespace)||rest.contains("[inactive]"){continue;}
            let spec=manual_constraint(rest.split(['[','(']).next()?);
            let (spec,unit)=if let Some(s)=spec.strip_suffix("mm"){(s,GeometryUnit::Mm)}
                else if let Some(s)=spec.strip_suffix("pel").or_else(||spec.strip_suffix("px")).or_else(||spec.strip_suffix("pixel")){(s,GeometryUnit::Pixels)}
                else{continue;};
            let (lo,hi)=spec.split_once("..")?;
            let min=lo.trim().parse::<f64>().ok()?;
            let max=hi.trim().parse::<f64>().ok()?;
            let step=rest.split_once("in steps of ").and_then(|(_,s)|s.split(')').next())
                .map(|s|s.trim().parse::<f64>().ok()).unwrap_or(Some(0.))?;
            if !min.is_finite()||!max.is_finite()||!step.is_finite()||max<min||step<0.{continue;}
            return Some(Range{min,max,step,unit});
        }
        None
    }
    let left=range(help,"-l")?;let top=range(help,"-t")?;
    let right=range(help,"-x")?;let bottom=range(help,"-y")?;
    if left.unit!=right.unit||top.unit!=right.unit||bottom.unit!=right.unit
        ||right.max<=left.min||bottom.max<=top.min{return None;}
    let geometry=Geometry{left,top,right,bottom};
    // Only advertise all area choices if the driver supports a useful quarter.
    let (w,h)=geometry.size(ScanArea::Quarter);
    let (full_w,full_h)=geometry.size(ScanArea::Full);
    if w<=0.||h<=0.||w>=full_w||h>=full_h{return None;}
    Some(geometry)
}

#[derive(Clone,Debug,Serialize,Deserialize)]
pub struct Capabilities{
    pub resolutions:Vec<u32>,
    pub geometry:Option<Geometry>,
    // The device's current DPI at the time the geometry was reported.
    pub geometry_dpi:Option<u32>,
}
impl Capabilities{
    pub fn valid(&self)->bool{
        !self.resolutions.is_empty()&&self.resolutions.iter().all(|&dpi|(1..=65535).contains(&dpi))
            &&self.resolutions.windows(2).all(|p|p[0]<p[1])
            &&self.geometry.is_none_or(|g|g.valid())
    }
}
fn reported_resolution(help:&str)->Option<u32>{
    help.lines().map(str::trim).filter_map(|line|{
        let rest=line.strip_prefix("--resolution")?;
        if !rest.starts_with(char::is_whitespace)||rest.contains("[inactive]"){return None;}
        let value=rest.split_once('[')?.1.split_once(']')?.0.trim().trim_end_matches("dpi").trim().parse::<f64>().ok()?;
        if value.is_finite()&&(1.0..=65535.).contains(&value)&&(value-value.round()).abs()<1e-6{Some(value.round() as u32)}else{None}
    }).next()
}

// A network backend can emit HTML or non-UTF-8 diagnostics ahead of the
// actual option list. Keep the whole bounded response and decode lossily
// rather than losing all ASCII option lines on the first invalid byte.
fn read_option_text(file:&mut File)->Result<String,String>{
    const LIMIT:usize=8*1024*1024;
    file.seek(SeekFrom::Start(0)).map_err(|e|e.to_string())?;
    let mut bytes=Vec::new();
    file.take((LIMIT+1) as u64).read_to_end(&mut bytes).map_err(|e|e.to_string())?;
    if bytes.len()>LIMIT{return Err("Scanner-Eigenschaften enthalten ungewöhnlich viele Daten.".into());}
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn help_options(device:&str,dpi:Option<u32>,cancel:&AtomicBool)->Result<String,String>{
    let mut out=tempfile::tempfile().map_err(|e|e.to_string())?;
    let mut err=tempfile::tempfile().map_err(|e|e.to_string())?;
    let mut command=Command::new("scanimage");
    command.args(["-d",device,"--mode","Color"]);
    if let Some(dpi)=dpi{command.args(["--resolution",&dpi.to_string()]);}
    let mut child=command.arg("--help")
        .env("LC_ALL","C").stdin(Stdio::null())
        .stdout(Stdio::from(out.try_clone().map_err(|e|e.to_string())?))
        .stderr(Stdio::from(err.try_clone().map_err(|e|e.to_string())?))
        .spawn().map_err(|e|format!("Scanner-Eigenschaften konnten nicht abgefragt werden: {e}"))?;
    let status=wait(&mut child,cancel,Duration::from_secs(60),||{})?;
    if !status.success(){return Err(format!("Scanner-Eigenschaften konnten nicht abgefragt werden: {}",read_text(&mut err).trim()));}
    let mut help=read_option_text(&mut out)?;help.push('\n');help.push_str(&read_option_text(&mut err)?);
    Ok(help)
}

pub fn capabilities(device:&str,preferred:u32,cancel:&AtomicBool)->Result<Capabilities,String>{
    let help=help_options(device,None,cancel)?;
    let resolutions=parse_resolutions(&help,preferred);
    if resolutions.is_empty(){
        let reported=help.lines().map(str::trim).find(|line|{
            line.strip_prefix("--resolution").is_some_and(|rest|rest.starts_with(char::is_whitespace))
        }).map(|line|line.chars().take(240).collect::<String>());
        let detail=reported.map(|line|format!(" Gemeldete Option: {line}")).unwrap_or_else(||" Keine --resolution-Option gemeldet.".into());
        return Err(format!("Der Scanner meldet keine auswertbaren Farbscan-Auflösungen.{detail} Bitte Scanner erneut suchen."));
    }
    Ok(Capabilities{resolutions,geometry:parse_geometry(&help),geometry_dpi:reported_resolution(&help)})
}

pub fn geometry_at_dpi(device:&str,dpi:u32,cancel:&AtomicBool)->Result<Option<Geometry>,String>{
    let help=help_options(device,Some(dpi),cancel)?;
    Ok(parse_geometry(&help))
}

fn area_arguments(geometry:Option<Geometry>,area:ScanArea)->Result<Vec<String>,String>{
    match (geometry,area){
        (Some(g),area)=>g.args(area),
        (None,ScanArea::Full)=>Ok(Vec::new()),
        (None,_)=>Err("Der Scanner meldet bei dieser Auflösung keinen einstellbaren Scanbereich. Bitte Voll oder eine andere Scanauflösung wählen.".into()),
    }
}

// scanimage writes a lossless PNM to stdout; do not encode to JPEG before cropping.
pub fn scan(
    device: &str,
    dpi: u32,
    area: ScanArea,
    geometry: Option<Geometry>,
    cancel: &AtomicBool,
    mut progress: impl FnMut(f64),
) -> Result<RgbImage, String> {
    // Use the scanner-specific cached geometry. Do not query --help here.
    let area_args=area_arguments(geometry,area)?;
    if cancel.load(Ordering::Acquire){return Err("Scan abgebrochen.".into());}
    let data = tempfile::NamedTempFile::new().map_err(|e| e.to_string())?;
    let log = tempfile::NamedTempFile::new().map_err(|e| e.to_string())?;
    let mut read_log = File::open(log.path()).map_err(|e| e.to_string())?;
    let mut child = Command::new("scanimage")
        .args(["-d", device, "--format=pnm", "--mode", "Color", "--resolution", &dpi.to_string(), "--progress"])
        .args(&area_args)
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
        return Err(format!("Scan fehlgeschlagen: {}. Falls sich Scanner-Eigenschaften geändert haben, bitte Scanner suchen.", read_text(&mut read_log).trim()));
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
    #[test]
    fn pixma_auto_prefix_is_supported_in_resolution_and_geometry(){
        // Real scanimage syntax for SANE_CAP_AUTOMATIC+word-list options.
        let help="  Scan mode:\n    --resolution auto||75|150|300|600|1200|2400|4800dpi [75]\n    --mode auto|Color|Gray|Lineart [Color]\n  Geometry:\n    -l auto|0..216.069mm [0]\n    -t auto|0..297.01mm [0]\n    -x auto|0..216.069mm [216.069]\n    -y auto|0..297.01mm [297.01]";
        let resolutions=parse_resolutions(help,600);
        assert_eq!(resolutions,vec![75,150,300,600,1200,2400,4800]);
        assert_eq!(reported_resolution(help),Some(75));
        let g=parse_geometry(help).unwrap();
        assert_eq!(g.size(ScanArea::Full),(216.069,297.01));
        let (w,h)=g.size(ScanArea::Quarter);
        assert!((w-108.0345).abs()<0.00001);
        assert!((h-148.505).abs()<0.00001);
        assert_eq!(parse_resolutions(" --resolution auto|75|150|300dpi [75]",600),vec![75,150,300]);
        assert_eq!(parse_resolutions(" --resolution auto|150..600dpi (in steps of 150) [300]",600),vec![150,300,600]);
        assert!(parse_resolutions(" --resolution auto||75|bad|600dpi [75]",600).is_empty());
        assert!(parse_resolutions(" --resolution auto||75|150dpi [inactive]",600).is_empty());
    }
    #[test]
    fn option_read_preserves_ascii_after_invalid_utf8(){
        use std::io::Write;
        let mut file=tempfile::tempfile().unwrap();
        file.write_all(b"\xff<html>unrelated</html>\n  --resolution auto||75|150|300dpi [75]\n").unwrap();
        let help=read_option_text(&mut file).unwrap();
        assert_eq!(parse_resolutions(&help,600),vec![75,150,300]);
    }
    #[test]
    fn scan_area_uses_maximum_not_default_dimensions(){
        let help="  -l 0..216mm [0]\n  -t 0..297mm [0]\n  -x 0..216mm [100]\n  -y 0..297mm [150]";
        let g=parse_geometry(help).unwrap();
        assert_eq!(g.size(ScanArea::Full),(216.,297.));
        assert_eq!(g.size(ScanArea::Half),(216.,148.5));
        assert_eq!(g.size(ScanArea::Quarter),(108.,148.5));
        assert_eq!(g.args(ScanArea::Quarter).unwrap(),["-l","0","-t","0","-x","108","-y","148.5"]);
    }
    #[test]
    fn scan_area_handles_nonzero_origins_steps_and_unsupported_geometry(){
        let help="  -l 2..220mm [3]\n  -t 4..304mm [9]\n  -x 0..220mm (in steps of 2) [120]\n  -y 0..304mm (in steps of 2) [150]";
        let g=parse_geometry(help).unwrap();
        assert_eq!(g.size(ScanArea::Full),(218.,300.));
        assert_eq!(g.size(ScanArea::Half),(218.,150.));
        assert_eq!(g.size(ScanArea::Quarter),(110.,150.));
        assert_eq!(g.args(ScanArea::Half).unwrap(),["-l","2","-t","4","-x","218","-y","150"]);
        assert!(parse_geometry(&help.replace("[150]","[inactive]")).is_none());
        assert!(area_arguments(None,ScanArea::Full).unwrap().is_empty());
        assert!(area_arguments(None,ScanArea::Quarter).is_err());
        let px=parse_geometry(" -l 0..800pel [0]\n -t 0..1200pel [0]\n -x 0..800pel [800]\n -y 0..1200pel [1200]").unwrap();
        assert_eq!(px.size(ScanArea::Quarter),(400.,600.));
    }
    #[test]
    #[ignore="requires the SANE virtual test backend"]
    fn sane_virtual_scan_area(){
        let cancel=AtomicBool::new(false);
        let caps=capabilities("test:0",50,&cancel).unwrap();
        assert!(caps.geometry.is_some(),"missing geometry: {:?}",caps);
        let dpi=*caps.resolutions.iter().min_by_key(|&&d|d.abs_diff(50)).unwrap();
        let geometry=if caps.geometry.is_some_and(|g|g.is_pixels())&&caps.geometry_dpi!=Some(dpi){
            geometry_at_dpi("test:0",dpi,&cancel).unwrap()
        }else{caps.geometry};
        let full=scan("test:0",dpi,ScanArea::Full,geometry,&cancel,|_|{}).unwrap();
        let half=scan("test:0",dpi,ScanArea::Half,geometry,&cancel,|_|{}).unwrap();
        let quarter=scan("test:0",dpi,ScanArea::Quarter,geometry,&cancel,|_|{}).unwrap();
        assert_eq!(full.width(),half.width());
        assert!(full.height().abs_diff(half.height()*2)<=2);
        assert!(full.width().abs_diff(quarter.width()*2)<=2);
        assert!(full.height().abs_diff(quarter.height()*2)<=2);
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
