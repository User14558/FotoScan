use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub device: String,
    pub dpi: u32,
    pub quality: u8,
    pub half_resolution: bool,
    pub format: String,
    pub directory: String,
    pub prefix: String,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            device: String::new(),
            dpi: 600,
            quality: 95,
            half_resolution: false,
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
