use crate::photos::{Region,crop};
use chrono::NaiveDate;
use image::{RgbImage, DynamicImage, ImageFormat};
use std::{io::{Write},path::{Path,PathBuf},sync::atomic::{AtomicBool,Ordering}};

#[derive(Clone)]
pub struct Options {
    pub folder: PathBuf,
    pub prefix: String,
    pub format: String,
    pub quality: u8,
    pub dpi: Option<u32>,
    pub date: Option<NaiveDate>,
}

/// Parse the German date format, with one or two digits for day and month.
/// The year must contain exactly four digits. An empty field means unknown.
pub fn parse_date(text:&str)->Result<Option<NaiveDate>,String>{
    let text=text.trim();
    if text.is_empty(){return Ok(None);}
    let error="Ungültiges Aufnahmedatum. Bitte T.M.JJJJ eingeben (z. B. 6.5.2001) oder leer lassen.";
    let parts:Vec<&str>=text.split('.').collect();
    if parts.len()!=3 || !(1..=2).contains(&parts[0].len()) ||
        !(1..=2).contains(&parts[1].len()) || parts[2].len()!=4 ||
        parts.iter().any(|p|!p.bytes().all(|b|b.is_ascii_digit())) {
        return Err(error.into());
    }
    let day=parts[0].parse::<u32>().map_err(|_|error.to_string())?;
    let month=parts[1].parse::<u32>().map_err(|_|error.to_string())?;
    let year=parts[2].parse::<i32>().map_err(|_|error.to_string())?;
    if year==0 {return Err(error.into());}
    NaiveDate::from_ymd_opt(year,month,day).map(Some).ok_or_else(||error.to_string())
}

pub fn validate(o:&Options)->Result<(),String> {
    if !o.folder.is_dir() {return Err("Bitte einen vorhandenen Zielordner wählen.".into());}
    if o.prefix.trim().is_empty() || o.prefix=="." || o.prefix==".." ||
        o.prefix.chars().any(|c| c=='/'||c=='\\'||c.is_control()) {
        return Err("Ungültiges Präfix für Dateinamen.".into());
    }
    if !["jpg","png","tif"].contains(&o.format.as_str()) {return Err("Unbekanntes Ausgabeformat.".into());}
    if o.date.is_some() && o.format!="jpg" {return Err("EXIF-Aufnahmedatum wird in dieser Version nur bei JPEG gespeichert.".into());}
    Ok(())
}

fn jpeg_segment(marker:u8,data:&[u8])->Vec<u8>{
    let mut out=vec![255,marker];
    out.extend_from_slice(&((data.len()+2) as u16).to_be_bytes());
    out.extend_from_slice(data);out
}

fn exif(date:NaiveDate)->Vec<u8>{
    // EXIF DateTimeOriginal is a 20-byte date/time string. Use midnight solely
    // as a compatibility placeholder for the unknown exposure time.
    // DateTimeDigitized is not set: it describes digitization, not exposure.
    let value=format!("{} 00:00:00",date.format("%Y:%m:%d"));
    let mut t=vec![b'I',b'I',42,0,8,0,0,0];
    t.extend_from_slice(&1u16.to_le_bytes()); // IFD0 count
    t.extend_from_slice(&0x8769u16.to_le_bytes()); // ExifIFD pointer
    t.extend_from_slice(&4u16.to_le_bytes()); // LONG
    t.extend_from_slice(&1u32.to_le_bytes());
    t.extend_from_slice(&26u32.to_le_bytes()); // IFD at 8+2+12+4
    t.extend_from_slice(&0u32.to_le_bytes()); // no next IFD
    t.extend_from_slice(&1u16.to_le_bytes());
    t.extend_from_slice(&0x9003u16.to_le_bytes()); // DateTimeOriginal
    t.extend_from_slice(&2u16.to_le_bytes()); // ASCII
    t.extend_from_slice(&20u32.to_le_bytes());
    t.extend_from_slice(&44u32.to_le_bytes()); // 26+2+12+4
    t.extend_from_slice(&0u32.to_le_bytes());
    t.extend_from_slice(value.as_bytes());t.push(0);
    let mut payload=b"Exif\0\0".to_vec();payload.extend_from_slice(&t);
    jpeg_segment(0xe1,&payload)
}

fn encode_jpeg(img:&RgbImage, quality:u8, dpi:Option<u32>, date:Option<NaiveDate>)->Result<Vec<u8>,String> {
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
    if let Some(date)=date {out.extend(exif(date));}
    out.extend_from_slice(&data[pos..]);
    Ok(out)
}

