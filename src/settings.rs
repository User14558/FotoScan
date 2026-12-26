use serde::{Deserialize, Serialize};
use std::{path::PathBuf,collections::BTreeMap};
use crate::scanner::{Device,Capabilities,Geometry};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub device: String,
    pub dpi: u32,
    pub scan_mode: String,
    pub quality: u8,
    pub output_dpi: u32,
    pub additional_margin_mm: f64,
    pub date: String,
    pub format: String,
    pub directory: String,
    pub prefix: String,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            device: String::new(),
            dpi: 600,
            scan_mode: "single".into(),
            quality: 95,
            output_dpi: 600,
            additional_margin_mm: 0.,
            date: String::new(),
            format: "jpg".into(),
            directory: String::new(),
            prefix: "Foto".into(),
        }
    }
}
fn config_dir() -> Option<PathBuf> {
    let home = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".config")))?;
    Some(home.join("FotoScan"))
}
impl Settings {
    /// Unknown modes in a newer or manually edited configuration are
    /// treated as the safe default, without discarding other preferences.
    pub fn scan_mode_id(&self) -> &str {
        if self.scan_mode == "triple" { "triple" } else { "single" }
    }
    pub fn load() -> Self {
        config_dir().map(|p|p.join("settings.json")).and_then(|p| std::fs::read(p).ok())
            .and_then(|v| serde_json::from_slice::<Self>(&v).ok())
            .unwrap_or_default()
    }
    pub fn save(&self) -> Result<(), String> {
        write_config("settings.json",self)
    }
}
fn write_config(filename:&str,value:&impl Serialize)->Result<(),String>{
    use std::io::Write;
    let dir=config_dir().ok_or("Kein Konfigurationsordner verfügbar.")?;
    std::fs::create_dir_all(&dir).map_err(|e|e.to_string())?;
    let mut tmp=tempfile::NamedTempFile::new_in(&dir).map_err(|e|e.to_string())?;
    serde_json::to_writer_pretty(&mut tmp,value).map_err(|e|e.to_string())?;
    tmp.flush().map_err(|e|e.to_string())?;
    tmp.persist(dir.join(filename)).map_err(|e|e.error.to_string())?;
    Ok(())
}

