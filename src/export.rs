use crate::{photos::{Region,crop,crop_scaled},scanner::ScanInfo};
use chrono::{Datelike,Local,NaiveDate};
use image::{RgbImage, DynamicImage, ImageFormat};
use std::{io::{Write},path::{Path,PathBuf},sync::atomic::{AtomicBool,Ordering}};

#[derive(Clone)]
pub struct Options {
    pub folder: PathBuf,
    pub prefix: String,
    pub format: String,
    pub quality: u8,
    pub dpi: Option<u32>,
    pub output_dpi: Option<u32>,
    pub trim_px: f32, // signed edge adjustment in original scan pixels
    pub date: Option<NaiveDate>,
    pub scan_info: Option<ScanInfo>,
}

/// Parse a German date. One or two year digits select the latest matching
/// year not later than the current year. A future day in that year is
/// invalid, rather than silently moving it into the previous century.
pub fn parse_date(text:&str)->Result<Option<NaiveDate>,String>{
    parse_date_at(text,Local::now().date_naive())
}
fn parse_date_at(text:&str,today:NaiveDate)->Result<Option<NaiveDate>,String>{
    let text=text.trim();
    if text.is_empty(){return Ok(None);}
    let error="Ungültiges Aufnahmedatum. Bitte T.M.JJ oder T.M.JJJJ eingeben (z. B. 6.5.01) oder leer lassen.";
    let parts:Vec<&str>=text.split('.').collect();
    if parts.len()!=3 || !(1..=2).contains(&parts[0].len()) ||
        !(parts[2].len()==4 || (1..=2).contains(&parts[2].len())) ||
        parts.iter().any(|p|!p.bytes().all(|b|b.is_ascii_digit())) {
        return Err(error.into());
    }
    let day=parts[0].parse::<u32>().map_err(|_|error.to_string())?;
    let month=parts[1].parse::<u32>().map_err(|_|error.to_string())?;
    let mut year=parts[2].parse::<i32>().map_err(|_|error.to_string())?;
    if parts[2].len()<4 {
        year+=today.year().div_euclid(100)*100;
        if year>today.year(){year-=100;}
    }
    if year<1 {return Err(error.into());}
    let date=NaiveDate::from_ymd_opt(year,month,day).ok_or_else(||error.to_string())?;
    if date>today{return Err("Das Aufnahmedatum darf nicht in der Zukunft liegen.".into());}
    Ok(Some(date))
}

pub const DPI_VALUES:[u32;12]=[150,200,300,400,600,800,1200,1600,2400,3200,4800,9600];
pub fn valid_dpi(dpi:u32)->bool{(1..=65535).contains(&dpi)}
pub fn output_choices(scan:u32,preferred:u32)->Vec<u32>{
    if !valid_dpi(scan){return Vec::new();}
    let mut values:Vec<_>=DPI_VALUES.into_iter().filter(|&n|n<=scan).collect();
    values.push(scan);
    if (150..=scan).contains(&preferred){values.push(preferred);}
    values.sort_unstable();values.dedup();values
}
/// Determine the (possibly fractional) downsampling ratio and effective output density.
/// For imports the input DPI is unknown; preserve pixels and omit DPI.
pub fn resolution_plan(scan:Option<u32>,output:Option<u32>)->Result<(f32,Option<u32>),String>{
    match (scan,output) {
        (None,None)=>Ok((1.,None)),
        (Some(input),None) if valid_dpi(input)=>Ok((1.,Some(input))),
        (Some(input),Some(output)) if valid_dpi(input)&&valid_dpi(output)&&output<=input&&(output>=150||output==input)=>
            Ok((input as f32/output as f32,Some(output))),
        _=>Err("Die Speicherauflösung darf die tatsächliche Scanauflösung nicht überschreiten. Bei geöffneten Bildern ohne bekannte Auflösung bleibt die Pixelzahl erhalten.".into()),
    }
}

