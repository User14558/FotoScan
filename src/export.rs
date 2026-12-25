use crate::photos::{Region,crop};
use chrono::NaiveDateTime;
use image::{RgbImage, DynamicImage, ImageFormat};
use std::{io::{Write},path::{Path,PathBuf},sync::atomic::{AtomicBool,Ordering}};

#[derive(Clone)]
pub struct Options {
    pub folder: PathBuf,
    pub prefix: String,
    pub format: String,
    pub quality: u8,
    pub dpi: Option<u32>,
    pub date: Option<NaiveDateTime>,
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

fn exif(date:NaiveDateTime)->Vec<u8>{
    // Standard little-endian TIFF EXIF: IFD0 links to ExifIFD containing DateTimeOriginal.
    let value=date.format("%Y:%m:%d %H:%M:%S").to_string();
    let mut t=vec![b'I',b'I',42,0,8,0,0,0];
    t.extend_from_slice(&1u16.to_le_bytes()); // IFD0 count
    t.extend_from_slice(&0x8769u16.to_le_bytes()); // ExifIFD pointer
    t.extend_from_slice(&4u16.to_le_bytes()); // LONG
    t.extend_from_slice(&1u32.to_le_bytes());
    t.extend_from_slice(&26u32.to_le_bytes()); // IFD at 8+2+12+4
    t.extend_from_slice(&0u32.to_le_bytes()); // no next IFD
    t.extend_from_slice(&2u16.to_le_bytes());
    let offset=56u32; // 26+2+24+4
    for tag in [0x9003u16,0x9004u16] {
        t.extend_from_slice(&tag.to_le_bytes());
        t.extend_from_slice(&2u16.to_le_bytes()); // ASCII
        t.extend_from_slice(&20u32.to_le_bytes());
        t.extend_from_slice(&offset.to_le_bytes());
    }
    t.extend_from_slice(&0u32.to_le_bytes());
    t.extend_from_slice(value.as_bytes());t.push(0);
    let mut payload=b"Exif\0\0".to_vec();payload.extend_from_slice(&t);
    jpeg_segment(0xe1,&payload)
}

fn encode_jpeg(img:&RgbImage, quality:u8, dpi:Option<u32>, date:Option<NaiveDateTime>)->Result<Vec<u8>,String> {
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
            let base=if let Some(date)=o.date {format!("{}_{}",o.prefix,date.format("%Y%m%d_%H%M%S"))}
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
        let d=NaiveDateTime::parse_from_str("1985-04-03 14:25:00","%Y-%m-%d %H:%M:%S").unwrap();
        let img=RgbImage::from_pixel(32,32,image::Rgb([80,120,160]));
        let bytes=encode_jpeg(&img,95,Some(600),Some(d)).unwrap();
        assert_eq!(image::load_from_memory(&bytes).unwrap().width(),32);
        assert_eq!(u16::from_be_bytes([bytes[14],bytes[15]]),600);
        let exif=exif::Reader::new().read_from_container(&mut std::io::Cursor::new(bytes)).unwrap();
        let f=exif.get_field(exif::Tag::DateTimeOriginal,exif::In::PRIMARY).unwrap();
        assert_eq!(f.display_value().to_string(),"1985-04-03 14:25:00");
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