// Separate file: a stale/corrupt capability cache cannot discard user settings.
#[derive(Clone,Debug,Serialize,Deserialize)]
pub struct CachedScanner{
    make:String,
    model:String,
    pub capabilities:Capabilities,
    // Pixel-based geometry may depend on DPI. Cache successful probes,
    // including explicit "geometry unavailable" responses, at each DPI.
    pixel_geometries:BTreeMap<u32,Option<Geometry>>,
}
impl CachedScanner{
    fn new(device:&Device,caps:Capabilities)->Self{
        Self{make:device.make.clone(),model:device.model.clone(),capabilities:caps,pixel_geometries:BTreeMap::new()}
    }
    fn matches(&self,device:&Device)->bool{
        self.make==device.make&&self.model==device.model&&self.capabilities.valid()
            &&self.pixel_geometries.values().all(|g|g.is_none_or(|g|g.valid()))
    }
    // Outer None: not yet queried at this DPI. Some(None): known unavailable.
    pub fn geometry_for(&self,dpi:u32)->Option<Option<Geometry>>{
        let g=self.capabilities.geometry;
        if !g.is_some_and(|g|g.is_pixels())||self.capabilities.geometry_dpi==Some(dpi){Some(g)}
        else{self.pixel_geometries.get(&dpi).copied()}
    }
}
#[derive(Clone,Debug,Serialize,Deserialize)]
pub struct ScannerCache{
    version:u32,
    entries:BTreeMap<String,CachedScanner>,
}
impl Default for ScannerCache{
    fn default()->Self{Self{version:1,entries:BTreeMap::new()}}
}
impl ScannerCache{
    pub fn load()->Self{
        config_dir().and_then(|dir|std::fs::read(dir.join("scanner-cache.json")).ok())
            .and_then(|data|serde_json::from_slice::<Self>(&data).ok())
            .filter(|cache|cache.version==1).unwrap_or_default()
    }
    pub fn save(&self)->Result<(),String>{write_config("scanner-cache.json",self)}
    pub fn get(&self,device:&Device)->Option<&CachedScanner>{
        self.entries.get(&device.id).filter(|entry|entry.matches(device))
    }
    pub fn insert(&mut self,device:&Device,caps:Capabilities){
        self.entries.insert(device.id.clone(),CachedScanner::new(device,caps));
    }
    pub fn set_geometry(&mut self,device:&Device,dpi:u32,geometry:Option<Geometry>){
        if let Some(entry)=self.entries.get_mut(&device.id).filter(|e|e.matches(device)){
            entry.pixel_geometries.insert(dpi,geometry);
        }
    }
    pub fn invalidate(&mut self,devices:&[Device]){
        for d in devices{self.entries.remove(&d.id);}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scanner_cache_round_trip_per_device_and_dpi(){
        let canon=Device{id:"pixma:canon".into(),make:"Canon".into(),model:"LiDE 400".into()};
        let epson=Device{id:"escl:epson".into(),make:"Epson".into(),model:"XP-7100".into()};
        let mm=crate::scanner::parse_geometry(" -l 0..216mm [0]\n -t 0..297mm [0]\n -x 0..216mm [216]\n -y 0..297mm [297]").unwrap();
        let px=crate::scanner::parse_geometry(" -l 0..800pel [0]\n -t 0..1200pel [0]\n -x 0..800pel [800]\n -y 0..1200pel [1200]").unwrap();
        let mut cache=ScannerCache::default();
        cache.insert(&canon,Capabilities{resolutions:vec![75,300,600,4800],geometry:Some(mm),geometry_dpi:Some(75)});
        cache.insert(&epson,Capabilities{resolutions:vec![300,600],geometry:Some(px),geometry_dpi:Some(300)});
        assert!(cache.get(&canon).unwrap().geometry_for(4800).unwrap().is_some());
        assert!(cache.get(&epson).unwrap().geometry_for(600).is_none());
        cache.set_geometry(&epson,600,None);
        let mut restored:ScannerCache=serde_json::from_slice(&serde_json::to_vec(&cache).unwrap()).unwrap();
        assert_eq!(restored.get(&canon).unwrap().capabilities.resolutions,vec![75,300,600,4800]);
        assert!(matches!(restored.get(&epson).unwrap().geometry_for(600),Some(None)));
        let replacement=Device{model:"New scanner".into(),..epson.clone()};
        assert!(restored.get(&replacement).is_none());
        restored.invalidate(&[canon.clone()]);
        assert!(restored.get(&canon).is_none());
        assert!(restored.get(&epson).is_some());
    }
    #[test]
    fn old_settings_keep_existing_values_and_get_new_defaults() {
        let cfg:Settings=serde_json::from_str(r#"{"device":"pixma:scanner","dpi":1200,"quality":90,"half_resolution":true,"trim_mm":0.20,"extra_trim_mm":1.0,"trim_px":4,"prefix":"Scan"}"#).unwrap();
        assert_eq!(cfg.dpi,1200);
        assert_eq!(cfg.output_dpi,600);
        assert_eq!(cfg.additional_margin_mm,0.);
        assert_eq!(cfg.scan_mode_id(),"single");
        assert!(!serde_json::to_value(&cfg).unwrap().as_object().unwrap().contains_key("additional_margin_px"));
        assert_eq!(cfg.quality,90);
        assert_eq!(cfg.prefix,"Scan");
        assert!(cfg.date.is_empty());
    }
    #[test]
    fn settings_round_trip_stores_all_persistent_controls() {
        let cfg=Settings {
            device:"pixma:scanner".into(),dpi:1200,scan_mode:"triple".into(),
            quality:90,output_dpi:300,additional_margin_mm:0.4,
            date:"06.05.2001".into(),format:"tif".into(),
            directory:"/home/user/Bilder".into(),prefix:"Archiv".into(),
        };
        let decoded:Settings=serde_json::from_slice(&serde_json::to_vec(&cfg).unwrap()).unwrap();
        assert_eq!(decoded,cfg);
        assert_eq!(decoded.scan_mode_id(),"triple");
    }
    #[test]
    fn obsolete_fields_and_unrecognized_mode_do_not_discard_preferences() {
        let cfg:Settings=serde_json::from_str(r#"{"scan_mode":"quad","additional_margin_px":42,"additional_margin_mm":1.2,"scan_area":"quarter","dpi":1200,"prefix":"Alt"}"#).unwrap();
        assert_eq!(cfg.scan_mode_id(),"single");
        assert_eq!(cfg.additional_margin_mm,1.2);
        assert_eq!(cfg.dpi,1200);
        assert_eq!(cfg.prefix,"Alt");
        let value=serde_json::to_value(&cfg).unwrap();
        let fields=value.as_object().unwrap();
        assert!(!fields.contains_key("additional_margin_px"));
        assert!(!fields.contains_key("scan_area"));
    }
}