pub fn validate(o:&Options)->Result<(),String> {
    if !o.folder.is_dir() {return Err("Bitte einen vorhandenen Zielordner wählen.".into());}
    if o.prefix.trim().is_empty() || o.prefix=="." || o.prefix==".." ||
        o.prefix.chars().any(|c| c=='/'||c=='\\'||c.is_control()) {
        return Err("Ungültiges Präfix für Dateinamen.".into());
    }
    if !["jpg","png","tif"].contains(&o.format.as_str()) {return Err("Unbekanntes Ausgabeformat.".into());}
    if o.date.is_some_and(|date|date>Local::now().date_naive()){return Err("Das Aufnahmedatum darf nicht in der Zukunft liegen.".into());}
    resolution_plan(o.dpi,o.output_dpi)?;
    if !o.trim_px.is_finite(){return Err("Ungültiger Randbeschnitt.".into());}
    Ok(())
}

fn jpeg_segment(marker:u8,data:&[u8])->Vec<u8>{
    let mut out=vec![255,marker];
    out.extend_from_slice(&((data.len()+2) as u16).to_be_bytes());
    out.extend_from_slice(data);out
}

// Minimal TIFF/EXIF writer. All offsets are relative to the TIFF header,
// not the JPEG segment. ASCII values <=4 bytes are stored inline.
struct IfdEntry {
    tag:u16,
    kind:u16,
    count:u32,
    bytes:Vec<u8>,
}
fn ascii_entry(tag:u16,value:&str)->IfdEntry {
    // EXIF ASCII is seven-bit and NUL-terminated. Limit device-supplied
    // names so they cannot make the JPEG APP1 segment exceed its limit.
    let mut bytes:Vec<u8>=value.chars().filter(|c|!c.is_control()).take(512)
        .map(|c|if c.is_ascii(){c as u8}else{b'?'}).collect();
    bytes.push(0);
    IfdEntry{tag,kind:2,count:bytes.len() as u32,bytes}
}
fn write_ifd(t:&mut Vec<u8>,offset:usize,entries:&[IfdEntry]) {
    t[offset..offset+2].copy_from_slice(&(entries.len() as u16).to_le_bytes());
    for (i,e) in entries.iter().enumerate() {
        let p=offset+2+i*12;
        t[p..p+2].copy_from_slice(&e.tag.to_le_bytes());
        t[p+2..p+4].copy_from_slice(&e.kind.to_le_bytes());
        t[p+4..p+8].copy_from_slice(&e.count.to_le_bytes());
        if e.bytes.len()<=4 {
            t[p+8..p+8+e.bytes.len()].copy_from_slice(&e.bytes);
        } else {
            // TIFF values with an offset start at an even byte address.
            if t.len()%2!=0 {t.push(0);}
            let data_offset=t.len() as u32;
            t[p+8..p+12].copy_from_slice(&data_offset.to_le_bytes());
            t.extend_from_slice(&e.bytes);
        }
    }
    // The following initialized four-byte next-IFD pointer remains zero.
}
fn exif(date:Option<NaiveDate>,scan:Option<&ScanInfo>)->Vec<u8>{
    let mut primary=Vec::new();
    if let Some(scan)=scan {
        if !scan.device.make.trim().is_empty(){primary.push(ascii_entry(0x010f,&scan.device.make));}
        if !scan.device.model.trim().is_empty(){primary.push(ascii_entry(0x0110,&scan.device.model));}
    }
    primary.push(ascii_entry(0x0131,concat!("FotoScan ",env!("CARGO_PKG_VERSION"))));

    let mut detailed=Vec::new();
    if let Some(date)=date {
        // Old paper photos usually have no known exposure time. Noon
        // is solely a placeholder for DateTimeOriginal; it avoids a date
        // change when a viewer applies a one-hour daylight-saving shift.
        detailed.push(ascii_entry(0x9003,&format!("{} 12:00:00",date.format("%Y:%m:%d"))));
    }
    if let Some(scan)=scan {
        detailed.push(ascii_entry(0x9004,&scan.digitized.format("%Y:%m:%d %H:%M:%S").to_string()));
    }
    let exif_offset=8+2+12*(primary.len()+(if detailed.is_empty(){0}else{1}))+4;
    if !detailed.is_empty() {
        primary.push(IfdEntry{tag:0x8769,kind:4,count:1,bytes:(exif_offset as u32).to_le_bytes().to_vec()});
    }
    let data_start=if detailed.is_empty(){exif_offset}else{exif_offset+2+12*detailed.len()+4};
    let mut t=vec![0u8;data_start];
    t[..8].copy_from_slice(&[b'I',b'I',42,0,8,0,0,0]);
    write_ifd(&mut t,8,&primary);
    if !detailed.is_empty(){write_ifd(&mut t,exif_offset,&detailed);}
    let mut payload=b"Exif\0\0".to_vec();payload.extend_from_slice(&t);
    jpeg_segment(0xe1,&payload)
}

