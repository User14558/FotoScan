use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub device: String,
    pub dpi: u32,
    pub scan_area: String,
    pub quality: u8,
    pub output_dpi: u32,
    pub trim_mm: f64,
    pub trim_px: f64,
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
            scan_area: "full".into(),
            quality: 95,
            output_dpi: 600,
            trim_mm: 0.20,
            trim_px: 0.,
            date: String::new(),
            format: "jpg".into(),
            directory: String::new(),
            prefix: "Foto".into(),
        }
    }
}
fn file() -> Option<PathBuf> {
    let home = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".config")))?;
    Some(home.join("FotoScan").join("settings.json"))
}
impl Settings {
    pub fn load() -> Self {
        file().and_then(|p| std::fs::read(p).ok())
            .and_then(|v| serde_json::from_slice::<Self>(&v).ok())
            .unwrap_or_default()
    }
    pub fn save(&self) -> Result<(), String> {
        use std::io::Write;
        let path = file().ok_or("Kein Konfigurationsordner verfügbar.")?;
        let dir = path.parent().ok_or("Kein Konfigurationsordner verfügbar.")?;
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let mut tmp = tempfile::NamedTempFile::new_in(dir).map_err(|e| e.to_string())?;
        serde_json::to_writer_pretty(&mut tmp, self).map_err(|e| e.to_string())?;
        tmp.flush().map_err(|e| e.to_string())?;
        tmp.persist(path).map_err(|e| e.error.to_string())?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn old_settings_keep_existing_values_and_get_new_defaults() {
        let cfg:Settings=serde_json::from_str(r#"{"device":"pixma:scanner","dpi":1200,"quality":90,"half_resolution":true,"prefix":"Scan"}"#).unwrap();
        assert_eq!(cfg.dpi,1200);
        assert_eq!(cfg.scan_area,"full");
        assert_eq!(cfg.output_dpi,600);
        assert_eq!(cfg.trim_mm,0.20);
        assert_eq!(cfg.trim_px,0.);
        assert_eq!(cfg.quality,90);
        assert_eq!(cfg.prefix,"Scan");
        assert!(cfg.date.is_empty());
    }
    #[test]
    fn settings_round_trip_stores_both_resolutions_and_last_date() {
        let cfg=Settings {dpi:1200,scan_area:"half".into(),output_dpi:300,trim_mm:-0.35,trim_px:4.,date:"06.05.2001".into(),..Settings::default()};
        let decoded:Settings=serde_json::from_slice(&serde_json::to_vec(&cfg).unwrap()).unwrap();
        assert_eq!(decoded.dpi,1200);
        assert_eq!(decoded.scan_area,"half");
        assert_eq!(decoded.output_dpi,300);
        assert_eq!(decoded.trim_mm,-0.35);
        assert_eq!(decoded.trim_px,4.);
        assert_eq!(decoded.date,"06.05.2001");
    }
}
