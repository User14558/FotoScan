use image::{Rgb,RgbImage};
use serde::{Deserialize,Serialize};
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    os::unix::fs::FileExt,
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
}
impl ScanArea {
    pub fn from_id(id:&str)->Self{match id{"half"=>Self::Half,_=>Self::Full}}
    pub fn id(self)->&'static str{match self{Self::Full=>"full",Self::Half=>"half"}}
    fn fractions(self)->(f64,f64){match self{Self::Full=>(1.,1.),Self::Half=>(1.,0.5)}}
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
        let (w,h)=self.size(ScanArea::Half);
        let (fw,fh)=self.size(ScanArea::Full);
        w.is_finite()&&h.is_finite()&&fw.is_finite()&&fh.is_finite()&&w>0.&&h>0.&&w==fw&&h<fh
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
    pub fn estimated_pixels(self,area:ScanArea,dpi:u32)->u64{
        let (w,h)=self.size(area);
        let factor=if self.is_pixels(){1.}else{dpi as f64/25.4};
        ((w*factor).ceil() as u64).saturating_mul((h*factor).ceil() as u64)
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
    // Full and half height use the same width; only the height changes.
    geometry.valid().then_some(geometry)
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

// Read the binary PNM as it grows without buffering the full image in RAM.
// The finished scan is still decoded normally at full resolution.
const LIVE_MAX_SIDE:u32=1200;
const LIVE_EMPTY:Rgb<u8>=Rgb([38,43,48]);
#[derive(Clone,Copy,Debug)]
struct PnmHeader{
    width:u32,
    height:u32,
    max:u32,
    channels:usize,
    sample_bytes:usize,
    data_offset:u64,
    row_bytes:usize,
}
fn pnm_header(bytes:&[u8])->Option<PnmHeader>{
    fn token<'a>(bytes:&'a [u8],pos:&mut usize)->Option<&'a [u8]>{
        loop{
            while bytes.get(*pos).is_some_and(|b|b.is_ascii_whitespace()){*pos+=1;}
            if bytes.get(*pos)==Some(&b'#'){
                while *bytes.get(*pos)?!=b'\n'{*pos+=1;}
            }else{break;}
        }
        let start=*pos;
        while bytes.get(*pos).is_some_and(|b|!b.is_ascii_whitespace()&&*b!=b'#'){*pos+=1;}
        // Require a terminator: the writer may still be writing this token.
        if start==*pos||*pos>=bytes.len(){None}else{Some(&bytes[start..*pos])}
    }
    let mut pos=0;
    let channels=match token(bytes,&mut pos)?{b"P6"=>3,b"P5"=>1,_=>return None};
    let number=|t:&[u8]|std::str::from_utf8(t).ok()?.parse::<u32>().ok();
    let width=number(token(bytes,&mut pos)?)?;
    let height=number(token(bytes,&mut pos)?)?;
    let max=number(token(bytes,&mut pos)?)?;
    if width==0||height==0||max==0||max>65535{return None;}
    // Consume exactly the single separator after maxval, NOT arbitrary
    // whitespace or comments: those bytes can already be image pixels.
    let delimiter=*bytes.get(pos)?;
    if !delimiter.is_ascii_whitespace(){return None;}
    pos+=1;
    if delimiter==b'\r'{
        if *bytes.get(pos)?==b'\n'{pos+=1;}
    }
    let sample_bytes=if max>255{2}else{1};
    let row_bytes=(width as usize).checked_mul(channels)?.checked_mul(sample_bytes)?;
    if row_bytes>32*1024*1024{return None;}
    Some(PnmHeader{width,height,max,channels,sample_bytes,data_offset:pos as u64,row_bytes})
}
struct LivePreview{
    header:Option<PnmHeader>,
    image:Option<RgbImage>,
    row:Vec<u8>,
    next_y:u32,
    disabled:bool,
}
impl LivePreview{
    fn new()->Self{
        Self{header:None,image:None,row:Vec::new(),next_y:0,disabled:false}
    }
    fn poll(&mut self,file:&File)->Option<(RgbImage,f64)>{
        if self.disabled{return None;}
        if self.header.is_none(){
            // PNM headers are short; a malformed or extremely large header
            // merely disables the optional preview, never the main scan.
            let mut buf=vec![0;64*1024];
            let n=file.read_at(&mut buf,0).ok()?;
            if let Some(header)=pnm_header(&buf[..n]){
                let scale=(LIVE_MAX_SIDE as f64/header.width.max(header.height) as f64).min(1.);
                let w=(header.width as f64*scale).round().max(1.) as u32;
                let h=(header.height as f64*scale).round().max(1.) as u32;
                self.image=Some(RgbImage::from_pixel(w,h,LIVE_EMPTY));
                self.row.resize(header.row_bytes,0);
                self.header=Some(header);
            }else{
                if n==buf.len(){self.disabled=true;}
                return None;
            }
        }
        let header=self.header?;
        let image=self.image.as_mut()?;
        let (w,h)=image.dimensions();
        let complete_rows=(file.metadata().ok()?.len().saturating_sub(header.data_offset)/header.row_bytes as u64).min(header.height as u64) as u32;
        let old_y=self.next_y;
        while self.next_y<h{
            let sy=((2*self.next_y as u64+1)*header.height as u64/(2*h as u64)) as u32;
            if sy>=complete_rows{break;}
            let offset=header.data_offset+sy as u64*header.row_bytes as u64;
            if file.read_exact_at(&mut self.row,offset).is_err(){break;}
            for x in 0..w{
                let sx=((2*x as u64+1)*header.width as u64/(2*w as u64)) as usize;
                let sample=|c:usize| {
                    let i=(sx*header.channels+c)*header.sample_bytes;
                    let raw=if header.sample_bytes==2{u16::from_be_bytes([self.row[i],self.row[i+1]]) as u32}else{self.row[i] as u32};
                    ((raw.min(header.max)*255+header.max/2)/header.max) as u8
                };
                let color=if header.channels==1{[sample(0);3]}else{[sample(0),sample(1),sample(2)]};
                image.put_pixel(x,self.next_y,Rgb(color));
            }
            self.next_y+=1;
        }
        if self.next_y==old_y{None}else{Some((image.clone(),complete_rows as f64/header.height as f64))}
    }
}