fn encode_jpeg(img:&RgbImage, quality:u8, dpi:Option<u32>, date:Option<NaiveDate>,scan:Option<&ScanInfo>)->Result<Vec<u8>,String> {
    let data=std::panic::catch_unwind(std::panic::AssertUnwindSafe(||->std::io::Result<Vec<u8>> {
        let mut encoder=mozjpeg::Compress::new(mozjpeg::ColorSpace::JCS_RGB);
        encoder.set_size(img.width() as usize,img.height() as usize);
        encoder.set_quality(quality.clamp(1,100) as f32);
        encoder.set_optimize_coding(true);
        encoder.set_progressive_mode();
        encoder.set_optimize_scans(true);
        let mut writer=encoder.start_compress(Vec::new())?;
        writer.write_scanlines(img.as_raw())?;
        writer.finish()
    })).map_err(|_|"MozJPEG: Encoderfehler".to_string())?.map_err(|e|e.to_string())?;
    if data.len()<2 || data[0..2]!=[255,216] {return Err("Ungültige JPEG-Ausgabe.".into());}
    let mut out=vec![255,216];
    let mut pos=2usize;
    // Replace the encoder's JFIF marker so the scan resolution is retained.
    if let Some(dpi)=dpi {
        let dpi=dpi.clamp(1,65535) as u16;
        let mut jfif=b"JFIF\0\x01\x02\x01".to_vec();
        jfif.extend_from_slice(&dpi.to_be_bytes());jfif.extend_from_slice(&dpi.to_be_bytes());jfif.extend_from_slice(&[0,0]);
        out.extend(jpeg_segment(0xe0,&jfif));
        if data.get(2..4)==Some(&[255,224]) && data.len()>=11 {
            let n=u16::from_be_bytes([data[4],data[5]]) as usize;
            if n>=7 && data.get(6..11)==Some(b"JFIF\0") && 4+n<=data.len() {pos=4+n;}
        }
    } else if data.get(2..4)==Some(&[255,224]) && data.len()>=6 {
        let n=u16::from_be_bytes([data[4],data[5]]) as usize;
        if n>=2 && 4+n<=data.len() {out.extend_from_slice(&data[2..4+n]);pos=4+n;}
    }
    out.extend(exif(date,scan));
    out.extend_from_slice(&data[pos..]);
    Ok(out)
}

// Count numbered photographs with the same date throughout the target folder,
// independent of prefix and JPEG/PNG/TIFF format. Do not use the first gap.
fn next_number(folder:&Path,date_stamp:&str)->Result<u64,String>{
    let mut max=0u64;
    let entries=std::fs::read_dir(folder).map_err(|e|format!("Zielordner konnte nicht gelesen werden: {e}"))?;
    for entry in entries {
        let path=entry.map_err(|e|e.to_string())?.path();
        let Some(ext)=path.extension().and_then(|s|s.to_str()) else{continue;};
        if !["jpg","jpeg","png","tif","tiff"].iter().any(|e|ext.eq_ignore_ascii_case(e)){continue;}
        let Some(stem)=path.file_stem().and_then(|s|s.to_str()) else{continue;};
        let Some((before,suffix))=stem.rsplit_once('_') else{continue;};
        if before.rsplit('_').next()!=Some(date_stamp) || suffix.is_empty() ||
            !suffix.bytes().all(|b|b.is_ascii_digit()) {continue;}
        let number=suffix.parse::<u64>().map_err(|_|format!("Bildnummer zu groß: {}",path.display()))?;
        max=max.max(number);
    }
    max.checked_add(1).ok_or_else(||"Keine weitere Bildnummer verfügbar.".into())
}

