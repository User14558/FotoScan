use std::{env, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=assets/fotoscan.svg");
    println!("cargo:rerun-if-changed=assets/fotoscan.gresource.xml");
    let target = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"))
        .join("fotoscan.gresource");
    let status = Command::new("glib-compile-resources")
        .arg("--sourcedir=assets")
        .arg("--target")
        .arg(&target)
        .arg("assets/fotoscan.gresource.xml")
        .status()
        .expect("glib-compile-resources is required to build FotoScan");
    assert!(status.success(), "FotoScan icon resource compilation failed");
}