const AUTO_MARGIN_MM:f32=10.;
struct EarlyPhoto{
    last:Option<crate::photos::Region>,
    checked_rows:u32,
}
impl EarlyPhoto{
    fn new()->Self{Self{last:None,checked_rows:0}}
    fn consider(&mut self,live:&LivePreview,dpi:u32)->Option<(u32,crate::photos::Region)>{
        let header=live.header?;
        let image=live.image.as_ref()?;
        let rows=live.next_y;
        if rows<8||rows<=self.checked_rows+1{return None;}
        self.checked_rows=rows;
        let sx=header.width as f32/image.width() as f32;
        let sy=header.height as f32/image.height() as f32;
        let px_per_mm=dpi as f32/25.4/sx.max(sy);
        let acquired=image::imageops::crop_imm(image,0,0,image.width(),rows).to_image();
        let candidate=crate::photos::live_candidate(&acquired,px_per_mm);
        let stable=match (&self.last,&candidate){
            (Some(a),Some(b))=>(a.cx-b.cx).abs()<3.&&(a.cy-b.cy).abs()<3.
                &&(a.width-b.width).abs()<5.&&(a.height-b.height).abs()<5.
                &&(a.angle-b.angle).abs()<2_f32.to_radians(),
            _=>false,
        };
        self.last=candidate.clone();
        let r=candidate?;
        // A little extra (one preview row) absorbs rounding/downsampling.
        let raw_end=((crate::photos::bottom_edge(&r)+1.)*sy+AUTO_MARGIN_MM*dpi as f32/25.4).ceil() as u32;
        if !stable||raw_end>=header.height||raw_end>(rows as f32*sy).floor() as u32{return None;}
        let expected=crate::photos::Region{cx:r.cx*sx,cy:r.cy*sy,width:r.width*sx,height:r.height*sy,..r};
        Some((raw_end,expected))
    }
}
pub struct ScanResult{
    pub image:RgbImage,
    pub early_expected:Option<crate::photos::Region>,
}
fn complete_rows(file:&File,h:PnmHeader)->Result<u32,String>{
    Ok((file.metadata().map_err(|e|e.to_string())?.len().saturating_sub(h.data_offset)/h.row_bytes as u64).min(h.height as u64) as u32)
}
fn read_partial(file:&File,h:PnmHeader,rows:u32)->Result<RgbImage,String>{
    if rows==0||rows>complete_rows(file,h)?{return Err("Der vorzeitig beendete Scan enthält nicht genügend vollständige Bildzeilen.".into());}
    let len=(h.width as usize).checked_mul(rows as usize).and_then(|n|n.checked_mul(3)).ok_or("Scanbild zu groß.")?;
    let mut out=vec![0u8;len];
    if h.channels==3&&h.sample_bytes==1&&h.max==255{
        file.read_exact_at(&mut out,h.data_offset).map_err(|e|e.to_string())?;
    }else{
        let mut row=vec![0u8;h.row_bytes];
        for y in 0..rows{
            file.read_exact_at(&mut row,h.data_offset+y as u64*h.row_bytes as u64).map_err(|e|e.to_string())?;
            for x in 0..h.width as usize{
                let sample=|c:usize|{
                    let i=(x*h.channels+c)*h.sample_bytes;
                    let raw=if h.sample_bytes==2{u16::from_be_bytes([row[i],row[i+1]]) as u32}else{row[i] as u32};
                    ((raw.min(h.max)*255+h.max/2)/h.max) as u8
                };
                let rgb=if h.channels==1{[sample(0);3]}else{[sample(0),sample(1),sample(2)]};
                let offset=(y as usize*h.width as usize+x)*3;
                out[offset..offset+3].copy_from_slice(&rgb);
            }
        }
    }
    RgbImage::from_raw(h.width,rows,out).ok_or("Teilscan konnte nicht gelesen werden.".into())
}
fn allocation_budget(bytes:u64)->Result<Option<u64>,String>{
    let budget=std::fs::read_to_string("/proc/meminfo").ok().and_then(|s|{
        s.lines().find(|l|l.starts_with("MemAvailable:"))?.split_whitespace().nth(1)?.parse::<u64>().ok()
    }).map(|kb|kb.saturating_mul(1024)/3);
    if budget.is_some_and(|b|bytes>b){
        return Err(format!("Der Scan benötigt zu viel Arbeitsspeicher ({} MiB Rohdaten). Bitte niedrigere Scanauflösung wählen.",bytes/(1024*1024)));
    }
    Ok(budget)
}
// scanimage writes a lossless PNM to stdout; do not encode to JPEG before cropping.
pub fn scan(
    device: &str,
    dpi: u32,
    area: ScanArea,
    geometry: Option<Geometry>,
    auto_end:bool,
    max_pixels:Option<u64>,
    cancel: &AtomicBool,
    mut progress: impl FnMut(f64),
    mut preview: impl FnMut(RgbImage),
) -> Result<ScanResult, String> {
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
    let mut live=LivePreview::new();
    let mut early=EarlyPhoto::new();
    let mut stop:Option<(u32,crate::photos::Region,Instant)>=None;
    let mut last_preview=Instant::now();
    let started=Instant::now();
    let status=loop{
        if cancel.load(Ordering::Acquire)||started.elapsed()>Duration::from_secs(20*60){
            let _=child.kill();let _=child.wait();
            return Err(if cancel.load(Ordering::Acquire){"Scan abgebrochen.".into()}else{"Zeitlimit für Scanner überschritten.".into()});
        }
        if let Some(status)=child.try_wait().map_err(|e|e.to_string())?{break status;}
        if let Some((_,_,when))=stop.as_ref(){
            // Ask scanimage/SANE to cancel cleanly first; a broken driver
            // must not keep the application waiting forever.
            if when.elapsed()>Duration::from_secs(8){
                let _=child.kill();
                break child.wait().map_err(|e|e.to_string())?;
            }
        }else{
            let text=read_text(&mut read_log);
            if let Some(percent)=text.split('%').rev().nth(1).and_then(|part|part.split_whitespace().last()?.parse::<f64>().ok()){
                if (0.0..=100.0).contains(&percent)&&percent>last{last=percent;progress(percent/100.);}
            }
            if last_preview.elapsed()>=Duration::from_millis(250){
                last_preview=Instant::now();
                if let Some((frame,fraction))=live.poll(data.as_file()){
                    preview(frame);
                    if fraction*100.>last{last=fraction*100.;progress(fraction);}
                    if auto_end{
                        if let Some((rows,region))=early.consider(&live,dpi){
                            let header=live.header.unwrap();
                            let enough=complete_rows(data.as_file(),header).is_ok_and(|n|n>=rows);
                            if enough&&max_pixels.is_none_or(|cap|rows as u64*header.width as u64<=cap){
                                stop=Some((rows,region,Instant::now()));
                                // Only this child PID is signalled; the user's
                                // cancellation flag is deliberately unchanged.
                                unsafe{libc::kill(child.id() as libc::pid_t,libc::SIGINT);}
                            }
                        }
                    }
                }
                if stop.is_none(){
                    if let (Some(cap),Some(h))=(max_pixels,live.header){
                        if complete_rows(data.as_file(),h).is_ok_and(|n|n as u64*h.width as u64>cap){
                            let _=child.kill();let _=child.wait();
                            return Err("Dreifachscan: 160 Mio. Pixel erreicht, bevor das Foto sicher erfasst wurde. Foto weiter oben auflegen oder niedrigere Auflösung wählen.".into());
                        }
                    }
                }
            }
        }
        thread::sleep(Duration::from_millis(50));
    };
    if cancel.load(Ordering::Acquire){return Err("Scan abgebrochen.".into());}
    if let Some((rows,expected,_))=stop{
        let h=live.header.ok_or("Teilscan: PNM-Kopf fehlt.")?;
        allocation_budget(rows as u64*h.width as u64*3)?;
        let image=read_partial(data.as_file(),h,rows)?;
        progress(1.);
        return Ok(ScanResult{image,early_expected:Some(expected)});
    }
    if !status.success(){
        return Err(format!("Scan fehlgeschlagen: {}. Falls sich Scanner-Eigenschaften geändert haben, bitte Scanner suchen.",read_text(&mut read_log).trim()));
    }
    if let Some((frame,_))=live.poll(data.as_file()){preview(frame);}
    let bytes=data.as_file().metadata().map_err(|e|e.to_string())?.len();
    if let (Some(cap),Some(h))=(max_pixels,live.header){
        if h.width as u64*h.height as u64>cap{return Err("Dreifachscan: Scanbild zu groß. Bitte niedrigere Scanauflösung wählen.".into());}
    }
    let mut limits=image::Limits::default();
    if let Some(budget)=allocation_budget(bytes)?{limits.max_alloc=Some(budget.max(limits.max_alloc.unwrap_or(0)));}
    let mut reader=image::ImageReader::with_format(
        std::io::BufReader::new(File::open(data.path()).map_err(|e|e.to_string())?),image::ImageFormat::Pnm);
    reader.limits(limits);
    let image=reader.decode().map(|img|img.into_rgb8()).map_err(|e|format!("Scanbild konnte nicht gelesen werden: {e}"))?;
    if max_pixels.is_some_and(|cap|image.width() as u64*image.height() as u64>cap){
        return Err("Dreifachscan: Scanbild zu groß. Bitte niedrigere Scanauflösung wählen.".into());
    }
    Ok(ScanResult{image,early_expected:None})
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn partial_pnm_uses_only_complete_rows_without_original_full_height(){
        use std::io::Write;
        let mut f=tempfile::tempfile().unwrap();
        let head=b"P6\n2 5\n255\n";f.write_all(head).unwrap();
        f.write_all(&[1,2,3,4,5,6,7,8,9,10,11,12,13]).unwrap();
        let h=pnm_header(head).unwrap();
        assert_eq!(complete_rows(&f,h).unwrap(),2);
        let result=read_partial(&f,h,2).unwrap();
        assert_eq!(result.dimensions(),(2,2));
        assert_eq!(result.get_pixel(1,1).0,[10,11,12]);
        assert!(read_partial(&f,h,3).is_err());
    }
    #[test]
    fn automatic_stop_waits_for_ten_mm_and_stable_candidate(){
        use std::io::Write;
        let mut f=tempfile::tempfile().unwrap();
        f.write_all(b"P6\n400 400\n255\n").unwrap();
        let mut live=LivePreview::new();let mut early=EarlyPhoto::new();
        let write_rows=|f:&mut File,from:u32,to:u32|{
            for y in from..to{for x in 0..400{
                let c=if (40..360).contains(&x)&&(20..220).contains(&y){[60,100,150]}else{[248;3]};
                f.write_all(&c).unwrap();
            }}
        };
        write_rows(&mut f,0,240);live.poll(&f).unwrap();
        assert!(early.consider(&live,100).is_none());
        write_rows(&mut f,240,250);live.poll(&f).unwrap();
        assert!(early.consider(&live,100).is_none());
        write_rows(&mut f,250,270);live.poll(&f).unwrap();
        let (end,_)=early.consider(&live,100).expect("photo complete with 10 mm margin");
        assert!((258..=264).contains(&end),"{end}");
        assert_eq!(read_partial(&f,live.header.unwrap(),end).unwrap().height(),end);
    }
    #[test]
    fn progressive_pnm_handles_incomplete_header_and_rows(){
        use std::io::Write;
        let mut f=tempfile::tempfile().unwrap();
        let mut live=LivePreview::new();
        f.write_all(b"P6\n# SANE data\n2 3\n25").unwrap();
        assert!(live.poll(&f).is_none());
        f.write_all(b"5\n").unwrap();
        // The first sample is itself a linefeed. It must not be skipped.
        f.write_all(&[10,20,30,40,50,60,70]).unwrap();
        let (first,p)=live.poll(&f).unwrap();
        assert_eq!(first.dimensions(),(2,3));
        assert_eq!(*first.get_pixel(0,0),Rgb([10,20,30]));
        assert_eq!(*first.get_pixel(0,1),LIVE_EMPTY);
        assert!((p-1./3.).abs()<1e-8);
        assert!(live.poll(&f).is_none());
        f.write_all(&[80,90,100,110,120,130,140,150,160,170,180]).unwrap();
        let (last,p)=live.poll(&f).unwrap();
        assert_eq!(*last.get_pixel(0,1),Rgb([70,80,90]));
        assert_eq!(*last.get_pixel(1,2),Rgb([160,170,180]));
        assert_eq!(p,1.);
        assert!(live.poll(&f).is_none());
    }
    #[test]
    fn progressive_pnm_16_bit_and_large_image_scaling(){
        use std::io::Write;
        let mut f=tempfile::tempfile().unwrap();
        f.write_all(b"P5\n2 1\n65535\n").unwrap();
        f.write_all(&[0x80,0x00,0xff,0xff]).unwrap();
        let (frame,_)=LivePreview::new().poll(&f).unwrap();
        assert_eq!(*frame.get_pixel(0,0),Rgb([128;3]));
        assert_eq!(*frame.get_pixel(1,0),Rgb([255;3]));
        let mut f=tempfile::tempfile().unwrap();
        f.write_all(b"P6\n2400 4\n255\n").unwrap();
        f.write_all(&vec![128;2400*4*3]).unwrap();
        let (frame,_)=LivePreview::new().poll(&f).unwrap();
        assert_eq!(frame.dimensions(),(1200,2));
        assert!(frame.pixels().all(|p|*p==Rgb([128;3])));
    }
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
        let (w,h)=g.size(ScanArea::Half);
        assert!((w-216.069).abs()<0.00001);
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
        assert_eq!(g.args(ScanArea::Half).unwrap(),["-l","0","-t","0","-x","216","-y","148.5"]);
        assert_eq!(ScanArea::from_id("quarter"),ScanArea::Full);
        assert_eq!(ScanArea::from_id("unknown").id(),"full");
    }
    #[test]
    fn scan_area_handles_nonzero_origins_steps_and_unsupported_geometry(){
        let help="  -l 2..220mm [3]\n  -t 4..304mm [9]\n  -x 0..220mm (in steps of 2) [120]\n  -y 0..304mm (in steps of 2) [150]";
        let g=parse_geometry(help).unwrap();
        assert_eq!(g.size(ScanArea::Full),(218.,300.));
        assert_eq!(g.size(ScanArea::Half),(218.,150.));
        assert_eq!(g.args(ScanArea::Half).unwrap(),["-l","2","-t","4","-x","218","-y","150"]);
        assert!(parse_geometry(&help.replace("[150]","[inactive]")).is_none());
        assert!(area_arguments(None,ScanArea::Full).unwrap().is_empty());
        assert!(area_arguments(None,ScanArea::Half).is_err());
        let px=parse_geometry(" -l 0..800pel [0]\n -t 0..1200pel [0]\n -x 0..800pel [800]\n -y 0..1200pel [1200]").unwrap();
        assert_eq!(px.size(ScanArea::Half),(800.,600.));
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
        let mut live_frames=0;
        let full=scan("test:0",dpi,ScanArea::Full,geometry,false,None,&cancel,|_|{},|frame|{
            assert!(frame.width().max(frame.height())<=LIVE_MAX_SIDE);
            live_frames+=1;
        }).unwrap().image;
        assert!(live_frames>0,"SANE test scanner must publish a PNM preview");
        let half=scan("test:0",dpi,ScanArea::Half,geometry,false,None,&cancel,|_|{},|_|{}).unwrap().image;
        assert_eq!(full.width(),half.width());
        assert!(full.height().abs_diff(half.height()*2)<=2);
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