fn save_new(folder:&Path,prefix:&str,date:NaiveDate,ext:&str,bytes:&[u8])->Result<PathBuf,String> {
    let date_stamp=date.format("%Y%m%d").to_string();
    let mut number=next_number(folder,&date_stamp)?;
    let mut tmp=tempfile::NamedTempFile::new_in(folder).map_err(|e|e.to_string())?;
    tmp.write_all(bytes).map_err(|e|e.to_string())?;
    tmp.as_file().sync_all().map_err(|e|e.to_string())?;
    // Atomic no-clobber publication; even a concurrent export cannot overwrite photographs.
    loop {
        let path=folder.join(format!("{prefix}_{date_stamp}_{number:02}.{ext}"));
        match tmp.persist_noclobber(&path) {
            Ok(_)=>return Ok(path),
            Err(e) if e.error.kind()==std::io::ErrorKind::AlreadyExists=>{
                tmp=e.file;
                number=number.checked_add(1).ok_or("Keine weitere Bildnummer verfügbar.")?
                    .max(next_number(folder,&date_stamp)?);
            }
            Err(e)=>return Err(e.error.to_string()),
        }
    }
}

pub fn export(
    img:&RgbImage, regions:&[Region], o:&Options, cancel:&AtomicBool,
    mut on_saved:impl FnMut(usize,&Path),
)->Result<usize,String> {
    validate(o)?;
    if regions.is_empty(){return Err("Kein Fotobereich ausgewählt.".into());}
    // Resolve the date once at the beginning of each export, in the user's
    // local timezone. All photos in this batch retain that same date.
    let date=o.date.unwrap_or_else(||Local::now().date_naive());
    let (reduction,output_dpi)=resolution_plan(o.dpi,o.output_dpi)?;
    let mut saved=0;
    for r in regions {
        if cancel.load(Ordering::Acquire) {return Err(format!("Export abgebrochen. {saved} Fotos bereits gespeichert."));}
        let result=(||{
            let adjusted=r.with_trim(o.trim_px,img.width(),img.height());
            let cropped=if reduction>1. {crop_scaled(img,&adjusted,reduction)}else{crop(img,&adjusted)};
            let bytes=match o.format.as_str() {
                "jpg"=>encode_jpeg(&cropped,o.quality,output_dpi,Some(date),o.scan_info.as_ref())?,
                "png"|"tif"=>{
                    let mut cursor=std::io::Cursor::new(Vec::new());
                    DynamicImage::ImageRgb8(cropped).write_to(&mut cursor,
                        if o.format=="png"{ImageFormat::Png}else{ImageFormat::Tiff}).map_err(|e|e.to_string())?;
                    cursor.into_inner()
                },
                _=>return Err("Unbekanntes Ausgabeformat.".to_string()),
            };
            save_new(&o.folder,&o.prefix,date,&o.format,&bytes)
        })();
        match result {
            Ok(path)=>{saved+=1;on_saved(saved,&path);}
            Err(e)=>return Err(format!("{saved} Fotos gespeichert. Exportfehler: {e}")),
        }
    }
    Ok(saved)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn jpeg_has_date_and_resolution() {
        let d=parse_date("3.4.1985").unwrap().unwrap();
        let img=RgbImage::from_pixel(32,32,image::Rgb([80,120,160]));
        let bytes=encode_jpeg(&img,95,Some(600),Some(d),None).unwrap();
        assert_eq!(image::load_from_memory(&bytes).unwrap().width(),32);
        assert_eq!(u16::from_be_bytes([bytes[14],bytes[15]]),600);
        let exif=exif::Reader::new().read_from_container(&mut std::io::Cursor::new(bytes)).unwrap();
        let f=exif.get_field(exif::Tag::DateTimeOriginal,exif::In::PRIMARY).unwrap();
        assert_eq!(f.display_value().to_string(),"1985-04-03 12:00:00");
        assert!(exif.get_field(exif::Tag::DateTimeDigitized,exif::In::PRIMARY).is_none());
    }
    fn ascii_field(exif:&exif::Exif,tag:exif::Tag)->Vec<u8>{
        let f=exif.get_field(tag,exif::In::PRIMARY).unwrap();
        match &f.value {
            exif::Value::Ascii(values)=>values[0].clone(),
            other=>panic!("expected ASCII, got {other:?}"),
        }
    }
    #[test]
    fn scanner_metadata_follows_scan_and_preserves_original_date() {
        let dir=tempfile::tempdir().unwrap();
        let img=RgbImage::from_pixel(32,32,image::Rgb([80,120,160]));
        let date=parse_date("6.5.2001").unwrap();
        let scan=ScanInfo{device:crate::scanner::Device{id:"pixma:example".into(),make:"Canon".into(),model:"CanoScan LiDE 400".into()},
            digitized:NaiveDate::from_ymd_opt(2026,12,25).unwrap().and_hms_opt(11,30,42).unwrap()};
        let o=Options {folder:dir.path().to_path_buf(),prefix:"Foto".into(),format:"jpg".into(),
            quality:95,dpi:Some(600),output_dpi:Some(600),trim_px:0.,date,scan_info:Some(scan)};
        let r=Region::from_rect(0.,0.,32.,32.);
        export(&img,&[r.clone(),r],&o,&AtomicBool::new(false),|_,_|{}).unwrap();
        for n in 1..=2{
            let bytes=std::fs::read(dir.path().join(format!("Foto_20010506_{n:02}.jpg"))).unwrap();
            let exif=exif::Reader::new().read_from_container(&mut std::io::Cursor::new(bytes)).unwrap();
            assert_eq!(ascii_field(&exif,exif::Tag::Make),b"Canon");
            assert_eq!(ascii_field(&exif,exif::Tag::Model),b"CanoScan LiDE 400");
            assert_eq!(ascii_field(&exif,exif::Tag::Software),concat!("FotoScan ",env!("CARGO_PKG_VERSION")).as_bytes());
            assert_eq!(exif.get_field(exif::Tag::DateTimeOriginal,exif::In::PRIMARY).unwrap().display_value().to_string(),"2001-05-06 12:00:00");
            assert_eq!(exif.get_field(exif::Tag::DateTimeDigitized,exif::In::PRIMARY).unwrap().display_value().to_string(),"2026-12-25 11:30:42");
        }
    }
    #[test]
    fn imported_image_has_no_invented_scanner_or_scan_date() {
        let img=RgbImage::from_pixel(32,32,image::Rgb([80,120,160]));
        let bytes=encode_jpeg(&img,95,None,parse_date("1.2.2003").unwrap(),None).unwrap();
        let exif=exif::Reader::new().read_from_container(&mut std::io::Cursor::new(bytes)).unwrap();
        for tag in [exif::Tag::Make,exif::Tag::Model,exif::Tag::DateTimeDigitized] {
            assert!(exif.get_field(tag,exif::In::PRIMARY).is_none());
        }
        assert_eq!(ascii_field(&exif,exif::Tag::Software),concat!("FotoScan ",env!("CARGO_PKG_VERSION")).as_bytes());
    }
    #[test]
    fn supported_resolutions_export_correct_dimensions_and_density() {
        let dir=tempfile::tempdir().unwrap();
        let img=RgbImage::from_pixel(160,80,image::Rgb([80,120,160]));
        let r=Region::from_rect(0.,0.,160.,80.);
        let date=parse_date("6.5.2001").unwrap();
        let mut n=0;
        for input in [150,300,600,1200] {
            for output in [150,300,600,1200] {
                if output>input {
                    assert!(resolution_plan(Some(input),Some(output)).is_err());
                    continue;
                }
                n+=1;
                let o=Options {folder:dir.path().to_path_buf(),prefix:"Foto".into(),format:"jpg".into(),
                    quality:95,dpi:Some(input),output_dpi:Some(output),trim_px:0.,scan_info:None,date};
                export(&img,&[r.clone()],&o,&AtomicBool::new(false),|_,_|{}).unwrap();
                let bytes=std::fs::read(dir.path().join(format!("Foto_20010506_{n:02}.jpg"))).unwrap();
                let reduction=input/output;
                assert_eq!(image::load_from_memory(&bytes).unwrap().to_rgb8().dimensions(),(160/reduction,80/reduction));
                assert_eq!(u16::from_be_bytes([bytes[14],bytes[15]]),output as u16);
            }
        }
        assert_eq!(resolution_plan(None,None).unwrap(),(1.,None));
        assert!(resolution_plan(None,Some(300)).is_err());
        assert_eq!(resolution_plan(Some(600),Some(200)).unwrap(),(3.,Some(200)));
        assert!(resolution_plan(Some(600),Some(700)).is_err());
    }
    #[test]
    fn high_and_noninteger_scan_dpi_export(){
        let dir=tempfile::tempdir().unwrap();
        let img=RgbImage::from_pixel(160,80,image::Rgb([80,120,160]));
        let r=Region::from_rect(0.,0.,160.,80.);
        let date=parse_date("6.5.2001").unwrap();
        for (i,(input,output,w,h)) in [(4800,300,10,5),(400,150,60,30),(2400,600,40,20),(75,75,160,80)].into_iter().enumerate(){
            let o=Options {folder:dir.path().to_path_buf(),prefix:"Foto".into(),format:"jpg".into(),
                quality:95,dpi:Some(input),output_dpi:Some(output),trim_px:0.,scan_info:None,date};
            export(&img,&[r.clone()],&o,&AtomicBool::new(false),|_,_|{}).unwrap();
            let bytes=std::fs::read(dir.path().join(format!("Foto_20010506_{:02}.jpg",i+1))).unwrap();
            assert_eq!(image::load_from_memory(&bytes).unwrap().to_rgb8().dimensions(),(w,h));
            assert_eq!(u16::from_be_bytes([bytes[14],bytes[15]]),output as u16);
        }
        assert_eq!(output_choices(75,600),vec![75]);
        assert_eq!(output_choices(350,600),vec![150,200,300,350]);
        assert!(output_choices(4800,600).contains(&4800));
    }
    #[test]
    fn margin_is_applied_before_resolution_reduction() {
        let dir=tempfile::tempdir().unwrap();
        let img=RgbImage::from_pixel(160,160,image::Rgb([80,120,160]));
        let date=parse_date("6.5.2001").unwrap();
        let r=Region::from_rect(20.,20.,140.,100.);
        // At 1200 dpi 0.254 mm equals exactly 12 original pixels per edge.
        let mut o=Options {folder:dir.path().to_path_buf(),prefix:"Foto".into(),format:"jpg".into(),
            quality:95,dpi:Some(1200),output_dpi:Some(600),trim_px:crate::photos::trim_pixels(0.254,Some(1200)),scan_info:None,date};
        export(&img,&[r.clone()],&o,&AtomicBool::new(false),|_,_|{}).unwrap();
        let bytes=std::fs::read(dir.path().join("Foto_20010506_01.jpg")).unwrap();
        assert_eq!(image::load_from_memory(&bytes).unwrap().to_rgb8().dimensions(),(48,28));
        assert_eq!(u16::from_be_bytes([bytes[14],bytes[15]]),600);
        o.trim_px=-12.;
        export(&img,&[r],&o,&AtomicBool::new(false),|_,_|{}).unwrap();
        let bytes=std::fs::read(dir.path().join("Foto_20010506_02.jpg")).unwrap();
        assert_eq!(image::load_from_memory(&bytes).unwrap().to_rgb8().dimensions(),(72,52));
    }
    #[test]
    fn automatic_half_millimeter_and_additional_margin_export_once(){
        let dir=tempfile::tempdir().unwrap();
        let img=RgbImage::from_pixel(280,240,image::Rgb([80,120,160]));
        let date=parse_date("6.5.2001").unwrap();
        let r=Region::from_rect(40.,40.,240.,200.);
        for (i,(extra,w,h)) in [(0.,76,56),(0.25,88,68),(0.5,100,80),(0.75,112,92),(1.,124,104)].into_iter().enumerate(){
            let o=Options {folder:dir.path().to_path_buf(),prefix:"Foto".into(),format:"png".into(),
                quality:95,dpi:Some(1200),output_dpi:Some(600),trim_px:crate::photos::margin_trim_pixels(extra,Some(1200)),scan_info:None,date};
            export(&img,&[r.clone()],&o,&AtomicBool::new(false),|_,_|{}).unwrap();
            let bytes=std::fs::read(dir.path().join(format!("Foto_20010506_{:02}.png",i+1))).unwrap();
            assert_eq!(image::load_from_memory(&bytes).unwrap().to_rgb8().dimensions(),(w,h));
        }
    }
    #[test]
    fn german_date() {
        let today=NaiveDate::from_ymd_opt(2026,12,25).unwrap();
        let parse=|s|parse_date_at(s,today);
        for (text,year,month,day) in [("6.5.2001",2001,5,6),("06.12.2010",2010,12,6),(" 29.2.2000 ",2000,2,29),
            ("6.5.01",2001,5,6),("6.5.1",2001,5,6),("3.4.85",1985,4,3),("1.1.99",1999,1,1),
            ("29.2.00",2000,2,29),("25.12.26",2026,12,25),("1.1.27",1927,1,1)] {
            assert_eq!(parse(text).unwrap(),NaiveDate::from_ymd_opt(year,month,day),"{text}");
        }
        assert_eq!(parse(" ").unwrap(),None);
        for bad in ["31.4.2010","29.2.2001","0.1.2000","6.5.0000","001.1.2000","1.13.2000","6.5.2001 00:00:00","1.1.027","29.2.01"] {
            assert!(parse(bad).is_err(),"unexpected valid date: {bad}");
        }
        for future in ["26.12.2026","26.12.26","1.1.2027"] {
            assert_eq!(parse(future).unwrap_err(),"Das Aufnahmedatum darf nicht in der Zukunft liegen.");
        }
    }
    #[test]
    fn export_rejects_future_date() {
        let dir=tempfile::tempdir().unwrap();
        let date=Local::now().date_naive().succ_opt().unwrap();
        let o=Options{folder:dir.path().to_path_buf(),prefix:"Foto".into(),format:"jpg".into(),
            quality:95,dpi:Some(600),output_dpi:Some(600),trim_px:0.,scan_info:None,date:Some(date)};
        let img=RgbImage::from_pixel(32,32,image::Rgb([80,120,160]));
        assert!(export(&img,&[Region::from_rect(0.,0.,32.,32.)],&o,&AtomicBool::new(false),|_,_|{}).is_err());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(),0);
    }
    #[test]
    fn export_uses_date_without_time_in_filename() {
        let dir=tempfile::tempdir().unwrap();
        let img=RgbImage::from_pixel(32,32,image::Rgb([80,120,160]));
        let o=Options {folder:dir.path().to_path_buf(),prefix:"Foto".into(),format:"jpg".into(),
            quality:95,dpi:Some(600),output_dpi:Some(600),trim_px:0.,scan_info:None,date:parse_date("6.5.2001").unwrap()};
        let r=Region::from_rect(0.,0.,32.,32.);
        assert_eq!(export(&img,&[r.clone(),r],&o,&AtomicBool::new(false),|_,_|{}).unwrap(),2);
        assert!(dir.path().join("Foto_20010506_01.jpg").is_file());
        assert!(dir.path().join("Foto_20010506_02.jpg").is_file());
        assert!(!dir.path().join("Foto_20010506.jpg").exists());
    }
    #[test]
    fn counter_uses_maximum_and_never_fills_an_internal_gap() {
        let dir=tempfile::tempdir().unwrap();
        let date=parse_date("6.5.2001").unwrap().unwrap();
        for name in ["Foto_20010506_01.jpg","Foto_20010506_03.jpg","Foto_20010507_99.jpg",
                     "Foto_20010506.jpg","Foto_20010506_99.txt"] {
            std::fs::write(dir.path().join(name),b"existing").unwrap();
        }
        let next=save_new(dir.path(),"Foto",date,"jpg",b"new").unwrap();
        assert_eq!(next.file_name().unwrap(),"Foto_20010506_04.jpg");
        assert!(!dir.path().join("Foto_20010506_02.jpg").exists());
        assert_eq!(std::fs::read(dir.path().join("Foto_20010506_03.jpg")).unwrap(),b"existing");
        // Another date begins independently despite the previous export.
        let other=parse_date("8.5.2001").unwrap().unwrap();
        let next=save_new(dir.path(),"Foto",other,"jpg",b"new").unwrap();
        assert_eq!(next.file_name().unwrap(),"Foto_20010508_01.jpg");
    }
    #[test]
    fn counter_is_shared_by_date_across_formats_and_prefixes() {
        let dir=tempfile::tempdir().unwrap();
        let date=parse_date("6.5.2001").unwrap().unwrap();
        std::fs::write(dir.path().join("Urlaub_20010506_99.JPEG"),b"existing").unwrap();
        let next=save_new(dir.path(),"Foto",date,"png",b"new").unwrap();
        assert_eq!(next.file_name().unwrap(),"Foto_20010506_100.png");
        let next=save_new(dir.path(),"Feier",date,"tif",b"new").unwrap();
        assert_eq!(next.file_name().unwrap(),"Feier_20010506_101.tif");
    }
    #[test]
    fn blank_date_uses_today_for_filename_and_jpeg_exif() {
        let dir=tempfile::tempdir().unwrap();
        let img=RgbImage::from_pixel(32,32,image::Rgb([80,120,160]));
        let o=Options {folder:dir.path().to_path_buf(),prefix:"Foto".into(),format:"jpg".into(),
            quality:95,dpi:Some(600),output_dpi:Some(600),trim_px:0.,scan_info:None,date:None};
        let r=Region::from_rect(0.,0.,32.,32.);
        let before=Local::now().date_naive();
        let mut files=Vec::new();
        export(&img,&[r],&o,&AtomicBool::new(false),|_,p|files.push(p.to_path_buf())).unwrap();
        let after=Local::now().date_naive();
        let file=files.first().unwrap();
        let name=file.file_name().unwrap().to_str().unwrap();
        let bytes=std::fs::read(file).unwrap();
        let exif=exif::Reader::new().read_from_container(&mut std::io::Cursor::new(bytes)).unwrap();
        let f=exif.get_field(exif::Tag::DateTimeOriginal,exif::In::PRIMARY).unwrap();
        // This assertion also handles a test started immediately before midnight.
        assert!([before,after].iter().any(|date|{
            name==format!("Foto_{}_01.jpg",date.format("%Y%m%d")) &&
                f.display_value().to_string()==format!("{} 12:00:00",date.format("%Y-%m-%d"))
        }));
    }
    #[test]
    fn date_can_be_used_for_png_and_tiff_export() {
        let dir=tempfile::tempdir().unwrap();
        let img=RgbImage::from_pixel(32,32,image::Rgb([80,120,160]));
        let r=Region::from_rect(0.,0.,32.,32.);
        let mut o=Options {folder:dir.path().to_path_buf(),prefix:"Foto".into(),format:"png".into(),
            quality:95,dpi:Some(600),output_dpi:Some(600),trim_px:0.,scan_info:None,date:parse_date("06.12.2010").unwrap()};
        assert_eq!(export(&img,&[r.clone()],&o,&AtomicBool::new(false),|_,_|{}).unwrap(),1);
        assert!(dir.path().join("Foto_20101206_01.png").is_file());
        o.format="tif".into();
        assert_eq!(export(&img,&[r],&o,&AtomicBool::new(false),|_,_|{}).unwrap(),1);
        assert!(dir.path().join("Foto_20101206_02.tif").is_file());
    }
    #[test]
    fn does_not_overwrite() {
        let dir=tempfile::tempdir().unwrap();
        let date=parse_date("6.5.2001").unwrap().unwrap();
        let a=save_new(dir.path(),"Foto",date,"jpg",b"old").unwrap();
        let b=save_new(dir.path(),"Foto",date,"jpg",b"new").unwrap();
        assert_ne!(a,b);
        assert_eq!(std::fs::read(a).unwrap(),b"old");
    }
}