fn save_new(folder:&Path,base:&str,ext:&str,bytes:&[u8])->Result<PathBuf,String> {
    let mut tmp=tempfile::NamedTempFile::new_in(folder).map_err(|e|e.to_string())?;
    tmp.write_all(bytes).map_err(|e|e.to_string())?;
    tmp.as_file().sync_all().map_err(|e|e.to_string())?;
    // Atomic no-clobber publication; even a concurrent export cannot overwrite photographs.
    for i in 0..100_000 {
        let fname=if i==0 {format!("{base}.{ext}")} else {format!("{base}_{i:02}.{ext}")};
        let path=folder.join(fname);
        match tmp.persist_noclobber(&path) {
            Ok(_)=>return Ok(path),
            Err(e) if e.error.kind()==std::io::ErrorKind::AlreadyExists=>tmp=e.file,
            Err(e)=>return Err(e.error.to_string()),
        }
    }
    Err("Keine freien Dateinamen mehr verfügbar.".into())
}

pub fn export(
    img:&RgbImage, regions:&[Region], o:&Options, cancel:&AtomicBool,
    mut on_saved:impl FnMut(usize,&Path),
)->Result<usize,String> {
    validate(o)?;
    if regions.is_empty(){return Err("Kein Fotobereich ausgewählt.".into());}
    let mut saved=0;
    for r in regions {
        if cancel.load(Ordering::Acquire) {return Err(format!("Export abgebrochen. {saved} Fotos bereits gespeichert."));}
        let result=(||{
            let cropped=crop(img,r);
            let bytes=match o.format.as_str() {
                "jpg"=>encode_jpeg(&cropped,o.quality,o.dpi,o.date)?,
                "png"|"tif"=>{
                    let mut cursor=std::io::Cursor::new(Vec::new());
                    DynamicImage::ImageRgb8(cropped).write_to(&mut cursor,
                        if o.format=="png"{ImageFormat::Png}else{ImageFormat::Tiff}).map_err(|e|e.to_string())?;
                    cursor.into_inner()
                },
                _=>return Err("Unbekanntes Ausgabeformat.".to_string()),
            };
            let base=if let Some(date)=o.date {format!("{}_{}",o.prefix,date.format("%Y%m%d"))}
            else{o.prefix.clone()};
            save_new(&o.folder,&base,&o.format,&bytes)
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
        let bytes=encode_jpeg(&img,95,Some(600),Some(d)).unwrap();
        assert_eq!(image::load_from_memory(&bytes).unwrap().width(),32);
        assert_eq!(u16::from_be_bytes([bytes[14],bytes[15]]),600);
        let exif=exif::Reader::new().read_from_container(&mut std::io::Cursor::new(bytes)).unwrap();
        let f=exif.get_field(exif::Tag::DateTimeOriginal,exif::In::PRIMARY).unwrap();
        assert_eq!(f.display_value().to_string(),"1985-04-03 00:00:00");
        assert!(exif.get_field(exif::Tag::DateTimeDigitized,exif::In::PRIMARY).is_none());
    }
    #[test]
    fn german_date() {
        assert_eq!(parse_date("6.5.2001").unwrap(),NaiveDate::from_ymd_opt(2001,5,6));
        assert_eq!(parse_date("06.12.2010").unwrap(),NaiveDate::from_ymd_opt(2010,12,6));
        assert_eq!(parse_date(" 29.2.2000 ").unwrap(),NaiveDate::from_ymd_opt(2000,2,29));
        assert_eq!(parse_date(" ").unwrap(),None);
        for bad in ["31.4.2010","29.2.2001","0.1.2000","6.5.01","6.5.0000","001.1.2000","1.13.2000","6.5.2001 00:00:00"] {
            assert!(parse_date(bad).is_err(),"unexpected valid date: {bad}");
        }
    }
    #[test]
    fn export_uses_date_without_time_in_filename() {
        let dir=tempfile::tempdir().unwrap();
        let img=RgbImage::from_pixel(32,32,image::Rgb([80,120,160]));
        let o=Options {folder:dir.path().to_path_buf(),prefix:"Foto".into(),format:"jpg".into(),
            quality:95,dpi:Some(600),date:parse_date("6.5.2001").unwrap()};
        let r=Region::from_rect(0.,0.,32.,32.);
        assert_eq!(export(&img,&[r.clone(),r],&o,&AtomicBool::new(false),|_,_|{}).unwrap(),2);
        assert!(dir.path().join("Foto_20010506.jpg").is_file());
        assert!(dir.path().join("Foto_20010506_01.jpg").is_file());
    }
    #[test]
    fn does_not_overwrite() {
        let dir=tempfile::tempdir().unwrap();
        let a=save_new(dir.path(),"Foto","jpg",b"old").unwrap();
        let b=save_new(dir.path(),"Foto","jpg",b"new").unwrap();
        assert_ne!(a,b);
        assert_eq!(std::fs::read(a).unwrap(),b"old");
    }
}
