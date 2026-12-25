mod export;
mod photos;
mod dust;
mod scanner;
mod settings;

use gtk4 as gtk;
use gtk::{cairo, glib, prelude::*};
use image::RgbImage;
use photos::Region;
use settings::{Settings,ScannerCache};
use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::Rc,
    sync::{mpsc, Arc, Mutex, atomic::{AtomicBool, Ordering}},
    time::Duration,
};

enum Message {
    Devices(Vec<scanner::Device>,bool),
    Capabilities(String,Result<scanner::Capabilities,String>),
    Geometry(String,u32,Result<Option<scanner::Geometry>,String>),
    Loaded(Arc<RgbImage>, Vec<Region>, Option<u32>, Option<scanner::ScanInfo>),
    DustFirst(dust::Frame,u32,scanner::ScanInfo),
    DustSecond(dust::Registered),
    DustFinished(dust::Outcome),
    Regions(Vec<Region>),
    Status(String),
    Progress(f64),
    Done(String),
    Error(String),
}
#[derive(Clone)]
struct DustSeries {
    reference:dust::Frame,
    second:Option<dust::Registered>,
    dpi:u32,
    info:scanner::ScanInfo,
}
struct Comparison {
    original:cairo::ImageSurface,
    details:Rc<dust::Details>,
    position:Rc<Cell<usize>>,
}
struct DetailDialog{
    window:gtk::Window,
    #[cfg(test)]
    previous:gtk::Button,
    #[cfg(test)]
    next:gtk::Button,
    #[cfg(test)]
    counter:gtk::Label,
}
struct DetailSurfaces{
    before:cairo::ImageSurface,
    after:cairo::ImageSurface,
    mark:(f64,f64,f64,f64),
}
#[derive(Default)]
struct View {
    image: Option<Arc<RgbImage>>,
    preview: Option<cairo::ImageSurface>,
    regions: Vec<Region>,
    selected: Option<usize>,
    dpi: Option<u32>,
    scan_info: Option<scanner::ScanInfo>,
    drag: Option<(f32,f32,f32,f32)>,
}
impl View {
    fn fit(&self, width:i32, height:i32)->Option<(f64,f64,f64)> {
        let img=self.image.as_ref()?;
        let scale=((width.max(1) as f64-16.).max(1.)/img.width() as f64)
            .min((height.max(1) as f64-16.).max(1.)/img.height() as f64);
        Some((scale,(width as f64-scale*img.width() as f64)/2.,
            (height as f64-scale*img.height() as f64)/2.))
    }
    fn to_image(&self,width:i32,height:i32,x:f64,y:f64,clamp:bool)->Option<(f32,f32)> {
        let (s,ox,oy)=self.fit(width,height)?;
        let img=self.image.as_ref()?;
        let (x,y)=(((x-ox)/s) as f32,((y-oy)/s) as f32);
        let (w,h)=(img.width() as f32,img.height() as f32);
        if !clamp && (x<0.||y<0.||x>w||y>h) {return None;}
        Some((x.clamp(0.,w),y.clamp(0.,h)))
    }
}
fn preview_surface(img:&RgbImage)->Result<cairo::ImageSurface,String> {
    let factor=(1800.0/img.width().max(img.height()) as f64).min(1.0);
    let (w,h)=((img.width() as f64*factor).round().max(1.) as u32,
        (img.height() as f64*factor).round().max(1.) as u32);
    let small=image::imageops::resize(img,w,h,image::imageops::FilterType::Triangle);
    surface_from_rgb(&small)
}
fn surface_from_rgb(img:&RgbImage)->Result<cairo::ImageSurface,String>{
    let (w,h)=img.dimensions();
    let mut surface=cairo::ImageSurface::create(cairo::Format::Rgb24,w as i32,h as i32).map_err(|e|e.to_string())?;
    let stride=surface.stride() as usize;
    {
        let mut data=surface.data().map_err(|e|e.to_string())?;
        for (x,y,p) in img.enumerate_pixels() {
            let i=y as usize*stride+x as usize*4;
            let v=((p[0] as u32)<<16)|((p[1] as u32)<<8)|p[2] as u32;
            data[i..i+4].copy_from_slice(&v.to_ne_bytes());
        }
    }
    surface.mark_dirty();
    Ok(surface)
}

struct Ui {
    window:gtk::ApplicationWindow,
    canvas:gtk::DrawingArea,
    device:gtk::ComboBoxText,
    refresh:gtk::Button,
    resolution:gtk::ComboBoxText,
    scan_area:gtk::ComboBoxText,
    scan_geometry:Cell<Option<scanner::Geometry>>,
    geometry_ready:Cell<bool>,
    scanner_cache:RefCell<ScannerCache>,
    preferred_scan_area:Cell<scanner::ScanArea>,
    changing_scan_area:Cell<bool>,
    scan:gtk::Button,
    scan_mode:gtk::ComboBoxText,
    compare:gtk::ToggleButton,
    compare_detail:gtk::Button,
    dust_series:RefCell<Option<DustSeries>>,
    comparison:RefCell<Option<Comparison>>,
    open:gtk::Button,
    cancel_button:gtk::Button,
    detect:gtk::Button,
    whole:gtk::Button,
    delete:gtk::Button,
    clear:gtk::Button,
    rotate_left:gtk::Button,
    rotate_right:gtk::Button,
    angle:gtk::SpinButton,
    trim_label:gtk::Label,
    trim:gtk::SpinButton,
    count:gtk::Label,
    folder:gtk::Entry,
    browse:gtk::Button,
    format:gtk::ComboBoxText,
    quality:gtk::ComboBoxText,
    quality_row:gtk::Box,
    storage_resolution:gtk::ComboBoxText,
    prefix:gtk::Entry,
    date:gtk::Entry,
    export_button:gtk::Button,
    status:gtk::Label,
    progress:gtk::ProgressBar,
    view:Rc<RefCell<View>>,
    busy:Cell<bool>,
    scanning:Cell<bool>,
    live_frame:Arc<Mutex<Option<RgbImage>>>,
    live_surface:RefCell<Option<cairo::ImageSurface>>,
    changing_angle:Cell<bool>,
    trim_in_pixels:Cell<bool>,
    saved_margin_mm:Cell<f64>,
    saved_margin_px:Cell<f64>,
    changing_storage_resolution:Cell<bool>,
    storage_limit:Cell<Option<u32>>,
    preferred_output_dpi:Cell<u32>,
    preferred_scan_dpi:Cell<u32>,
    changing_scan_resolution:Cell<bool>,
    saved_date:RefCell<String>,
    cancel:Arc<AtomicBool>,
    tx:mpsc::Sender<Message>,
    saved_device:RefCell<String>,
    devices:RefCell<Vec<scanner::Device>>,
}
fn button(text:&str)->gtk::Button {gtk::Button::with_label(text)}
// Keep the native spin button and its keyboard/hold-to-repeat behaviour,
// but use matched, theme-coloured strokes instead of mismatched theme icons.
fn spin_buttons(spin:&gtk::SpinButton)->Vec<(gtk::Button,bool)> {
    let mut result=Vec::new();
    let mut child=spin.first_child();
    while let Some(widget)=child {
        child=widget.next_sibling();
        if let Ok(button)=widget.downcast::<gtk::Button>() {
            let plus=if button.has_css_class("up") || button.has_css_class("fotoscan-spin-plus"){Some(true)}
                else if button.has_css_class("down") || button.has_css_class("fotoscan-spin-minus"){Some(false)}
                else{match button.icon_name().as_deref(){
                    Some("list-add-symbolic")=>Some(true),
                    Some("list-remove-symbolic")=>Some(false),
                    _=>None,
                }};
            if let Some(plus)=plus{result.push((button,plus));}
        }
    }
    result
}
fn update_spin_buttons(spin:&gtk::SpinButton) {
    let a=spin.adjustment();
    let value=a.value();
    for (button,plus) in spin_buttons(spin) {
        button.set_sensitive(if plus{value<a.upper()-1e-8}else{value>a.lower()+1e-8});
    }
}
fn style_spin_buttons(spin:&gtk::SpinButton) {
    spin.set_wrap(false);
    for (button,plus) in spin_buttons(spin) {
        button.add_css_class(if plus{"fotoscan-spin-plus"}else{"fotoscan-spin-minus"});
        let icon=gtk::DrawingArea::new();
        icon.set_content_width(16);icon.set_content_height(16);icon.set_can_target(false);
        icon.set_draw_func(move|area,cr,w,h|{
            let color=area.style_context().color();
            let alpha=color.alpha() as f64 * if area.is_sensitive(){1.0}else{0.45};
            cr.set_source_rgba(color.red() as f64,color.green() as f64,color.blue() as f64,alpha);
            cr.set_line_width(1.5);
            let x=w as f64/2.;let y=h as f64/2.;
            cr.move_to(x-5.,y);cr.line_to(x+5.,y);
            if plus{cr.move_to(x,y-5.);cr.line_to(x,y+5.);}
            let _=cr.stroke();
        });
        icon.connect_state_flags_changed(|icon,_|icon.queue_draw());
        button.set_child(Some(&icon));
        button.add_css_class("image-button");
    }
    spin.connect_value_changed(update_spin_buttons);
    let weak=spin.downgrade();
    spin.adjustment().connect_changed(move|_|{
        if let Some(spin)=weak.upgrade(){update_spin_buttons(&spin);}
    });
    update_spin_buttons(spin);
}
fn label(text:&str)->gtk::Label {
    let l=gtk::Label::new(Some(text));l.set_xalign(0.0);l
}
fn margin(w:&impl IsA<gtk::Widget>,n:i32) {
    w.set_margin_top(n);w.set_margin_bottom(n);w.set_margin_start(n);w.set_margin_end(n);
}
fn combo(items:&[(&str,&str)],active:&str)->gtk::ComboBoxText {
    let c=gtk::ComboBoxText::new();
    for (id,name) in items {c.append(Some(id),name);}
    if !c.set_active_id(Some(active)){c.set_active(Some(0));}
    c
}
fn row(parent:&gtk::Box,name:&str,widget:&impl IsA<gtk::Widget>)->gtk::Box {
    let line=gtk::Box::new(gtk::Orientation::Horizontal,6);
    let name=label(name);name.set_width_chars(17);line.append(&name);
    widget.set_hexpand(true);line.append(widget);parent.append(&line);
    line
}
const DATE_HELP:&str="T.M.JJ oder T.M.JJJJ. Zweistellige Jahreszahlen werden zum jüngsten passenden Jahr ergänzt. Leer = heutiges Datum.";
fn canonical_date(date:Option<chrono::NaiveDate>)->String {
    date.map(|d|d.format("%d.%m.%Y").to_string()).unwrap_or_default()
}
impl Ui {
    fn new(app:&gtk::Application)->(Rc<Self>,mpsc::Receiver<Message>) {
        Self::with_settings(app,Settings::load(),ScannerCache::load())
    }
    fn with_settings(app:&gtk::Application,cfg:Settings,scanner_cache:ScannerCache)->(Rc<Self>,mpsc::Receiver<Message>) {
        let saved_date=canonical_date(export::parse_date(&cfg.date).unwrap_or(None));
        let preferred_output_dpi=if export::valid_dpi(cfg.output_dpi){cfg.output_dpi}else{600};
        let configured_scan_dpi=if export::valid_dpi(cfg.dpi){cfg.dpi}else{600};
        let trim_mm=if cfg.additional_margin_mm.is_finite(){(cfg.additional_margin_mm.clamp(0.,photos::MAX_EXTRA_MARGIN_MM)*10.).round()/10.}else{0.};
        let trim_px=if cfg.additional_margin_px.is_finite(){cfg.additional_margin_px.clamp(0.,photos::MAX_EXTRA_MARGIN_PX)}else{0.};
        let window=gtk::ApplicationWindow::builder().application(app)
            .title(format!("FotoScan {}",env!("CARGO_PKG_VERSION")))
            .default_width(1120).default_height(790).build();
        let root=gtk::Box::new(gtk::Orientation::Vertical,8);margin(&root,12);
        window.set_child(Some(&root));
        let top=gtk::Box::new(gtk::Orientation::Horizontal,8);
        let device=gtk::ComboBoxText::new();device.set_hexpand(true);
        let refresh=button("Scanner suchen");
        refresh.set_tooltip_text(Some("Scannerliste neu suchen und gespeicherte Scanner-Eigenschaften aktualisieren"));
        let resolution=gtk::ComboBoxText::new();
        resolution.set_tooltip_text(Some("Vom gewählten Scanner gemeldete Farbscan-Auflösungen. Sehr hohe Auflösungen benötigen viel Arbeitsspeicher, Speicherplatz und Zeit."));
        let scan_area=combo(&[("full","Voll")],"full");
        let preferred_scan_area=scanner::ScanArea::from_id(&cfg.scan_area);
        let scan=button("Scannen");scan.add_css_class("suggested-action");
        let open=button("Bild öffnen");
        let cancel_button=button("Abbrechen");
        top.append(&label("Scanner"));top.append(&device);top.append(&refresh);top.append(&label("Scanauflösung"));top.append(&resolution);
        top.append(&label("Scanbereich"));top.append(&scan_area);
        top.append(&scan);top.append(&open);top.append(&cancel_button);root.append(&top);

        let paned=gtk::Paned::new(gtk::Orientation::Horizontal);
        paned.set_vexpand(true);paned.set_wide_handle(true);
        let left=gtk::Box::new(gtk::Orientation::Vertical,6);
        let canvas=gtk::DrawingArea::new();canvas.set_hexpand(true);canvas.set_vexpand(true);
        canvas.set_content_width(480);canvas.set_content_height(360);
        left.append(&canvas);
        let caption=label("Bereich aufziehen zum Hinzufügen · Anklicken zum Auswählen");
        caption.add_css_class("dim-label");caption.set_wrap(true);caption.set_hexpand(true);
        let compare=gtk::ToggleButton::with_label("Original anzeigen");
        compare.set_tooltip_text(Some("Vergleicht die Vorschau mit dem unbereinigten ersten Scan. Gespeichert wird immer das korrigierte Bild."));
        compare.set_visible(false);
        let compare_detail=button("Korrekturdetail");
        compare_detail.set_tooltip_text(Some("Alle Korrekturstellen mit Vorher/Nachher-Ausschnitten durchblättern"));
        compare_detail.set_visible(false);
        let caption_row=gtk::Box::new(gtk::Orientation::Horizontal,6);
        caption_row.append(&caption);caption_row.append(&compare);caption_row.append(&compare_detail);
        left.append(&caption_row);
        paned.set_start_child(Some(&left));paned.set_resize_start_child(true);
        let sidebar=gtk::Box::new(gtk::Orientation::Vertical,5);margin(&sidebar,6);
        let scan_mode=combo(&[("single","Einzelscan"),("triple","Dreifachscan")],"single");
        scan_mode.set_tooltip_text(Some("Experimentelle Staubentfernung: Drei Scans derselben Fotos bei jeweils veränderten Positionen. Hoher Speicherbedarf; 1200 dpi empfohlen."));
        row(&sidebar,"Scanmodus",&scan_mode);
        let count=label("Keine Fotos erkannt");count.add_css_class("title-3");sidebar.append(&count);
        let detect=button("Fotos erkennen");detect.set_tooltip_text(Some("Fotos automatisch erkennen"));
        let whole=button("Gesamter Scan");whole.set_tooltip_text(Some("Gesamten Scan als Foto übernehmen"));
        let recognition=gtk::Box::new(gtk::Orientation::Horizontal,5);
        detect.set_hexpand(true);whole.set_hexpand(true);
        recognition.append(&detect);recognition.append(&whole);sidebar.append(&recognition);
        let controls=gtk::Box::new(gtk::Orientation::Horizontal,5);
        let delete=button("Auswahl löschen");let clear=button("Alle löschen");
        delete.set_hexpand(true);clear.set_hexpand(true);
        controls.append(&delete);controls.append(&clear);sidebar.append(&controls);
        let angle=gtk::SpinButton::with_range(-90.,90.,0.01);angle.set_digits(2);
        angle.set_width_chars(6);angle.set_max_width_chars(6);style_spin_buttons(&angle);
        angle.set_tooltip_text(Some("Neigung des ausgewählten Bereichs in Grad"));
        let turns=gtk::Box::new(gtk::Orientation::Horizontal,4);
        let rotate_left=button("↶");let rotate_right=button("↷");
        rotate_left.set_tooltip_text(Some("90° gegen den Uhrzeigersinn drehen"));
        rotate_right.set_tooltip_text(Some("90° im Uhrzeigersinn drehen"));
        turns.append(&label("Neigung"));turns.append(&angle);
        turns.append(&label("Drehung"));turns.append(&rotate_left);turns.append(&rotate_right);sidebar.append(&turns);
        let trim_row=gtk::Box::new(gtk::Orientation::Horizontal,6);
        let trim_label=label("Zusätzlicher Rand (mm)");trim_label.set_width_chars(17);
        let trim=gtk::SpinButton::with_range(0.,photos::MAX_EXTRA_MARGIN_MM,0.1);
        trim.set_digits(1);trim.set_increments(0.1,0.5);trim.set_numeric(true);trim.set_snap_to_ticks(true);
        trim.set_width_chars(6);trim.set_value(trim_mm);trim.set_hexpand(true);style_spin_buttons(&trim);
        trim.set_tooltip_text(Some("0 mm: 0,5 mm Beschnitt je Kante. 0,5 mm: erkannte Grenze. Größere Werte fügen vorhandenen Scanrand hinzu."));
        trim_row.append(&trim_label);trim_row.append(&trim);sidebar.append(&trim_row);
        sidebar.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        let heading=label("Ausgabe");heading.add_css_class("title-3");sidebar.append(&heading);
        let folder_box=gtk::Box::new(gtk::Orientation::Horizontal,5);
        let folder=gtk::Entry::new();folder.set_text(&cfg.directory);folder.set_hexpand(true);folder.set_width_chars(10);
        let browse=button("…");browse.set_tooltip_text(Some("Zielordner auswählen"));
        folder_box.append(&folder);folder_box.append(&browse);
        sidebar.append(&label("Zielordner"));sidebar.append(&folder_box);
        let format=combo(&[("jpg","JPEG (MozJPEG)"),("png","PNG"),("tif","TIFF")],&cfg.format);
        row(&sidebar,"Dateiformat",&format);
        let qualities=gtk::ComboBoxText::new();
        for q in (50..=100).step_by(5) {qualities.append(Some(&q.to_string()),&format!("{q} %"));}
        if !qualities.set_active_id(Some(&cfg.quality.to_string())) {qualities.set_active_id(Some("95"));}
        let quality_row=row(&sidebar,"JPEG-Qualität",&qualities);
        let storage_resolution=gtk::ComboBoxText::new();
        storage_resolution.set_tooltip_text(Some("Speicherauflösung des tatsächlich geladenen Scans. Ohne bekannte Scanauflösung bleibt die ursprüngliche Pixelzahl erhalten."));
        row(&sidebar,"Speicherauflösung",&storage_resolution);
        let prefix=gtk::Entry::new();prefix.set_text(&cfg.prefix);prefix.set_width_chars(10);
        row(&sidebar,"Dateipräfix",&prefix);
        let date=gtk::Entry::new();date.set_placeholder_text(Some("leer = heute"));
        date.set_text(&saved_date);date.set_width_chars(10);
        date.set_tooltip_text(Some(DATE_HELP));
        row(&sidebar,"Aufnahmedatum",&date);
        let export_button=button("Fotos speichern");export_button.add_css_class("suggested-action");
        margin(&export_button,6);
        // Keep the save button outside the scrollable settings.
        let scroll=gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never)
            .min_content_width(330).propagate_natural_width(true).vexpand(true).child(&sidebar).build();
        let right=gtk::Box::new(gtk::Orientation::Vertical,0);
        right.append(&scroll);right.append(&export_button);
        paned.set_end_child(Some(&right));paned.set_resize_end_child(false);paned.set_shrink_end_child(false);
        paned.set_position(730);root.append(&paned);
        let status=label("Bereit");status.set_wrap(true);status.set_selectable(true);
        let progress=gtk::ProgressBar::new();progress.set_show_text(true);
        root.append(&progress);root.append(&status);
        let (tx,rx)=mpsc::channel();
        let ui=Rc::new(Self {
            window,canvas,device,refresh,resolution,scan_area,scan_geometry:Cell::new(None),geometry_ready:Cell::new(false),scanner_cache:RefCell::new(scanner_cache),preferred_scan_area:Cell::new(preferred_scan_area),changing_scan_area:Cell::new(false),scan,scan_mode,compare,compare_detail,dust_series:RefCell::new(None),comparison:RefCell::new(None),open,cancel_button,detect,whole,delete,clear,
            rotate_left,rotate_right,angle,trim_label,trim,count,folder,browse,format,quality:qualities,quality_row,storage_resolution,prefix,date,export_button,
            status,progress,view:Rc::new(RefCell::new(View::default())),busy:Cell::new(false),scanning:Cell::new(false),live_frame:Arc::new(Mutex::new(None)),live_surface:RefCell::new(None),
            changing_angle:Cell::new(false),trim_in_pixels:Cell::new(false),saved_margin_mm:Cell::new(trim_mm),saved_margin_px:Cell::new(trim_px),changing_storage_resolution:Cell::new(false),storage_limit:Cell::new(None),
            preferred_output_dpi:Cell::new(preferred_output_dpi),preferred_scan_dpi:Cell::new(configured_scan_dpi),changing_scan_resolution:Cell::new(false),saved_date:RefCell::new(saved_date),cancel:Arc::new(AtomicBool::new(false)),tx,
            saved_device:RefCell::new(cfg.device),
            devices:RefCell::new(Vec::new()),
        });
        (ui,rx)
    }
    fn scan_dpi(&self)->Option<u32> {
        self.resolution.active_id().and_then(|s|s.parse().ok())
    }
    fn apply_scan_resolutions(&self,values:&[u32]) {
        self.changing_scan_resolution.set(true);
        self.resolution.remove_all();
        for &dpi in values {self.resolution.append(Some(&dpi.to_string()),&format!("{dpi} dpi"));}
        if let Some(selected)=values.iter().rev().find(|&&n|n<=self.preferred_scan_dpi.get()).or_else(||values.first()){
            self.resolution.set_active_id(Some(&selected.to_string()));
        }
        self.changing_scan_resolution.set(false);
    }
    fn selected_scan_area(&self)->scanner::ScanArea{
        self.scan_area.active_id().as_deref().map(scanner::ScanArea::from_id).unwrap_or_default()
    }
    fn update_scan_area_tooltip(&self){
        let text=if let Some(g)=self.scan_geometry.get(){
            format!("Voll: gesamte Fläche. Halbe Höhe: volle Breite, obere Hälfte der Scanfläche.\nGewählt: {}. Maximale Fläche: {}.",
                g.description(self.selected_scan_area()),g.description(scanner::ScanArea::Full))
        }else{"Der Scanner meldet keinen einstellbaren Scanbereich. Es wird seine Standardfläche verwendet.".into()};
        self.scan_area.set_tooltip_text(Some(&text));
    }
    fn apply_scan_geometry(&self,geometry:Option<scanner::Geometry>){
        self.scan_geometry.set(geometry);
        self.geometry_ready.set(true);
        self.changing_scan_area.set(true);
        self.scan_area.remove_all();
        self.scan_area.append(Some("full"),"Voll");
        if geometry.is_some(){
            self.scan_area.append(Some("half"),"Halbe Höhe");
        }
        if !self.scan_area.set_active_id(Some(self.preferred_scan_area.get().id())){
            self.scan_area.set_active(Some(0));
        }
        self.changing_scan_area.set(false);
        self.update_scan_area_tooltip();
    }
    fn selected_device(&self)->Option<scanner::Device>{
        let id=self.device.active_id()?;
        self.devices.borrow().iter().find(|d|d.id==id.as_str()).cloned()
    }
    fn clear_scan_geometry(&self){
        self.apply_scan_geometry(None);
        self.geometry_ready.set(false);
    }
    fn persist_scanner_cache(&self)->Option<String>{
        self.scanner_cache.borrow().save().err().map(|e|format!("Scanner-Eigenschaften konnten nicht gespeichert werden: {e}"))
    }
    fn show_scanner_properties(&self,device:&scanner::Device){
        let max=self.scanner_cache.borrow().get(device).and_then(|entry|entry.capabilities.resolutions.last().copied()).unwrap_or(0);
        let area=self.scan_geometry.get().map(|g|format!("Maximale Scanfläche: {}.",g.description(scanner::ScanArea::Full)))
            .unwrap_or_else(||"Keine einstellbare Scanfläche gemeldet.".into());
        self.end(&format!("{} Scanner gefunden. Maximale Scanauflösung: {max} dpi. {area}",self.devices.borrow().len()),true);
    }
    fn request_geometry(&self){
        let (Some(device),Some(dpi))=(self.selected_device(),self.scan_dpi())else{
            self.clear_scan_geometry();self.controls();return;
        };
        let cached=self.scanner_cache.borrow().get(&device).map(|entry|entry.geometry_for(dpi));
        match cached{
            Some(Some(geometry))=>{
                self.apply_scan_geometry(geometry);
                self.show_scanner_properties(&device);
            }
            Some(None)=>{
                // Pixel geometry depends on DPI. Query once at the new
                // density, then reuse the persisted response on future scans.
                self.begin(&format!("Scanfläche für {dpi} dpi wird einmalig abgefragt …"));
                self.clear_scan_geometry();self.controls();
                let (tx,cancel,id)=(self.tx.clone(),self.cancel.clone(),device.id);
                std::thread::spawn(move||{
                    let result=scanner::geometry_at_dpi(&id,dpi,&cancel);
                    let _=tx.send(Message::Geometry(id,dpi,result));
                });
            }
            None=>{
                self.clear_scan_geometry();
                self.end("Keine gespeicherten Scanner-Eigenschaften. Bitte Scanner suchen.",false);
            }
        }
    }
    fn request_resolutions(&self) {
        let Some(device)=self.selected_device()else{
            self.apply_scan_resolutions(&[]);self.clear_scan_geometry();self.controls();return;
        };
        self.saved_device.replace(device.id.clone());
        let cached=self.scanner_cache.borrow().get(&device).map(|entry|entry.capabilities.resolutions.clone());
        if let Some(values)=cached{
            self.apply_scan_resolutions(&values);
            self.request_geometry();
            return;
        }
        self.begin("Scanner-Eigenschaften werden einmalig abgefragt …");
        self.apply_scan_resolutions(&[]);
        self.clear_scan_geometry();
        self.controls();
        let (tx,cancel,preferred,id)=(self.tx.clone(),self.cancel.clone(),self.preferred_scan_dpi.get(),device.id);
        std::thread::spawn(move||{
            let result=scanner::capabilities(&id,preferred,&cancel);
            let _=tx.send(Message::Capabilities(id,result));
        });
    }
    fn format(&self)->String {
        self.format.active_id().map(|s|s.to_string()).unwrap_or_else(||"jpg".into())
    }
    fn quality(&self)->u8 {
        self.quality.active_id().and_then(|s|s.parse().ok()).unwrap_or(95)
    }
    fn settings(&self)->Settings {
        let (trim_mm,trim_px)=self.trim_values();
        Settings {device:self.device.active_id().map(|s|s.to_string()).unwrap_or_else(||self.saved_device.borrow().clone()),
            dpi:self.preferred_scan_dpi.get(),scan_area:self.preferred_scan_area.get().id().into(),quality:self.quality(),format:self.format(),directory:self.folder.text().to_string(),
            prefix:self.prefix.text().to_string(),output_dpi:self.preferred_output_dpi.get(),date:self.saved_date.borrow().clone(),additional_margin_mm:trim_mm,additional_margin_px:trim_px}
    }
    fn save_settings(&self) {
        if let Err(e)=self.settings().save() {self.status.set_text(&format!("Einstellungen nicht gespeichert: {e}"));}
    }
    fn output_dpi(&self)->Option<u32> {
        self.storage_resolution.active_id().and_then(|s|s.parse().ok())
    }
    fn refresh_storage_resolution(&self) {
        let limit={
            let v=self.view.borrow();
            // The input selector describes the next scan, not this image.
            if v.image.is_some(){v.dpi}else{self.scan_dpi()}
        };
        if self.storage_limit.get()==limit && self.storage_resolution.active_id().is_some(){return;}
        self.storage_limit.set(limit);
        self.changing_storage_resolution.set(true);
        self.storage_resolution.remove_all();
        if let Some(max)=limit {
            let choices=export::output_choices(max,self.preferred_output_dpi.get());
            for dpi in &choices {
                self.storage_resolution.append(Some(&dpi.to_string()),&format!("{dpi} dpi"));
            }
            let selected=choices.iter().rev().find(|&&n|n<=self.preferred_output_dpi.get()).or_else(||choices.first());
            if let Some(selected)=selected{self.storage_resolution.set_active_id(Some(&selected.to_string()));}
        }else{
            self.storage_resolution.append(Some("original"),"Originalgröße");
            self.storage_resolution.set_active(Some(0));
        }
        self.changing_storage_resolution.set(false);
    }
    fn trim_values(&self)->(f64,f64) {
        if self.trim_in_pixels.get(){(self.saved_margin_mm.get(),self.trim.value())}
        else{(self.trim.value(),self.saved_margin_px.get())}
    }
    fn trim_for_dpi(&self,dpi:Option<u32>)->f32 {
        let (mm,px)=self.trim_values();
        photos::margin_trim_pixels(mm,px,dpi)
    }
    fn refresh_trim_unit(&self) {
        let pixels={
            let v=self.view.borrow();
            v.image.is_some() && v.dpi.is_none()
        };
        if pixels==self.trim_in_pixels.get(){return;}
        let (mm,px)=self.trim_values();
        self.saved_margin_mm.set(mm);self.saved_margin_px.set(px);
        self.trim_in_pixels.set(pixels);
        if pixels {
            self.trim_label.set_text("Zusätzlicher Rand (px)");
            self.trim.set_range(0.,photos::MAX_EXTRA_MARGIN_PX);self.trim.set_increments(1.,10.);
            self.trim.set_digits(0);self.trim.set_value(px);
            self.trim.set_tooltip_text(Some("Ohne bekannte Scanauflösung wird vorhandener Rand in Originalpixeln ergänzt (0 = unverändert)."));
        }else{
            self.trim_label.set_text("Zusätzlicher Rand (mm)");
            self.trim.set_range(0.,photos::MAX_EXTRA_MARGIN_MM);self.trim.set_increments(0.1,0.5);
            self.trim.set_digits(1);self.trim.set_value(mm);
            self.trim.set_tooltip_text(Some("0 mm: 0,5 mm Beschnitt je Kante. 0,5 mm: erkannte Grenze. Größere Werte fügen vorhandenen Scanrand hinzu."));
        }
    }
    fn region_at(&self,v:&View,x:f32,y:f32)->Option<usize>{
        let img=v.image.as_ref()?;
        let trim=self.trim_for_dpi(v.dpi);
        v.regions.iter().rposition(|r|r.with_trim(trim,img.width(),img.height()).contains(x,y))
            .or_else(||v.regions.iter().rposition(|r|r.contains(x,y)))
    }
    fn normalize_date(&self)->Result<Option<chrono::NaiveDate>,String> {
        match export::parse_date(self.date.text().as_str()) {
            Ok(date)=>{
                let canonical=canonical_date(date);
                if self.date.text().as_str()!=canonical.as_str(){self.date.set_text(&canonical);}
                self.saved_date.replace(canonical);
                let was_invalid=self.date.has_css_class("error");
                self.date.remove_css_class("error");self.date.set_tooltip_text(Some(DATE_HELP));
                if was_invalid&&!self.busy.get(){self.status.set_text("Aufnahmedatum übernommen.");}
                Ok(date)
            },
            Err(e)=>{
                // Never replace the last valid value in settings.
                self.date.add_css_class("error");self.date.set_tooltip_text(Some(&e));
                self.status.set_text(&e);
                Err(e)
            }
        }
    }
    fn controls(&self) {
        let busy=self.busy.get();
        let pending=self.dust_series.borrow().is_some();
        let editable=!busy&&!pending;
        let (img,n,selected)={
            let view=self.view.borrow();
            (view.image.is_some(),view.regions.len(),view.selected.and_then(|i|view.regions.get(i).cloned()))
        };
        self.refresh.set_sensitive(editable);self.device.set_sensitive(editable);self.resolution.set_sensitive(editable&&self.scan_dpi().is_some());
        self.scan_area.set_sensitive(editable&&self.scan_dpi().is_some()&&self.scan_geometry.get().is_some());
        self.scan.set_sensitive(!busy&&self.device.active_id().is_some()&&self.scan_dpi().is_some()&&self.geometry_ready.get());self.open.set_sensitive(editable);
        self.scan_mode.set_sensitive(editable);self.cancel_button.set_sensitive(busy||pending);
        let step=self.dust_series.borrow().as_ref().map(|series|if series.second.is_some(){"Scan 3/3"}else{"Scan 2/3"});
        self.scan.set_label(step.unwrap_or(if self.scan_mode.active_id().as_deref()==Some("triple"){"Scan 1/3"}else{"Scannen"}));
        self.detect.set_sensitive(editable&&img);self.whole.set_sensitive(editable&&img);self.clear.set_sensitive(editable&&n>0);
        self.delete.set_sensitive(editable&&selected.is_some());self.rotate_left.set_sensitive(editable&&selected.is_some());
        self.rotate_right.set_sensitive(editable&&selected.is_some());self.angle.set_sensitive(editable&&selected.is_some());
        self.compare.set_visible(self.comparison.borrow().is_some());
        self.compare.set_sensitive(editable);
        self.compare_detail.set_visible(self.comparison.borrow().as_ref().is_some_and(|c|!c.details.is_empty()));
        self.compare_detail.set_sensitive(editable);
        self.folder.set_sensitive(!busy);self.browse.set_sensitive(!busy);self.format.set_sensitive(!busy);
        self.prefix.set_sensitive(!busy);self.quality_row.set_visible(self.format()=="jpg");
        self.quality.set_sensitive(!busy&&self.format()=="jpg");
        self.refresh_storage_resolution();
        self.refresh_trim_unit();self.trim.set_sensitive(!busy);
        self.storage_resolution.set_sensitive(!busy&&self.storage_limit.get().is_some());
        self.date.set_sensitive(!busy);self.export_button.set_sensitive(editable&&n>0);
        self.count.set_text(&format!("{n} Fotobereich{}", if n==1{""}else{"e"}));
        self.changing_angle.set(true);
        self.angle.set_value(selected.as_ref().map(|r|r.angle.to_degrees() as f64).unwrap_or(0.));
        self.changing_angle.set(false);
        self.canvas.queue_draw();
    }
    fn begin(&self,text:&str) {
        self.cancel.store(false,Ordering::Release);self.busy.set(true);
        self.status.set_text(text);self.progress.set_fraction(0.0);self.progress.set_text(Some(text));self.controls();
    }
    fn end(&self,text:&str,success:bool) {
        self.scanning.set(false);
        self.live_surface.borrow_mut().take();
        if let Ok(mut frame)=self.live_frame.lock(){frame.take();}
        self.busy.set(false);self.progress.set_fraction(if success{1.}else{0.});
        self.progress.set_text(Some(if success{"Fertig"}else{"Nicht abgeschlossen"}));
        self.status.set_text(text);self.controls();
    }
    fn refresh(self:&Rc<Self>,refresh_properties:bool) {
        if self.busy.get(){return;}
        self.begin("Scanner werden gesucht …");
        let (tx,cancel)=(self.tx.clone(),self.cancel.clone());
        std::thread::spawn(move|| {
            let m=match scanner::devices(&cancel){Ok(d)=>Message::Devices(d,refresh_properties),Err(e)=>Message::Error(e)};
            let _=tx.send(m);
        });
    }
    fn clear_comparison(&self){
        self.comparison.borrow_mut().take();self.compare.set_active(false);
    }
    fn cancel_operation(&self){
        if self.busy.get(){
            self.cancel.store(true,Ordering::Release);self.status.set_text("Abbruch wird ausgeführt …");
        }else{
            let pending=self.dust_series.borrow_mut().take().is_some();
            if pending{self.end("Dreifachscan beendet. Der erste, unkorrigierte Scan bleibt verfügbar.",false);}
        }
    }
    fn wait_for_dust_scan(&self,step:usize){
        self.end(&format!("Scan {}/3 abgeschlossen. Jedes Foto um etwa 5–10 mm verschieben (alles innerhalb der Scanfläche). Dann Scan {}/3 starten.",step-1,step),true);
        self.progress.set_fraction((step-1) as f64/3.);
        self.progress.set_text(Some(&format!("{}/3 Scans",step-1)));
    }
    fn show_comparison_detail(&self){
        if let Some(dialog)=self.comparison_dialog(){dialog.window.present();}
    }
    fn comparison_dialog(&self)->Option<DetailDialog>{
        let (details,position)={
            let compare=self.comparison.borrow();
            let c=compare.as_ref()?;
            (c.details.clone(),c.position.clone())
        };
        let corrected=self.view.borrow().image.clone()?;
        let n=details.len();
        if n==0{return None;}
        let dialog=gtk::Window::builder().title("Staubentfernung – Korrekturdetails")
            .transient_for(&self.window).modal(true).resizable(false).build();
        let root=gtk::Box::new(gtk::Orientation::Vertical,12);margin(&root,12);
        let images=gtk::Box::new(gtk::Orientation::Horizontal,12);
        let state:Rc<RefCell<Option<DetailSurfaces>>>=Rc::new(RefCell::new(None));
        let mut areas=Vec::new();
        for (name,use_original) in [("Original",true),("Korrigiert",false)]{
            let col=gtk::Box::new(gtk::Orientation::Vertical,6);
            col.append(&label(name));
            let area=gtk::DrawingArea::new();
            area.set_content_width(160.min(corrected.width()) as i32*2);
            area.set_content_height(160.min(corrected.height()) as i32*2);
            let current=state.clone();
            area.set_draw_func(move|_,cr,_,_|{
                if let Some(detail)=current.borrow().as_ref(){
                    let surface=if use_original{&detail.before}else{&detail.after};
                    cr.scale(2.,2.);
                    let pattern=cairo::SurfacePattern::create(surface);
                    pattern.set_filter(cairo::Filter::Nearest);let _=cr.set_source(&pattern);let _=cr.paint();
                    cr.set_source_rgb(1.,0.82,0.16);cr.set_line_width(0.5);
                    let (x,y,w,h)=detail.mark;
                    cr.rectangle(x,y,w,h);let _=cr.stroke();
                }
            });
            col.append(&area);images.append(&col);areas.push(area);
        }
        root.append(&images);
        let navigation=gtk::Box::new(gtk::Orientation::Horizontal,8);
        let previous=button("← Zurück");
        let counter=label("");counter.set_xalign(0.5);counter.set_hexpand(true);
        let next=button("Weiter →");
        navigation.append(&previous);navigation.append(&counter);navigation.append(&next);
        root.append(&navigation);
        dialog.set_child(Some(&root));

        // Weak widget references avoid a signal-handler cycle that could
        // otherwise keep the entire corrected scan alive after closing.
        let (pw,nw,cw)=(previous.downgrade(),next.downgrade(),counter.downgrade());
        let aw:Vec<_>=areas.iter().map(|area|area.downgrade()).collect();
        let current=position.clone();
        let render=Rc::new(move|index:usize|{
            let index=index.min(n-1);
            current.set(index);
            let surfaces=details.patch(&corrected,index).and_then(|patch|{
                Some(DetailSurfaces{before:surface_from_rgb(&patch.before).ok()?,after:surface_from_rgb(&patch.after).ok()?,mark:patch.mark})
            });
            let success=surfaces.is_some();
            state.replace(surfaces);
            if let Some(p)=pw.upgrade(){p.set_sensitive(index>0);}
            if let Some(next)=nw.upgrade(){next.set_sensitive(index+1<n);}
            if let Some(c)=cw.upgrade(){
                c.set_text(&format!("{} von {}{}",index+1,n,if success{""}else{" – Detail nicht verfügbar"}));
            }
            for area in &aw{if let Some(area)=area.upgrade(){area.queue_draw();}}
        });
        let show=render.clone();let p=position.clone();
        previous.connect_clicked(move|_|{if p.get()>0{show(p.get()-1);}});
        let show=render.clone();let p=position.clone();
        next.connect_clicked(move|_|{if p.get()+1<n{show(p.get()+1);}});
        // Make cursor keys convenient when reviewing many corrections.
        let controller=gtk::EventControllerKey::new();
        let show=render.clone();let p=position.clone();
        controller.connect_key_pressed(move|_,key,_,_|{
            if key==gtk::gdk::Key::Left{if p.get()>0{show(p.get()-1);}glib::Propagation::Stop}
            else if key==gtk::gdk::Key::Right{if p.get()+1<n{show(p.get()+1);}glib::Propagation::Stop}
            else{glib::Propagation::Proceed}
        });
        dialog.add_controller(controller);
        render(position.get());
        Some(DetailDialog{window:dialog,#[cfg(test)]previous,#[cfg(test)]next,#[cfg(test)]counter})
    }
    fn scan(self:&Rc<Self>) {
        if self.busy.get(){return;}
        let Some(id)=self.device.active_id().map(|s|s.to_string())else{return;};
        let Some(device)=self.devices.borrow().iter().find(|d|d.id==id).cloned()else{return;};
        let Some(dpi)=self.scan_dpi()else{return;};
        if !self.geometry_ready.get(){return;}
        let geometry=self.scan_geometry.get();
        let area=self.selected_scan_area();
        let series=self.dust_series.borrow().clone();
        let triple=series.is_some()||self.scan_mode.active_id().as_deref()==Some("triple");
        if triple && geometry.is_some_and(|g|g.estimated_pixels(area,dpi)>dust::MAX_PIXELS){
            self.status.set_text("Dreifachscan: Scanfläche zu groß. Bitte Halbe Höhe oder eine niedrigere Scanauflösung wählen (bis 160 Mio. Pixel je Scan).");return;
        }
        let step=series.as_ref().map_or(1,|s|if s.second.is_some(){3}else{2});
        self.saved_device.replace(id.clone());self.save_settings();
        self.scanning.set(true);
        self.live_surface.borrow_mut().take();
        if let Ok(mut frame)=self.live_frame.lock(){frame.take();}
        self.begin(if triple{match step{1=>"Scan 1/3 läuft …",2=>"Scan 2/3 läuft …",_=>"Scan 3/3 läuft …"}}else{"Scan läuft …"});
        let (tx,cancel,live_frame)=(self.tx.clone(),self.cancel.clone(),self.live_frame.clone());
        std::thread::spawn(move|| {
            let digitized=chrono::Local::now().naive_local();
            let m=match scanner::scan(&id,dpi,area,geometry,&cancel,|p| {let _=tx.send(Message::Progress(p*0.9));},|frame|{
                // A single shared slot bounds memory even if GTK is busy.
                if let Ok(mut slot)=live_frame.lock(){*slot=Some(frame);}
            }) {
                Ok(img)=>{
                    let _=tx.send(Message::Status("Fotos werden erkannt …".into()));
                    let regions=photos::detect(&img);
                    if cancel.load(Ordering::Acquire) {Message::Error("Scanverarbeitung abgebrochen.".into())}
                    else if triple {
                        let frame=dust::Frame{image:Arc::new(img),regions};
                        if let Err(e)=dust::validate_frame(&frame){Message::Error(e)}
                        else if let Some(series)=series {
                            let _=tx.send(Message::Status("Fotos werden zugeordnet und ausgerichtet …".into()));
                            match dust::register(&series.reference,frame,dpi,series.second.as_ref(),&cancel,|p|{
                                let _=tx.send(Message::Progress(0.9+p*if step==3{0.04}else{0.1}));
                            }){
                                Err(e)=>Message::Error(e),
                                Ok(registered)=>if let Some(second)=series.second.as_ref(){
                                    let _=tx.send(Message::Status("Staubstellen werden verglichen und korrigiert …".into()));
                                    match dust::correct(&series.reference,second,&registered,dpi,&cancel,|p|{
                                        let _=tx.send(Message::Progress(0.94+p*0.06));
                                    }){
                                        Ok(outcome)=>Message::DustFinished(outcome),
                                        Err(e)=>Message::Error(e),
                                    }
                                }else{Message::DustSecond(registered)},
                            }
                        }else{Message::DustFirst(frame,dpi,scanner::ScanInfo{device,digitized})}
                    }
                    else{Message::Loaded(Arc::new(img),regions,Some(dpi),Some(scanner::ScanInfo{device,digitized}))}
                }
                Err(e)=>Message::Error(e),
            };
            let _=tx.send(m);
        });
    }
    fn load(self:&Rc<Self>,path:PathBuf) {
        if self.busy.get()||self.dust_series.borrow().is_some(){return;}
        self.begin("Bild wird geladen …");
        let (tx,cancel)=(self.tx.clone(),self.cancel.clone());
        std::thread::spawn(move|| {
            let m=match image::open(&path) {
                Ok(img)=>{
                    let img=img.into_rgb8();let regions=photos::detect(&img);
                    if cancel.load(Ordering::Acquire){Message::Error("Bildladen abgebrochen.".into())}
                    else{Message::Loaded(Arc::new(img),regions,None,None)}
                }
                Err(e)=>Message::Error(format!("Bild konnte nicht geöffnet werden: {e}")),
            };
            let _=tx.send(m);
        });
    }
    fn open_dialog(self:&Rc<Self>,folder:bool) {
        if self.busy.get(){return;}
        let dialog=gtk::FileChooserNative::new(
            Some(if folder{"Zielordner auswählen"}else{"Scanbild öffnen"}),
            Some(&self.window),if folder{gtk::FileChooserAction::SelectFolder}else{gtk::FileChooserAction::Open},
            Some("Auswählen"),Some("Abbrechen"));
        if folder && !self.folder.text().is_empty() {
            let _=dialog.set_current_folder(Some(&gtk::gio::File::for_path(self.folder.text().as_str())));
        }
        let ui=Rc::clone(self);
        dialog.connect_response(move |d,r|{
            if r==gtk::ResponseType::Accept {
                if let Some(p)=d.file().and_then(|f|f.path()) {
                    if folder {ui.folder.set_text(&p.to_string_lossy());ui.save_settings();}
                    else{ui.load(p);}
                }
            }
            d.destroy();
        });dialog.show();
    }
    fn redetect(self:&Rc<Self>) {
        if self.busy.get()||self.dust_series.borrow().is_some(){return;}
        let Some(img)=self.view.borrow().image.clone()else{return;};
        self.begin("Fotos werden erkannt …");
        let (tx,cancel)=(self.tx.clone(),self.cancel.clone());
        std::thread::spawn(move|| {
            let regs=photos::detect(&img);
            let m=if cancel.load(Ordering::Acquire){Message::Error("Erkennung abgebrochen.".into())}else{Message::Regions(regs)};
            let _=tx.send(m);
        });
    }
    fn export(self:&Rc<Self>) {
        if self.busy.get()||self.dust_series.borrow().is_some(){return;}
        let (img,regions,dpi,scan_info)={
            let v=self.view.borrow();(v.image.clone(),v.regions.clone(),v.dpi,v.scan_info.clone())
        };
        let Some(img)=img else{return;};
        self.trim.update();
        let format=self.format();
        let date=match self.normalize_date(){Ok(d)=>d,Err(_)=>return};
        let options=export::Options {folder:PathBuf::from(self.folder.text().trim()),prefix:self.prefix.text().trim().to_string(),
            format,quality:self.quality(),date,dpi,scan_info,output_dpi:self.output_dpi(),trim_px:self.trim_for_dpi(dpi)};
        if let Err(e)=export::validate(&options){self.status.set_text(&e);return;}
        self.save_settings();self.begin("Fotos werden gespeichert …");
        let (tx,cancel)=(self.tx.clone(),self.cancel.clone());let total=regions.len();
        std::thread::spawn(move|| {
            let res=export::export(&img,&regions,&options,&cancel,|i,p| {
                let _=tx.send(Message::Progress(i as f64/total as f64));
                let _=tx.send(Message::Status(format!("Gespeichert: {}",p.display())));
            });
            let m=match res {Ok(n)=>Message::Done(format!("{n} Foto(s) gespeichert: {}",options.folder.display())),Err(e)=>Message::Error(e)};
            let _=tx.send(m);
        });
    }
    fn receive(&self,m:Message) {
        match m {
            Message::Devices(devices,refresh_properties)=>{
                let mut warning=None;
                if refresh_properties{
                    self.scanner_cache.borrow_mut().invalidate(&devices);
                    warning=self.persist_scanner_cache();
                }
                self.device.remove_all();
                for d in &devices {self.device.append(Some(&d.id),&format!("{}  ({})",d.name(),d.id));}
                let selected=scanner::preferred_device(&devices,&self.saved_device.borrow()).map(|d|d.id.clone());
                if let Some(id)=selected{
                    self.device.set_active_id(Some(&id));
                    self.saved_device.replace(id);
                }
                self.devices.replace(devices.clone());
                if devices.is_empty(){
                    self.apply_scan_resolutions(&[]);
                    self.clear_scan_geometry();
                    self.end("Kein SANE-Scanner gefunden. USB-Anschluss und SANE prüfen.",false);
                }else{self.request_resolutions();}
                if let Some(e)=warning{self.status.set_text(&e);}
            },
            Message::Capabilities(id,result)=>{
                let Some(device)=self.selected_device().filter(|d|d.id==id)else{
                    self.end("Scanner-Auswahl wurde geändert. Bitte Scanner erneut suchen.",false);
                    return;
                };
                match result{
                    Ok(caps)=>{
                        self.scanner_cache.borrow_mut().insert(&device,caps);
                        let warning=self.persist_scanner_cache();
                        self.request_resolutions();
                        if let Some(e)=warning{self.status.set_text(&e);}
                    }
                    Err(e)=>{
                        self.apply_scan_resolutions(&[]);
                        self.clear_scan_geometry();
                        self.end(&e,false);
                    }
                }
            },
            Message::Geometry(id,dpi,result)=>{
                let Some(device)=self.selected_device().filter(|d|d.id==id&&self.scan_dpi()==Some(dpi))else{
                    self.end("Scanner-Auswahl wurde geändert. Bitte Scanner erneut suchen.",false);
                    return;
                };
                match result{
                    Ok(geometry)=>{
                        self.scanner_cache.borrow_mut().set_geometry(&device,dpi,geometry);
                        let warning=self.persist_scanner_cache();
                        self.apply_scan_geometry(geometry);
                        self.show_scanner_properties(&device);
                        if let Some(e)=warning{self.status.set_text(&e);}
                    }
                    Err(e)=>{self.clear_scan_geometry();self.end(&e,false);}
                }
            },
            Message::Loaded(img,regions,dpi,scan_info)=>{
                match preview_surface(&img) {
                    Ok(surface)=>{
                        self.clear_comparison();
                        let n=regions.len();let (w,h)=img.dimensions();
                        *self.view.borrow_mut()=View {image:Some(img),preview:Some(surface),regions,selected:if n>0{Some(0)}else{None},dpi,scan_info,drag:None};
                        self.end(&format!("{w} × {h} Pixel – {n} Fotos erkannt. Zuschnitt kontrollieren."),true);
                    }
                    Err(e)=>self.end(&e,false),
                }
            }
            Message::DustFirst(frame,dpi,info)=>{
                match preview_surface(&frame.image){
                    Err(e)=>self.end(&e,false),
                    Ok(surface)=>{
                        self.clear_comparison();
                        let selected=if frame.regions.is_empty(){None}else{Some(0)};
                        *self.view.borrow_mut()=View{image:Some(frame.image.clone()),preview:Some(surface),regions:frame.regions.clone(),selected,dpi:Some(dpi),scan_info:Some(info.clone()),drag:None};
                        self.dust_series.replace(Some(DustSeries{reference:frame,second:None,dpi,info}));
                        self.wait_for_dust_scan(2);
                    }
                }
            },
            Message::DustSecond(frame)=>{
                if let Some(series)=self.dust_series.borrow_mut().as_mut(){series.second=Some(frame);}
                self.wait_for_dust_scan(3);
            },
            Message::DustFinished(outcome)=>{
                // Keep the first scan until the corrected preview is ready.
                match preview_surface(&outcome.image){
                    Err(e)=>self.end(&e,false),
                    Ok(surface)=>{
                        let series=self.dust_series.borrow_mut().take();
                        if let Some(series)=series{
                            let original=self.view.borrow_mut().preview.take();
                            self.comparison.replace(original.map(|original|Comparison{original,details:Rc::new(outcome.details),position:Rc::new(Cell::new(0))}));
                            self.compare.set_active(false);
                            let n=series.reference.regions.len();
                            *self.view.borrow_mut()=View{image:Some(Arc::new(outcome.image)),preview:Some(surface),regions:series.reference.regions,selected:if n>0{Some(0)}else{None},dpi:Some(series.dpi),scan_info:Some(series.info),drag:None};
                            self.end(&format!("Dreifachscan fertig: {} Korrekturstellen, {} Pixel ersetzt. Vorher/Nachher prüfen.",outcome.spots,outcome.pixels),true);
                        }else{self.end("Dreifachscan: Referenz fehlt.",false);}
                    }
                }
            },
            Message::Regions(regions)=>{
                let n=regions.len();
                {let mut v=self.view.borrow_mut();v.regions=regions;v.selected=if n>0{Some(0)}else{None};}
                self.end(&format!("{n} Fotos erkannt. Zuschnitt kontrollieren."),true);
            }
            Message::Status(s)=>self.status.set_text(&s),
            Message::Progress(p)=>{self.progress.set_fraction(p.clamp(0.,1.));self.progress.set_text(Some(&format!("{:.0} %",p*100.)));},
            Message::Done(s)=>self.end(&s,true),
            Message::Error(s)=>self.end(&s,false),
        }
    }
    fn selected_action(&self,action:impl FnOnce(&mut Region)) {
        if self.busy.get()||self.dust_series.borrow().is_some(){return;}
        {let mut v=self.view.borrow_mut();if let Some(i)=v.selected {if let Some(r)=v.regions.get_mut(i){action(r);}}}
        self.controls();
    }
    fn update_live_preview(&self){
        if !self.scanning.get(){return;}
        let frame=self.live_frame.lock().ok().and_then(|mut slot|slot.take());
        if let Some(frame)=frame{
            if let Ok(surface)=surface_from_rgb(&frame){
                self.live_surface.replace(Some(surface));
                self.canvas.queue_draw();
            }
        }
    }
    fn draw(&self,cr:&cairo::Context,w:i32,h:i32) {
        cr.set_source_rgb(0.15,0.17,0.19);let _=cr.paint();
        if self.scanning.get(){
            if let Some(surface)=self.live_surface.borrow().as_ref(){
                let (iw,ih)=(surface.width() as f64,surface.height() as f64);
                let scale=((w.max(1) as f64-16.).max(1.)/iw).min((h.max(1) as f64-16.).max(1.)/ih);
                let _=cr.save();
                cr.translate((w as f64-iw*scale)/2.,(h as f64-ih*scale)/2.);
                cr.scale(scale,scale);
                let _=cr.set_source_surface(surface,0.,0.);let _=cr.paint();
                let _=cr.restore();
            }else{
                cr.set_source_rgb(0.83,0.84,0.85);cr.set_font_size(17.);
                let msg="Scan läuft – warte auf Bilddaten …";
                if let Ok(e)=cr.text_extents(msg){cr.move_to(((w as f64-e.width())/2.).max(8.),h as f64/2.);let _=cr.show_text(msg);}
            }
            return;
        }
        let v=self.view.borrow();
        let compare=self.comparison.borrow();
        let surface=if self.compare.is_active(){compare.as_ref().map(|c|&c.original).or(v.preview.as_ref())}else{v.preview.as_ref()};
        if let (Some((s,ox,oy)),Some(surface),Some(img))=(v.fit(w,h),surface,v.image.as_ref()) {
            let _=cr.save();cr.translate(ox,oy);cr.scale(s,s);
            let _=cr.save();
            cr.scale(img.width() as f64/surface.width() as f64,img.height() as f64/surface.height() as f64);
            let _=cr.set_source_surface(surface,0.,0.);let _=cr.paint();let _=cr.restore();
            let trim=self.trim_for_dpi(v.dpi);
            for (i,r) in v.regions.iter().enumerate() {
                let corners=r.with_trim(trim,img.width(),img.height()).corners();let selected=v.selected==Some(i);
                let (red,green,blue)=if selected{(1.,0.82,0.16)}else{(0.17,0.85,0.42)};
                cr.set_line_width(if selected{3./s}else{2./s});
                cr.set_source_rgb(red,green,blue);
                cr.move_to(corners[0].0 as f64,corners[0].1 as f64);
                for &(x,y) in &corners[1..]{cr.line_to(x as f64,y as f64);}
                cr.close_path();let _=cr.stroke();
                let (x,y)=corners[0];cr.rectangle(x as f64,y as f64,55./s,23./s);
                cr.set_source_rgb(red,green,blue);let _=cr.fill();
                cr.set_source_rgb(0.08,0.10,0.09);cr.set_font_size(13./s);
                cr.move_to(x as f64+5./s,y as f64+16./s);
                let _=cr.show_text(&if r.turns==0{format!("{}",i+1)}else{format!("{}  {}°",i+1,r.turns as u16*90)});
            }
            if let Some((x1,y1,x2,y2))=v.drag {
                cr.set_source_rgb(1.,0.82,0.16);cr.set_line_width(2./s);
                cr.rectangle(x1.min(x2) as f64,y1.min(y2) as f64,(x1-x2).abs() as f64,(y1-y2).abs() as f64);let _=cr.stroke();
            }
            let _=cr.restore();
        }else{
            cr.set_source_rgb(0.83,0.84,0.85);cr.set_font_size(17.);
            let msg="Scanner auswählen und scannen oder ein Scanbild öffnen";
            if let Ok(e)=cr.text_extents(msg){cr.move_to(((w as f64-e.width())/2.).max(8.),h as f64/2.);let _=cr.show_text(msg);}
        }
    }
    fn connect(self:&Rc<Self>,rx:mpsc::Receiver<Message>) {
        macro_rules! click{($field:ident,$action:expr)=>{{let u=Rc::clone(self);self.$field.connect_clicked(move |_|($action)(&u));}}}
        click!(refresh,|u:&Rc<Ui>|u.refresh(true));
        click!(scan,|u:&Rc<Ui>|u.scan());
        click!(open,|u:&Rc<Ui>|u.open_dialog(false));
        click!(browse,|u:&Rc<Ui>|u.open_dialog(true));
        click!(detect,|u:&Rc<Ui>|u.redetect());
        click!(export_button,|u:&Rc<Ui>|u.export());
        click!(cancel_button,|u:&Rc<Ui>|u.cancel_operation());
        click!(compare_detail,|u:&Rc<Ui>|u.show_comparison_detail());
        let u=self.clone();self.compare.connect_toggled(move|button|{
            button.set_label(if button.is_active(){"Korrigiert anzeigen"}else{"Original anzeigen"});
            u.canvas.queue_draw();
        });
        let u=self.clone();self.scan_mode.connect_changed(move|_|u.controls());
        click!(whole,|u:&Rc<Ui>|{
            {let mut v=u.view.borrow_mut();if let Some(img)=v.image.as_ref(){let (w,h)=img.dimensions();
                v.regions=vec![Region::from_rect(0.,0.,w as f32,h as f32)];v.selected=Some(0);}}
            u.controls();
        });
        click!(delete,|u:&Rc<Ui>|{
            {let mut v=u.view.borrow_mut();if let Some(i)=v.selected.take(){if i<v.regions.len(){v.regions.remove(i);}}
                if !v.regions.is_empty(){v.selected=Some(0);}}
            u.controls();
        });
        click!(clear,|u:&Rc<Ui>|{{let mut v=u.view.borrow_mut();v.regions.clear();v.selected=None;}u.controls();});
        click!(rotate_left,|u:&Rc<Ui>|u.selected_action(|r|r.turns=(r.turns+3)%4));
        click!(rotate_right,|u:&Rc<Ui>|u.selected_action(|r|r.turns=(r.turns+1)%4));
        let u=self.clone();self.angle.connect_value_changed(move|a|{
            if !u.changing_angle.get(){u.selected_action(|r|r.angle=(a.value() as f32).to_radians());}
        });
        let u=self.clone();self.trim.connect_value_changed(move|_|u.canvas.queue_draw());
        let u=self.clone();self.format.connect_changed(move|_|u.controls());
        let u=self.clone();self.resolution.connect_changed(move|_|{
            if !u.changing_scan_resolution.get(){
                if let Some(dpi)=u.scan_dpi(){u.preferred_scan_dpi.set(dpi);}
                u.request_geometry();
            }
        });
        let u=self.clone();self.scan_area.connect_changed(move|_|{
            if !u.changing_scan_area.get(){
                u.preferred_scan_area.set(u.selected_scan_area());
                u.update_scan_area_tooltip();
            }
        });
        let u=self.clone();self.storage_resolution.connect_changed(move|_|{
            if !u.changing_storage_resolution.get(){
                if let Some(dpi)=u.output_dpi(){u.preferred_output_dpi.set(dpi);}
            }
        });
        let u=self.clone();self.date.connect_activate(move|_|{
            if u.normalize_date().is_ok(){u.save_settings();}
        });
        let focus=gtk::EventControllerFocus::new();
        let u=self.clone();focus.connect_leave(move|_|{
            if !u.busy.get() && u.normalize_date().is_ok(){u.save_settings();}
        });
        self.date.add_controller(focus);
        let u=self.clone();self.device.connect_changed(move|_|{if !u.busy.get(){u.request_resolutions();}});
        let u=self.clone();self.canvas.set_draw_func(move|_,cr,w,h|u.draw(cr,w,h));
        let gesture=gtk::GestureDrag::new();gesture.set_button(1);
        let u=self.clone();gesture.connect_drag_begin(move|_,x,y|{
            if !u.busy.get()&&u.dust_series.borrow().is_none(){let mut v=u.view.borrow_mut();
                if let Some((x,y))=v.to_image(u.canvas.width(),u.canvas.height(),x,y,false){v.drag=Some((x,y,x,y));}}
        });
        let u=self.clone();gesture.connect_drag_update(move|g,dx,dy|{
            if let Some((x,y))=g.start_point(){
                let mut v=u.view.borrow_mut();
                if let (Some((x1,y1,_,_)),Some((x2,y2)))=(v.drag,v.to_image(u.canvas.width(),u.canvas.height(),x+dx,y+dy,true)){
                    v.drag=Some((x1,y1,x2,y2));
                }
            }
            u.canvas.queue_draw();
        });
        let u=self.clone();gesture.connect_drag_end(move|g,dx,dy|{
            if let Some((x,y))=g.start_point(){
                let mut v=u.view.borrow_mut();
                if let (Some((x1,y1,_,_)),Some((x2,y2)))=(v.drag.take(),v.to_image(u.canvas.width(),u.canvas.height(),x+dx,y+dy,true)){
                    if dx.abs()>5. && dy.abs()>5. {
                        v.regions.push(Region::from_rect(x1,y1,x2,y2));v.selected=Some(v.regions.len()-1);
                    }else{v.selected=u.region_at(&v,x2,y2);}
                }
            }
            u.controls();
        });
        self.canvas.add_controller(gesture);
        // GestureDrag may not recognise a stationary click; use a separate click controller.
        let click=gtk::GestureClick::new();click.set_button(1);
        let u=self.clone();click.connect_released(move|_,_,x,y|{
            if u.busy.get()||u.dust_series.borrow().is_some(){return;}
            {let mut v=u.view.borrow_mut();if let Some((x,y))=v.to_image(u.canvas.width(),u.canvas.height(),x,y,false){v.selected=u.region_at(&v,x,y);}}
            u.controls();
        });
        self.canvas.add_controller(click);
        let u=self.clone();self.window.connect_close_request(move|_|{
            if u.busy.get(){u.status.set_text("Bitte zuerst den laufenden Vorgang abbrechen oder abschließen.");glib::Propagation::Stop}
            else{u.trim.update();let _=u.normalize_date();u.save_settings();glib::Propagation::Proceed}
        });
        let u=self.clone();glib::timeout_add_local(Duration::from_millis(100),move|| {
            while let Ok(m)=rx.try_recv(){u.receive(m);}
            u.update_live_preview();
            if !u.window.is_visible(){return glib::ControlFlow::Break;}
            if u.busy.get() && u.progress.fraction()==0. {u.progress.pulse();}
            glib::ControlFlow::Continue
        });
        self.controls();
    }
}

fn main() {
    let app=gtk::Application::builder().application_id("io.github.User14558.FotoScan").build();
    app.connect_activate(|app|{
        if let Some(window)=app.active_window(){window.present();return;}
        let (ui,rx)=Ui::new(app);ui.connect(rx);ui.window.present();ui.refresh(false);
    });
    app.run();
}

#[cfg(test)]
mod ui_tests {
    use super::*;
    #[test]
    #[ignore="requires a graphical display (CI runs this test under Xvfb)"]
    fn gui_controls_date_and_resolution() {
        gtk::init().unwrap();
        let app=gtk::Application::builder().application_id("io.github.User14558.FotoScan.Test")
            .flags(gtk::gio::ApplicationFlags::NON_UNIQUE).build();
        app.register(None::<&gtk::gio::Cancellable>).unwrap();
        let cfg=Settings{dpi:1200,output_dpi:600,scan_area:"unknown".into(),date:"06.05.2001".into(),..Settings::default()};
        let (ui,_rx)=Ui::with_settings(&app,cfg,ScannerCache::default());
        ui.controls();
        assert_eq!(ui.scan_dpi(),None);
        assert!(!ui.scan.is_sensitive());
        assert!(!ui.scan_area.is_sensitive());
        assert_eq!(ui.selected_scan_area(),scanner::ScanArea::Full);
        assert_eq!(ui.settings().scan_area,"full");
        ui.apply_scan_resolutions(&[150,300]);
        ui.controls();
        assert_eq!(ui.scan_dpi(),Some(300));
        assert_eq!(ui.output_dpi(),Some(300));
        assert_eq!(ui.settings().dpi,1200);
        let geometry=scanner::parse_geometry(" -l 0..216mm [0]\n -t 0..297mm [0]\n -x 0..216mm [216]\n -y 0..297mm [297]").unwrap();
        ui.apply_scan_geometry(Some(geometry));ui.controls();
        assert!(ui.scan_area.is_sensitive());
        assert_eq!(ui.selected_scan_area(),scanner::ScanArea::Full);
        assert!(ui.scan_area.set_active_id(Some("half")));
        assert_eq!(ui.scan_area.active_text().unwrap().as_str(),"Halbe Höhe");
        assert_eq!(ui.selected_scan_area(),scanner::ScanArea::Half);
        // The real changed handler saves this preference. The test drives
        // the widgets directly without connecting signals or writing config.
        ui.preferred_scan_area.set(ui.selected_scan_area());
        ui.apply_scan_geometry(None);ui.controls();
        assert!(!ui.scan_area.is_sensitive());
        assert_eq!(ui.selected_scan_area(),scanner::ScanArea::Full);
        assert_eq!(ui.settings().scan_area,"half");
        ui.apply_scan_geometry(Some(geometry));ui.controls();
        assert_eq!(ui.selected_scan_area(),scanner::ScanArea::Half);
        assert_eq!(ui.scan_area.active_text().unwrap().as_str(),"Halbe Höhe");
        assert!(!ui.scan_area.set_active_id(Some("quarter")));
        ui.apply_scan_resolutions(&[150,300,600,1200,2400,4800]);
        ui.controls();
        assert_eq!(ui.scan_dpi(),Some(1200));
        assert_eq!(ui.output_dpi(),Some(600));
        assert!(ui.resolution.set_active_id(Some("4800")));
        ui.controls();
        assert_eq!(ui.scan_dpi(),Some(4800));
        assert!(ui.storage_resolution.set_active_id(Some("4800")));
        ui.resolution.set_active_id(Some("1200"));
        ui.controls();
        assert_eq!(ui.date.text().as_str(),"06.05.2001");
        ui.date.set_text("3.4.85");
        assert!(ui.normalize_date().is_ok());
        assert_eq!(ui.date.text().as_str(),"03.04.1985");
        ui.date.set_text("31.2.2000");
        assert!(ui.normalize_date().is_err());
        assert_eq!(ui.settings().date,"03.04.1985");
        ui.date.set_text("01.01.9999");
        assert!(ui.normalize_date().is_err());
        assert_eq!(ui.settings().date,"03.04.1985");
        ui.date.set_text("");
        assert_eq!(ui.normalize_date().unwrap(),None);
        assert!(ui.settings().date.is_empty());
        ui.preferred_output_dpi.set(1200);
        ui.resolution.set_active_id(Some("300"));
        ui.controls();
        assert_eq!(ui.output_dpi(),Some(300));
        // A subsequent change to the next scan cannot alter the current scan's DPI.
        {
            let mut view=ui.view.borrow_mut();
            view.image=Some(Arc::new(RgbImage::new(32,32)));
            view.dpi=Some(600);
        }
        ui.resolution.set_active_id(Some("1200"));ui.controls();
        assert_eq!(ui.output_dpi(),Some(600));
        assert_eq!(ui.trim_label.text().as_str(),"Zusätzlicher Rand (mm)");
        assert_eq!(ui.trim.value(),0.);
        assert!((ui.trim_for_dpi(Some(600))-0.5*600./25.4).abs()<0.0001);
        assert_eq!(ui.trim.adjustment().lower(),0.);
        assert_eq!(ui.trim.adjustment().upper(),5.);
        assert_eq!(ui.trim.digits(),1);
        assert!((ui.trim.adjustment().step_increment()-0.1).abs()<0.0001);
        let angle_buttons=spin_buttons(&ui.angle);
        assert_eq!(angle_buttons.len(),2);
        ui.angle.set_sensitive(true);
        ui.angle.set_value(-90.);
        for (button,plus) in &angle_buttons{assert_eq!(button.is_sensitive(),*plus);}
        ui.angle.set_value(90.);
        for (button,plus) in &angle_buttons{assert_eq!(button.is_sensitive(),!*plus);}
        ui.angle.set_value(0.);
        for (button,_) in &angle_buttons{assert!(button.is_sensitive());}
        ui.angle.set_sensitive(false);
        let buttons=spin_buttons(&ui.trim);
        assert_eq!(buttons.len(),2);
        for (button,plus) in &buttons{
            assert!(button.child().unwrap().is::<gtk::DrawingArea>());
            assert_eq!(button.is_sensitive(),*plus);
        }
        ui.trim.set_value(5.);
        for (button,plus) in &buttons{assert_eq!(button.is_sensitive(),!*plus);}
        ui.trim.set_value(0.4);
        for (button,_) in &buttons{assert!(button.is_sensitive());}
        assert!((ui.trim_for_dpi(Some(600))-0.1*600./25.4).abs()<0.0001);
        // Neither the selected nor the unselected outline may tint the photo.
        {
            let mut view=ui.view.borrow_mut();
            view.preview=Some(preview_surface(view.image.as_ref().unwrap()).unwrap());
            view.regions=vec![Region::from_rect(2.,2.,30.,30.)];
        }
        for selected in [None,Some(0)] {
            ui.view.borrow_mut().selected=selected;
            let mut target=cairo::ImageSurface::create(cairo::Format::Rgb24,200,200).unwrap();
            let cr=cairo::Context::new(&target).unwrap();
            ui.draw(&cr,200,200);
            drop(cr);
            let offset=100*target.stride() as usize+100*4;
            let data=target.data().unwrap();
            assert_eq!(u32::from_ne_bytes(data[offset..offset+4].try_into().unwrap()) & 0x00ffffff,0);
        }
        {
            let mut view=ui.view.borrow_mut();
            view.preview=None;view.regions.clear();view.selected=None;
        }
        ui.view.borrow_mut().dpi=None;ui.controls();
        assert_eq!(ui.trim_label.text().as_str(),"Zusätzlicher Rand (px)");
        assert_eq!(ui.trim.value(),0.);
        assert_eq!(ui.trim.digits(),0);
        assert_eq!(ui.trim.adjustment().step_increment(),1.);
        ui.trim.set_value(-4.);
        assert_eq!(ui.trim_for_dpi(None),0.);
        ui.trim.set_value(4.);
        assert_eq!(ui.trim_for_dpi(None),-4.);
        ui.view.borrow_mut().dpi=Some(600);ui.controls();
        assert!((ui.trim.value()-0.4).abs()<0.0001);
        ui.view.borrow_mut().dpi=None;ui.controls();
        assert_eq!(ui.trim.value(),4.);
        assert_eq!(ui.output_dpi(),None);
        assert!(!ui.storage_resolution.is_sensitive());
        ui.format.set_active_id(Some("png"));ui.controls();
        assert!(!ui.quality_row.is_visible());
        // The footer is a sibling of the scroll area, so it remains accessible.
        let footer_parent=ui.export_button.parent().unwrap();
        assert!(footer_parent.downcast::<gtk::Box>().is_ok());
        // A recognized scanner with a valid cache must be immediately usable.
        // Its identifier is deliberately fictional: probing it would fail.
        let device=scanner::Device{id:"fake:cached-scanner".into(),make:"Example".into(),model:"Cached".into()};
        ui.scanner_cache.borrow_mut().insert(&device,scanner::Capabilities{
            resolutions:vec![150,300,600,4800],geometry:Some(geometry),geometry_dpi:Some(300)
        });
        ui.receive(Message::Devices(vec![device],false));
        assert!(!ui.busy.get());
        assert_eq!(ui.scan_dpi(),Some(600));
        assert!(ui.scan.is_sensitive());
        assert!(ui.scan_area.is_sensitive());
        assert!(ui.resolution.set_active_id(Some("4800")));
        ui.request_geometry();
        assert!(!ui.busy.get());
        assert!(ui.geometry_ready.get());
        // The live frame is independent of the previous image and is
        // discarded on completion or cancellation.
        ui.scanning.set(true);
        ui.begin("Scan läuft …");
        *ui.live_frame.lock().unwrap()=Some(RgbImage::from_pixel(16,12,image::Rgb([120,130,140])));
        ui.update_live_preview();
        assert_eq!(ui.live_surface.borrow().as_ref().unwrap().width(),16);
        assert!(ui.view.borrow().image.is_some());
        ui.end("Scan abgebrochen.",false);
        assert!(!ui.scanning.get());
        assert!(ui.live_surface.borrow().is_none());
        assert!(ui.view.borrow().image.is_some());
        // Simulate the three-scan state without hardware. The first
        // image survives cancellation and a completed correction is
        // exportable even when its original preview is visible.
        assert_eq!(ui.scan_mode.active_id().as_deref(),Some("single"));
        ui.scan_mode.set_active_id(Some("triple"));ui.controls();
        assert_eq!(ui.scan.label().as_deref(),Some("Scan 1/3"));
        let first=dust::Frame{image:Arc::new(RgbImage::from_pixel(32,32,image::Rgb([80,90,100]))),regions:vec![Region::from_rect(2.,2.,30.,30.)]};
        let info=scanner::ScanInfo{device:ui.selected_device().unwrap(),digitized:chrono::Local::now().naive_local()};
        ui.receive(Message::DustFirst(first.clone(),600,info.clone()));
        assert_eq!(ui.scan.label().as_deref(),Some("Scan 2/3"));
        assert!(!ui.export_button.is_sensitive());assert!(!ui.scan_mode.is_sensitive());assert!(ui.cancel_button.is_sensitive());
        ui.cancel_operation();
        assert!(ui.dust_series.borrow().is_none());assert!(ui.export_button.is_sensitive());
        ui.receive(Message::DustFirst(first.clone(),600,info));
        let mut corrected=(*first.image).clone();
        corrected.put_pixel(16,16,image::Rgb([11,22,33]));
        corrected.put_pixel(23,24,image::Rgb([44,55,66]));
        let details=dust::Details::new(vec![
            dust::Spot{left:16,top:16,right:16,bottom:16},
            dust::Spot{left:23,top:24,right:23,bottom:24},
        ],vec![(16*32+16,[80,90,100]),(24*32+23,[80,90,100])]);
        ui.receive(Message::DustFinished(dust::Outcome{image:corrected,pixels:2,spots:2,details}));
        assert!(ui.dust_series.borrow().is_none());assert!(ui.export_button.is_sensitive());
        // The Xvfb test does not present this window. Check the widget's
        // own visibility property rather than effective ancestor visibility.
        assert_eq!(ui.comparison.borrow().as_ref().unwrap().details.len(),2);
        assert!(ui.compare.property::<bool>("visible"));
        assert!(ui.compare_detail.property::<bool>("visible"));
        let detail=ui.comparison_dialog().unwrap();
        assert_eq!(detail.counter.text().as_str(),"1 von 2");
        assert!(!detail.previous.is_sensitive());assert!(detail.next.is_sensitive());
        detail.next.emit_by_name::<()>("clicked",&[]);
        assert_eq!(detail.counter.text().as_str(),"2 von 2");
        assert!(detail.previous.is_sensitive());assert!(!detail.next.is_sensitive());
        detail.previous.emit_by_name::<()>("clicked",&[]);
        assert_eq!(detail.counter.text().as_str(),"1 von 2");
        detail.next.emit_by_name::<()>("clicked",&[]);
        detail.window.close();
        // Reopening retains the last position, until a new scan arrives.
        let reopened=ui.comparison_dialog().unwrap();
        assert_eq!(reopened.counter.text().as_str(),"2 von 2");
        reopened.window.close();
        ui.compare.set_active(true);
        assert_eq!(ui.view.borrow().image.as_ref().unwrap().get_pixel(16,16).0,[11,22,33]);
        ui.window.close();
    }
}
