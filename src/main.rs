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

const APP_ID:&str="io.github.User14558.FotoScan";
const ICON_RESOURCE_PATH:&str="/io/github/User14558/FotoScan/icons";

/// Register the embedded vector icon before creating any application window.
/// This also works when only the executable is copied or started from a
/// different working directory.
fn register_app_icon(){
    static REGISTER:std::sync::Once=std::sync::Once::new();
    REGISTER.call_once(||{
        let bytes=glib::Bytes::from_static(include_bytes!(concat!(env!("OUT_DIR"),"/fotoscan.gresource")));
        let resource=gtk::gio::Resource::from_data(&bytes).expect("FotoScan icon resource");
        gtk::gio::resources_register(&resource);
        if let Some(display)=gtk::gdk::Display::default(){
            gtk::IconTheme::for_display(&display).add_resource_path(ICON_RESOURCE_PATH);
        }
        gtk::Window::set_default_icon_name(APP_ID);
    });
}

enum Message {
    Devices(Vec<scanner::Device>,bool),
    Capabilities(String,Result<scanner::Capabilities,String>),
    Geometry(String,u32,Result<Option<scanner::Geometry>,String>),
    Loaded(Arc<RgbImage>, Vec<Region>, Option<u32>, Option<scanner::ScanInfo>),
    DustFirst(dust::Frame,u32,scanner::ScanInfo),
    DustSecond(dust::Registered),
    DustFinished(dust::Outcome,[RgbImage;2],[Option<dust::InspectionSource>;2]),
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
    second:cairo::ImageSurface,
    third:cairo::ImageSurface,
    inspection:[Option<dust::InspectionSource>;2],
    details:dust::Details,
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
    #[cfg(test)]
    toggle:gtk::Button,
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
    dpi: Option<u32>,
    scan_info: Option<scanner::ScanInfo>,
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

// Viewport centre in output-oriented original pixels; zoom is relative
// to the fitted image. Saving never uses any of this viewing geometry.
#[derive(Clone,Copy,Debug,PartialEq)]
struct PhotoViewport{zoom:f64,x:f64,y:f64}
impl Default for PhotoViewport{
    fn default()->Self{Self{zoom:1.,x:0.,y:0.}}
}
#[derive(Clone,Copy)]
struct PhotoGeometry{w:f64,h:f64,ow:f64,oh:f64,fit:f64}
impl PhotoGeometry{
    fn new(w:i32,h:i32,r:&Region)->Self{
        let (rw,rh)=(r.width.max(1.) as f64,r.height.max(1.) as f64);
        let (ow,oh)=if r.turns%2==0{(rw,rh)}else{(rh,rw)};
        let (w,h)=(w.max(1) as f64,h.max(1) as f64);
        let fit=((w-16.).max(1.)/ow).min((h-16.).max(1.)/oh);
        Self{w,h,ow,oh,fit}
    }
    fn min_zoom(self)->f64{(1./self.fit).min(1.)}
    fn max_zoom(self)->f64{(8./self.fit).max(1.)}
}
// Allow a small, constant screen-space strip of the viewer background
// beyond each photo edge, without changing the saved crop.
const PAN_EDGE_MARGIN:f64=16.;
impl PhotoViewport{
    fn pan_limits(self,g:PhotoGeometry)->(f64,f64){
        if self.zoom<=1.000001{return (0.,0.);}
        let scale=self.zoom*g.fit;
        let limit=|extent:f64,viewport:f64|{
            let margin=PAN_EDGE_MARGIN.min(viewport*0.25);
            ((extent*scale-viewport)*0.5+margin).max(0.)/scale
        };
        (limit(g.ow,g.w),limit(g.oh,g.h))
    }
    fn clamp(mut self,g:PhotoGeometry)->Self{
        self.zoom=self.zoom.clamp(g.min_zoom(),g.max_zoom());
        let (mx,my)=self.pan_limits(g);
        self.x=self.x.clamp(-mx,mx);self.y=self.y.clamp(-my,my);
        self
    }
    fn zoom_to(self,g:PhotoGeometry,zoom:f64,point:(f64,f64))->Self{
        let old=self.clamp(g);
        let target=zoom.clamp(g.min_zoom(),g.max_zoom());
        let change=1./(old.zoom*g.fit)-1./(target*g.fit);
        Self{zoom:target,x:old.x+(point.0-g.w/2.)*change,y:old.y+(point.1-g.h/2.)*change}.clamp(g)
    }
    fn dragged(self,g:PhotoGeometry,dx:f64,dy:f64)->Self{
        let old=self.clamp(g);let scale=old.zoom*g.fit;
        Self{x:old.x-dx/scale,y:old.y-dy/scale,..old}.clamp(g)
    }
}
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
struct SourceRect{x:u32,y:u32,w:u32,h:u32}
impl SourceRect{
    fn full(source:(u32,u32))->Self{Self{x:0,y:0,w:source.0,h:source.1}}
    fn area(self)->u64{self.w as u64*self.h as u64}
    fn contains(self,b:Self)->bool{self.x<=b.x&&self.y<=b.y&&self.x+self.w>=b.x+b.w&&self.y+self.h>=b.y+b.h}
    fn expanded(self,pad:u32,source:(u32,u32))->Self{
        let x=self.x.saturating_sub(pad);let y=self.y.saturating_sub(pad);
        Self{x,y,w:(self.x+self.w).saturating_add(pad).min(source.0)-x,h:(self.y+self.h).saturating_add(pad).min(source.1)-y}
    }
}
fn visible_source(g:PhotoGeometry,viewport:PhotoViewport,r:&Region,source:(u32,u32))->Option<SourceRect>{
    let p=viewport.clamp(g);let scale=p.zoom*g.fit;
    let (x0,y0)=((p.x-g.w/2./scale).max(-g.ow/2.),(p.y-g.h/2./scale).max(-g.oh/2.));
    let (x1,y1)=((p.x+g.w/2./scale).min(g.ow/2.),(p.y+g.h/2./scale).min(g.oh/2.));
    if x1<=x0||y1<=y0{return None;}
    let theta=(r.turns%4) as f64*std::f64::consts::FRAC_PI_2-r.angle as f64;
    let (s,c)=theta.sin_cos();
    let pts=[(x0,y0),(x1,y0),(x0,y1),(x1,y1)].map(|(x,y)|(r.cx as f64+c*x+s*y,r.cy as f64-s*x+c*y));
    let l=(pts.iter().map(|p|p.0).fold(f64::INFINITY,f64::min).floor()-2.).clamp(0.,source.0 as f64) as u32;
    let t=(pts.iter().map(|p|p.1).fold(f64::INFINITY,f64::min).floor()-2.).clamp(0.,source.1 as f64) as u32;
    let rr=(pts.iter().map(|p|p.0).fold(f64::NEG_INFINITY,f64::max).ceil()+2.).clamp(0.,source.0 as f64) as u32;
    let bb=(pts.iter().map(|p|p.1).fold(f64::NEG_INFINITY,f64::max).ceil()+2.).clamp(0.,source.1 as f64) as u32;
    if rr>l&&bb>t{Some(SourceRect{x:l,y:t,w:rr-l,h:bb-t})}else{None}
}
struct PreviewTile{view:usize,rect:SourceRect,surface:cairo::ImageSurface}
const MAX_TILE_PIXELS:u64=12_000_000;

// The same transform paints both the fast overview and an original-pixel
// tile in the scan coordinate system. The crop and export never change.
fn draw_photo_view(cr:&cairo::Context,w:i32,h:i32,surface:&cairo::ImageSurface,source:SourceRect,r:&Region,viewport:PhotoViewport){
    let g=PhotoGeometry::new(w,h,r);let p=viewport.clamp(g);
    let scale=g.fit*p.zoom;
    let (rw,rh)=(r.width.max(1.) as f64,r.height.max(1.) as f64);
    let _=cr.save();
    cr.translate(g.w/2.,g.h/2.);cr.scale(scale,scale);cr.translate(-p.x,-p.y);
    cr.rotate((r.turns%4) as f64*std::f64::consts::FRAC_PI_2);
    cr.rectangle(-rw/2.,-rh/2.,rw,rh);cr.clip();
    cr.set_source_rgb(1.,1.,1.);let _=cr.paint();
    cr.rotate(-(r.angle as f64));cr.translate(-(r.cx as f64),-(r.cy as f64));
    cr.translate(source.x as f64,source.y as f64);
    cr.scale(source.w as f64/surface.width() as f64,source.h as f64/surface.height() as f64);
    let pattern=cairo::SurfacePattern::create(surface);
    pattern.set_filter(if scale>=2.&&source.w==surface.width() as u32{cairo::Filter::Nearest}else{cairo::Filter::Good});
    let _=cr.set_source(&pattern);let _=cr.paint();
    let _=cr.restore();
}
#[cfg(test)]
fn draw_photo(cr:&cairo::Context,w:i32,h:i32,surface:&cairo::ImageSurface,source:(u32,u32),r:&Region){
    draw_photo_view(cr,w,h,surface,SourceRect::full(source),r,PhotoViewport::default());
}

struct Ui {
    window:gtk::ApplicationWindow,
    canvas:gtk::DrawingArea,
    viewport:Cell<PhotoViewport>,
    mouse_position:Cell<Option<(f64,f64)>>,
    drag_start:Cell<Option<PhotoViewport>>,
    preview_tile:RefCell<Option<PreviewTile>>,
    zoom_bar:gtk::Box,
    zoom_out:gtk::Button,
    zoom_in:gtk::Button,
    zoom_fit:gtk::Button,
    zoom_native:gtk::Button,
    zoom_percent:gtk::Label,
    comparison_row:gtk::Box,
    device:gtk::ComboBoxText,
    refresh:gtk::Button,
    resolution:gtk::ComboBoxText,
    scan_geometry:Cell<Option<scanner::Geometry>>,
    geometry_ready:Cell<bool>,
    scanner_cache:RefCell<ScannerCache>,
    scan:gtk::Button,
    scan_mode:gtk::ComboBoxText,
    comparison_caption:gtk::Label,
    compare:gtk::Box,
    compare_buttons:[gtk::ToggleButton;4],
    compare_detail:gtk::Button,
    dust_series:RefCell<Option<DustSeries>>,
    comparison:RefCell<Option<Comparison>>,
    cancel_button:gtk::Button,
    rotation:gtk::ComboBoxText,
    trim_label:gtk::Label,
    trim:gtk::SpinButton,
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
    changing_rotation:Cell<bool>,
    trim_in_pixels:Cell<bool>,
    saved_margin_mm:Cell<f64>,
    saved_margin_px:Cell<f64>,
    changing_storage_resolution:Cell<bool>,
    storage_limit:Cell<Option<u32>>,
    preferred_output_dpi:Cell<u32>,
    preferred_scan_dpi:Cell<u32>,
    changing_scan_resolution:Cell<bool>,
    scanner_resolutions:RefCell<Vec<u32>>,
    shown_scan_resolutions:RefCell<Vec<u32>>,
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
        register_app_icon();
        let window=gtk::ApplicationWindow::builder().application(app)
            .title(format!("FotoScan {}",env!("CARGO_PKG_VERSION")))
            .default_width(1120).default_height(790).build();
        window.set_icon_name(Some(APP_ID));
        let root=gtk::Box::new(gtk::Orientation::Vertical,8);margin(&root,12);
        window.set_child(Some(&root));
        let top=gtk::Box::new(gtk::Orientation::Horizontal,8);
        let device=gtk::ComboBoxText::new();device.set_hexpand(true);
        let refresh=button("Scanner suchen");
        refresh.set_tooltip_text(Some("Scannerliste neu suchen und gespeicherte Scanner-Eigenschaften aktualisieren"));
        let resolution=gtk::ComboBoxText::new();
        resolution.set_tooltip_text(Some("Vom Scanner gemeldete Farbscan-Auflösungen ab der gewählten Speicherauflösung. Für eine niedrigere Scanauflösung zuerst die Speicherauflösung senken. Sehr hohe Auflösungen benötigen viel Arbeitsspeicher, Speicherplatz und Zeit."));
        let scan=button("Scannen");scan.add_css_class("suggested-action");
        let cancel_button=button("Abbrechen");
        top.append(&label("Scanner"));top.append(&device);top.append(&refresh);
        root.append(&top);

        let paned=gtk::Paned::new(gtk::Orientation::Horizontal);
        paned.set_vexpand(true);paned.set_wide_handle(true);
        let left=gtk::Box::new(gtk::Orientation::Vertical,6);
        let canvas=gtk::DrawingArea::new();canvas.set_hexpand(true);canvas.set_vexpand(true);
        canvas.set_content_width(480);canvas.set_content_height(360);
        left.append(&canvas);
        let caption=label("Das oberste Foto wird automatisch erkannt.");
        caption.add_css_class("dim-label");caption.set_wrap(true);caption.set_hexpand(true);
        let zoom_bar=gtk::Box::new(gtk::Orientation::Horizontal,4);
        let zoom_out=button("−");zoom_out.set_tooltip_text(Some("Ansicht verkleinern"));
        let zoom_in=button("+");zoom_in.set_tooltip_text(Some("Ansicht vergrößern"));
        let zoom_percent=label("100 %");zoom_percent.set_width_chars(6);zoom_percent.set_xalign(0.5);
        let zoom_fit=button("Einpassen");zoom_fit.set_tooltip_text(Some("Ganzes Foto anzeigen"));
        let zoom_native=button("100 %");zoom_native.set_tooltip_text(Some("Originalpixelgröße (100 %) anzeigen"));
        zoom_bar.append(&zoom_out);zoom_bar.append(&zoom_percent);zoom_bar.append(&zoom_in);
        zoom_bar.append(&zoom_fit);zoom_bar.append(&zoom_native);zoom_bar.set_visible(false);
        let zoom_row=gtk::Box::new(gtk::Orientation::Horizontal,6);
        zoom_row.append(&caption);zoom_row.append(&zoom_bar);left.append(&zoom_row);
        canvas.set_tooltip_text(Some("Mausrad: Zoomen · Linke Maustaste ziehen: Verschieben"));
        let compare=gtk::Box::new(gtk::Orientation::Horizontal,4);
        compare.set_hexpand(true);compare.set_halign(gtk::Align::Start);
        let compare_buttons=["Scan 1","Scan 2","Scan 3","Verbessertes Bild"].map(gtk::ToggleButton::with_label);
        for (i,b) in compare_buttons.iter().enumerate(){
            if i>0{b.set_group(Some(&compare_buttons[0]));}
            b.set_tooltip_text(Some("Bildansicht auswählen. Gespeichert wird immer das verbesserte Bild."));
            compare.append(b);
        }
        compare_buttons[3].set_active(true);compare.set_visible(false);
        let compare_detail=button("Korrekturdetail");
        compare_detail.set_tooltip_text(Some("Alle Korrekturstellen mit Vorher/Nachher-Ausschnitten durchblättern"));
        compare_detail.set_visible(false);
        let caption_row=gtk::Box::new(gtk::Orientation::Horizontal,6);
        caption_row.append(&compare);caption_row.append(&compare_detail);
        caption_row.set_visible(false);left.append(&caption_row);
        paned.set_start_child(Some(&left));paned.set_resize_start_child(true);
        let sidebar=gtk::Box::new(gtk::Orientation::Vertical,5);margin(&sidebar,6);
        let scan_heading=label("Scannen");scan_heading.add_css_class("title-3");sidebar.append(&scan_heading);
        row(&sidebar,"Scanauflösung",&resolution);
        let scan_mode=combo(&[("single","Einzelscan"),("triple","Dreifachscan")],"single");
        scan_mode.set_tooltip_text(Some("Experimentelle Staubentfernung: Drei Scans desselben Fotos bei jeweils veränderter Position. Hoher Speicherbedarf; 1200 dpi empfohlen."));
        row(&sidebar,"Scanmodus",&scan_mode);
        let turns=gtk::Box::new(gtk::Orientation::Horizontal,4);
        let rotation=combo(&[("0","0°"),("1","90°"),("2","180°"),("3","270°")],"0");
        rotation.set_tooltip_text(Some("Absolute Drehung des Fotos im Uhrzeigersinn"));
        turns.append(&label("Drehung"));turns.append(&rotation);sidebar.append(&turns);
        let trim_row=gtk::Box::new(gtk::Orientation::Horizontal,6);
        let trim_label=label("Zusätzlicher Rand (mm)");trim_label.set_width_chars(17);
        let trim=gtk::SpinButton::with_range(0.,photos::MAX_EXTRA_MARGIN_MM,0.1);
        trim.set_digits(1);trim.set_increments(0.1,0.5);trim.set_numeric(true);trim.set_snap_to_ticks(true);
        trim.set_width_chars(6);trim.set_value(trim_mm);trim.set_hexpand(true);style_spin_buttons(&trim);
        trim.set_tooltip_text(Some("0 mm: 0,5 mm Beschnitt je Kante. 0,5 mm: erkannte Grenze. Größere Werte fügen vorhandenen Scanrand hinzu."));
        trim_row.append(&trim_label);trim_row.append(&trim);sidebar.append(&trim_row);
        let scan_actions=gtk::Box::new(gtk::Orientation::Horizontal,6);
        scan_actions.set_homogeneous(true);
        scan_actions.append(&scan);scan_actions.append(&cancel_button);sidebar.append(&scan_actions);
        let heading=label("Ausgabe");heading.add_css_class("title-3");heading.set_margin_top(12);sidebar.append(&heading);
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
        let export_button=button("Foto speichern");export_button.add_css_class("suggested-action");
        sidebar.append(&export_button);
        // The save action stays immediately below the date, within the
        // scrollable settings so the entire output group stays together.
        let scroll=gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never)
            .min_content_width(330).propagate_natural_width(true).vexpand(true).child(&sidebar).build();
        paned.set_end_child(Some(&scroll));paned.set_resize_end_child(false);paned.set_shrink_end_child(false);
        paned.set_position(730);root.append(&paned);
        let status=label("Bereit");status.set_wrap(true);status.set_selectable(true);
        let progress=gtk::ProgressBar::new();progress.set_show_text(true);
        root.append(&progress);root.append(&status);
        let (tx,rx)=mpsc::channel();
        let ui=Rc::new(Self {
            window,canvas,viewport:Cell::new(PhotoViewport::default()),mouse_position:Cell::new(None),drag_start:Cell::new(None),preview_tile:RefCell::new(None),zoom_bar,zoom_out,zoom_in,zoom_fit,zoom_native,zoom_percent,comparison_row:caption_row,device,refresh,resolution,scan_geometry:Cell::new(None),geometry_ready:Cell::new(false),scanner_cache:RefCell::new(scanner_cache),scan,scan_mode,comparison_caption:caption,compare,compare_buttons,compare_detail,dust_series:RefCell::new(None),comparison:RefCell::new(None),cancel_button,
            rotation,trim_label,trim,folder,browse,format,quality:qualities,quality_row,storage_resolution,prefix,date,export_button,
            status,progress,view:Rc::new(RefCell::new(View::default())),busy:Cell::new(false),scanning:Cell::new(false),live_frame:Arc::new(Mutex::new(None)),live_surface:RefCell::new(None),
            changing_rotation:Cell::new(false),trim_in_pixels:Cell::new(false),saved_margin_mm:Cell::new(trim_mm),saved_margin_px:Cell::new(trim_px),changing_storage_resolution:Cell::new(false),storage_limit:Cell::new(None),
            preferred_output_dpi:Cell::new(preferred_output_dpi),preferred_scan_dpi:Cell::new(configured_scan_dpi),changing_scan_resolution:Cell::new(false),scanner_resolutions:RefCell::new(Vec::new()),shown_scan_resolutions:RefCell::new(Vec::new()),saved_date:RefCell::new(saved_date),cancel:Arc::new(AtomicBool::new(false)),tx,
            saved_device:RefCell::new(cfg.device),
            devices:RefCell::new(Vec::new()),
        });
        (ui,rx)
    }
    fn scan_dpi(&self)->Option<u32> {
        self.resolution.active_id().and_then(|s|s.parse().ok())
    }
    fn apply_scan_resolutions(&self,values:&[u32]) {
        let mut values:Vec<_>=values.iter().copied().filter(|&dpi|export::valid_dpi(dpi)).collect();
        values.sort_unstable();values.dedup();
        // Restore the preferred scan DPI on scanner changes. If an older
        // configuration requests a higher output DPI, use a suitable scan
        // DPI when the scanner supports it; otherwise use its maximum.
        let preferred=self.preferred_scan_dpi.get();
        let target=self.preferred_output_dpi.get();
        let selected=values.iter().rev().find(|&&dpi|dpi<=preferred&&dpi>=target)
            .or_else(||values.iter().find(|&&dpi|dpi>=target))
            .or_else(||values.last()).copied();
        self.scanner_resolutions.replace(values.clone());
        self.set_scan_resolution_choices(values,selected);
        self.refresh_storage_resolution();
        self.refresh_scan_resolution_choices();
    }
    fn set_scan_resolution_choices(&self,values:Vec<u32>,selected:Option<u32>){
        if *self.shown_scan_resolutions.borrow()==values&&self.scan_dpi()==selected{return;}
        self.shown_scan_resolutions.replace(values.clone());
        self.changing_scan_resolution.set(true);
        self.resolution.remove_all();
        for dpi in values{self.resolution.append(Some(&dpi.to_string()),&format!("{dpi} dpi"));}
        if let Some(dpi)=selected{self.resolution.set_active_id(Some(&dpi.to_string()));}
        self.changing_scan_resolution.set(false);
    }
    fn refresh_scan_resolution_choices(&self){
        let minimum=self.output_dpi().unwrap_or(0);
        let current=self.scan_dpi();
        let values:Vec<_>=self.scanner_resolutions.borrow().iter().copied().filter(|&dpi|dpi>=minimum).collect();
        // Output is bounded by the current scan, so filtering the list
        // never changes its selected value or the scanner geometry.
        let selected=current.filter(|dpi|values.contains(dpi));
        self.set_scan_resolution_choices(values,selected);
    }
    fn apply_scan_geometry(&self,geometry:Option<scanner::Geometry>){
        self.scan_geometry.set(geometry);
        self.geometry_ready.set(true);
        let tooltip=geometry.map(|g|format!("Maximale Scanfläche: {}. Automatisches Ende nach vollständigem Foto und 10 mm Sicherheitsabstand.",g.description(scanner::ScanArea::Full)))
            .unwrap_or_else(||"Die Standardfläche des Scanners wird verwendet. Automatisches Ende bei sicher erkannter Fotogrenze.".into());
        self.scan.set_tooltip_text(Some(&tooltip));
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
            dpi:self.preferred_scan_dpi.get(),quality:self.quality(),format:self.format(),directory:self.folder.text().to_string(),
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
            // Bound output by both the selected scan DPI and the actual
            // source DPI of the current photo. Never upscale either one.
            match (v.image.is_some(),v.dpi,self.scan_dpi()){
                (true,Some(source),Some(scan))=>Some(source.min(scan)),
                (true,dpi,None)=>dpi,
                (true,None,_)=>None,
                (false,_,scan)=>scan,
            }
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
        self.refresh_storage_resolution();
        self.refresh_scan_resolution_choices();
        let busy=self.busy.get();
        let pending=self.dust_series.borrow().is_some();
        let editable=!busy&&!pending;
        let selected=self.view.borrow().regions.first().cloned();
        let n=if selected.is_some(){1}else{0};
        self.refresh.set_sensitive(editable);self.device.set_sensitive(editable);self.resolution.set_sensitive(editable&&self.scan_dpi().is_some());
        self.scan.set_sensitive(!busy&&self.device.active_id().is_some()&&self.scan_dpi().is_some()&&self.geometry_ready.get());
        self.scan_mode.set_sensitive(editable);self.cancel_button.set_sensitive(busy||pending);
        let step=self.dust_series.borrow().as_ref().map(|series|if series.second.is_some(){"Scan 3/3"}else{"Scan 2/3"});
        self.scan.set_label(step.unwrap_or(if self.scan_mode.active_id().as_deref()==Some("triple"){"Scan 1/3"}else{"Scannen"}));
        self.rotation.set_sensitive(editable&&selected.is_some());
        let compared=self.comparison.borrow().is_some();
        self.comparison_row.set_visible(compared);
        self.compare.set_visible(compared);
        self.compare.set_sensitive(editable);
        self.compare_detail.set_visible(self.comparison.borrow().as_ref().is_some_and(|c|!c.details.is_empty()));
        self.compare_detail.set_sensitive(editable);
        self.folder.set_sensitive(!busy);self.browse.set_sensitive(!busy);self.format.set_sensitive(!busy);
        self.prefix.set_sensitive(!busy);self.quality_row.set_visible(self.format()=="jpg");
        self.quality.set_sensitive(!busy&&self.format()=="jpg");
        self.refresh_trim_unit();self.trim.set_sensitive(!busy);
        self.storage_resolution.set_sensitive(!busy&&self.storage_limit.get().is_some());
        self.date.set_sensitive(!busy);self.export_button.set_sensitive(editable&&n>0);
        self.changing_rotation.set(true);
        self.rotation.set_active_id(Some(&selected.as_ref().map(|r|r.turns%4).unwrap_or(0).to_string()));
        self.changing_rotation.set(false);
        self.update_zoom_controls();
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
        self.comparison.borrow_mut().take();self.compare_buttons[3].set_active(true);
        self.viewport.set(PhotoViewport::default());self.drag_start.set(None);self.preview_tile.borrow_mut().take();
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
        self.end(&format!("Scan {}/3 abgeschlossen. Das Foto um etwa 5–10 mm verschieben (vollständig innerhalb der Scanfläche). Dann Scan {}/3 starten.",step-1,step),true);
        self.progress.set_fraction((step-1) as f64/3.);
        self.progress.set_text(Some(&format!("{}/3 Scans",step-1)));
    }
    fn show_comparison_detail(self:&Rc<Self>){
        if let Some(dialog)=self.comparison_dialog(){dialog.window.present();}
    }
    fn comparison_dialog(self:&Rc<Self>)->Option<DetailDialog>{
        let (n,position)={
            let compare=self.comparison.borrow();
            let c=compare.as_ref()?;
            (c.details.len(),c.position.clone())
        };
        let (width,height)=self.view.borrow().image.as_ref()?.dimensions();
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
            area.set_content_width(160.min(width) as i32*2);
            area.set_content_height(160.min(height) as i32*2);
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
        let actions=gtk::Box::new(gtk::Orientation::Horizontal,8);
        let toggle=button("Korrektur deaktivieren");
        let remaining=label("");remaining.set_hexpand(true);remaining.set_xalign(0.);
        actions.append(&remaining);actions.append(&toggle);root.append(&actions);
        dialog.set_child(Some(&root));

        // Weak widget references avoid a signal-handler cycle that could
        // otherwise keep the entire corrected scan alive after closing.
        let (pw,nw,cw,tw,rw)=(previous.downgrade(),next.downgrade(),counter.downgrade(),toggle.downgrade(),remaining.downgrade());
        let aw:Vec<_>=areas.iter().map(|area|area.downgrade()).collect();
        let current=position.clone();
        let weak=Rc::downgrade(self);
        let render=Rc::new(move|index:usize|{
            let index=index.min(n-1);
            current.set(index);
            let Some(ui)=weak.upgrade()else{return;};
            let view=ui.view.borrow();let comparison=ui.comparison.borrow();
            let (Some(img),Some(c))=(view.image.as_ref(),comparison.as_ref())else{return;};
            let surfaces=c.details.patch(img,index).and_then(|patch|{
                Some(DetailSurfaces{before:surface_from_rgb(&patch.before).ok()?,after:surface_from_rgb(&patch.after).ok()?,mark:patch.mark})
            });
            let success=surfaces.is_some();
            state.replace(surfaces);
            if let Some(p)=pw.upgrade(){p.set_sensitive(index>0);}
            if let Some(next)=nw.upgrade(){next.set_sensitive(index+1<n);}
            if let Some(counter)=cw.upgrade(){
                counter.set_text(&format!("{} von {}{}",index+1,n,if success{""}else{" – Detail nicht verfügbar"}));
            }
            if let Some(toggle)=tw.upgrade(){
                toggle.set_sensitive(success);
                toggle.set_label(if c.details.enabled(index){"Korrektur deaktivieren"}else{"Korrektur aktivieren"});
            }
            if let Some(status)=rw.upgrade(){
                status.set_text(&format!("{} von {} Korrekturen aktiv",c.details.active_count(),n));
            }
            for area in &aw{if let Some(area)=area.upgrade(){area.queue_draw();}}
        });
        let dirty=Rc::new(Cell::new(false));
        let changed=dirty.clone();let weak=Rc::downgrade(self);
        let show=render.clone();let p=position.clone();
        toggle.connect_clicked(move|_|{
            let Some(ui)=weak.upgrade()else{return;};
            {
                let mut view=ui.view.borrow_mut();let mut comparison=ui.comparison.borrow_mut();
                let (Some(img),Some(c))=(view.image.as_mut(),comparison.as_mut())else{return;};
                if c.details.toggle(Arc::make_mut(img),p.get()).is_none(){return;}
                ui.status.set_text(&format!("Dreifachscan: {} Korrekturstellen aktiv, {} Pixel ersetzt.",c.details.active_count(),c.details.active_pixels()));
            }
            ui.preview_tile.borrow_mut().take();
            changed.set(true);show(p.get());
        });
        // The modal dialog renders the raw changed pixels immediately.
        // Rebuild the large overview just once when the dialog is closed.
        let weak=Rc::downgrade(self);
        dialog.connect_close_request(move|_|{
            if dirty.get(){
                if let Some(ui)=weak.upgrade(){
                    let preview=ui.view.borrow().image.as_ref().and_then(|img|preview_surface(img).ok());
                    if let Some(preview)=preview{ui.view.borrow_mut().preview=Some(preview);}
                    ui.canvas.queue_draw();
                }
            }
            glib::Propagation::Proceed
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
        Some(DetailDialog{window:dialog,#[cfg(test)]previous,#[cfg(test)]next,#[cfg(test)]counter,#[cfg(test)]toggle})
    }
    fn scan(self:&Rc<Self>) {
        if self.busy.get(){return;}
        let Some(id)=self.device.active_id().map(|s|s.to_string())else{return;};
        let Some(device)=self.devices.borrow().iter().find(|d|d.id==id).cloned()else{return;};
        let Some(dpi)=self.scan_dpi()else{return;};
        if !self.geometry_ready.get(){return;}
        let geometry=self.scan_geometry.get();
        let series=self.dust_series.borrow().clone();
        let triple=series.is_some()||self.scan_mode.active_id().as_deref()==Some("triple");
        let step=series.as_ref().map_or(1,|s|if s.second.is_some(){3}else{2});
        self.saved_device.replace(id.clone());self.save_settings();
        self.scanning.set(true);
        self.live_surface.borrow_mut().take();
        if let Ok(mut frame)=self.live_frame.lock(){frame.take();}
        self.begin(if triple{match step{1=>"Scan 1/3 läuft …",2=>"Scan 2/3 läuft …",_=>"Scan 3/3 läuft …"}}else{"Scan läuft …"});
        let (tx,cancel,live_frame)=(self.tx.clone(),self.cancel.clone(),self.live_frame.clone());
        std::thread::spawn(move|| {
            let digitized=chrono::Local::now().naive_local();
            let cap=if triple{Some(dust::MAX_PIXELS)}else{None};
            let run_scan=|auto_end|scanner::scan(&id,dpi,scanner::ScanArea::Full,geometry,auto_end,cap,&cancel,
                |p|{let _=tx.send(Message::Progress(p*0.9));},
                |frame|{if let Ok(mut slot)=live_frame.lock(){*slot=Some(frame);}});
            let result=run_scan(true).and_then(|scan|{
                let _=tx.send(Message::Status("Foto wird erkannt …".into()));
                let region=photos::detect_topmost(&scan.image);
                // Recheck the low-resolution early-stop decision at the
                // original resolution; do not save a doubtful partial photo.
                if let Some(expected)=scan.early_expected.as_ref(){
                    let tolerance=(3.*dpi as f32/25.4).max(4.);
                    let verified=region.as_ref().is_some_and(|r|{
                        (r.cx-expected.cx).abs()<=tolerance&&(r.cy-expected.cy).abs()<=tolerance
                            &&(r.width-expected.width).abs()<=tolerance.max(expected.width*0.03)
                            &&(r.height-expected.height).abs()<=tolerance.max(expected.height*0.03)
                            &&(scan.image.height() as f32-photos::bottom_edge(r))>=5.*dpi as f32/25.4
                    });
                    if !verified{
                        let _=tx.send(Message::Status("Frühes Scanende nicht sicher bestätigt – vollständiger Scan wird wiederholt …".into()));
                        let full=run_scan(false)?;
                        let r=photos::detect_topmost(&full.image);
                        return Ok((full.image,r.into_iter().collect::<Vec<_>>()));
                    }
                }
                Ok((scan.image,region.into_iter().collect::<Vec<_>>()))
            });
            let m=match result{
                Ok((img,regions))=>{
                    if cancel.load(Ordering::Acquire) {Message::Error("Scanverarbeitung abgebrochen.".into())}
                    else if triple {
                        let frame=dust::Frame{image:Arc::new(img),regions};
                        if let Err(e)=dust::validate_frame(&frame){Message::Error(e)}
                        else if let Some(series)=series {
                            let _=tx.send(Message::Status("Foto wird zugeordnet und ausgerichtet …".into()));
                            match dust::register(&series.reference,frame,dpi,series.second.as_ref(),&cancel,|p|{
                                let _=tx.send(Message::Progress(0.9+p*if step==3{0.04}else{0.1}));
                            }){
                                Err(e)=>Message::Error(e),
                                Ok(registered)=>if let Some(second)=series.second.as_ref(){
                                    let _=tx.send(Message::Status("Staubstellen werden verglichen und korrigiert …".into()));
                                    match dust::correct(&series.reference,second,&registered,dpi,&cancel,|p|{
                                        let _=tx.send(Message::Progress(0.94+p*0.045));
                                    }){
                                        Ok(outcome)=>{
                                            let _=tx.send(Message::Status("Scanansichten werden ausgerichtet …".into()));
                                            match dust::aligned_preview(&series.reference,second,&cancel).and_then(|a|
                                                dust::aligned_preview(&series.reference,&registered,&cancel).map(|b|[a,b])){
                                                Ok(previews)=>{
                                                    let _=tx.send(Message::Status("Originalscans für die Detailansicht zwischenspeichern …".into()));
                                                    let inspection=[dust::InspectionSource::new(&series.reference,second,&cancel).ok(),
                                                        dust::InspectionSource::new(&series.reference,&registered,&cancel).ok()];
                                                    if cancel.load(Ordering::Acquire){Message::Error("Scanverarbeitung abgebrochen.".into())}
                                                    else{Message::DustFinished(outcome,previews,inspection)}
                                                },Err(e)=>Message::Error(e)
                                            }
                                        },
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
    fn folder_dialog(self:&Rc<Self>){
        if self.busy.get(){return;}
        let dialog=gtk::FileChooserNative::new(Some("Zielordner auswählen"),Some(&self.window),gtk::FileChooserAction::SelectFolder,Some("Auswählen"),Some("Abbrechen"));
        if !self.folder.text().is_empty(){let _=dialog.set_current_folder(Some(&gtk::gio::File::for_path(self.folder.text().as_str())));}
        let ui=Rc::clone(self);
        dialog.connect_response(move|d,r|{
            if r==gtk::ResponseType::Accept{
                if let Some(p)=d.file().and_then(|f|f.path()){ui.folder.set_text(&p.to_string_lossy());ui.save_settings();}
            }
            d.destroy();
        });dialog.show();
    }
    fn export(self:&Rc<Self>) {
        if self.busy.get()||self.dust_series.borrow().is_some(){return;}
        let (img,regions,dpi,scan_info)={
            let v=self.view.borrow();(v.image.clone(),v.regions.clone(),v.dpi,v.scan_info.clone())
        };
        let Some(img)=img else{return;};
        if regions.len()!=1{return;}
        self.trim.update();
        let format=self.format();
        let date=match self.normalize_date(){Ok(d)=>d,Err(_)=>return};
        let options=export::Options {folder:PathBuf::from(self.folder.text().trim()),prefix:self.prefix.text().trim().to_string(),
            format,quality:self.quality(),date,dpi,scan_info,output_dpi:self.output_dpi(),trim_px:self.trim_for_dpi(dpi)};
        if let Err(e)=export::validate(&options){self.status.set_text(&e);return;}
        self.save_settings();self.begin("Foto wird gespeichert …");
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
                        *self.view.borrow_mut()=View {image:Some(img),preview:Some(surface),regions,dpi,scan_info};
                        if n==1{self.end(&format!("{w} × {h} Scanpixel – Foto erkannt. Zuschnitt kontrollieren."),true);}
                        else{self.end("Kein Foto erkannt. Bitte das Foto neu auflegen und erneut scannen.",false);}
                    }
                    Err(e)=>self.end(&e,false),
                }
            }
            Message::DustFirst(frame,dpi,info)=>{
                match preview_surface(&frame.image){
                    Err(e)=>self.end(&e,false),
                    Ok(surface)=>{
                        self.clear_comparison();
                        *self.view.borrow_mut()=View{image:Some(frame.image.clone()),preview:Some(surface),regions:frame.regions.clone(),dpi:Some(dpi),scan_info:Some(info.clone())};
                        self.dust_series.replace(Some(DustSeries{reference:frame,second:None,dpi,info}));
                        self.wait_for_dust_scan(2);
                    }
                }
            },
            Message::DustSecond(frame)=>{
                if let Some(series)=self.dust_series.borrow_mut().as_mut(){series.second=Some(frame);}
                self.wait_for_dust_scan(3);
            },
            Message::DustFinished(outcome,[second,third],inspection)=>{
                // Keep fast aligned overviews and optional disk-backed
                // originals for high-resolution zoom; export stays unchanged.
                let missing=inspection.iter().any(|source|source.is_none());
                let surfaces=preview_surface(&outcome.image).and_then(|corrected|
                    surface_from_rgb(&second).and_then(|second|surface_from_rgb(&third).map(|third|(corrected,second,third))));
                match surfaces{
                    Err(e)=>self.end(&e,false),
                    Ok((surface,second,third))=>{
                        let series=self.dust_series.borrow_mut().take();
                        if let Some(series)=series{
                            let original=self.view.borrow_mut().preview.take();
                            self.comparison.replace(original.map(|original|Comparison{original,second,third,inspection,details:outcome.details,position:Rc::new(Cell::new(0))}));
                            self.compare_buttons[3].set_active(true);
                            self.preview_tile.borrow_mut().take();
                            *self.view.borrow_mut()=View{image:Some(Arc::new(outcome.image)),preview:Some(surface),regions:series.reference.regions,dpi:Some(series.dpi),scan_info:Some(series.info)};
                            self.end(&format!("Dreifachscan fertig: {} Korrekturstellen, {} Pixel ersetzt. Bildansichten und Korrekturdetails prüfen.{}",outcome.spots,outcome.pixels,
                                if missing{" Mindestens ein Originalscan konnte nicht für die hochauflösende Zoomansicht zwischengespeichert werden."}else{""}),true);
                        }else{self.end("Dreifachscan: Referenz fehlt.",false);}
                    }
                }
            },
            Message::Status(s)=>self.status.set_text(&s),
            Message::Progress(p)=>{self.progress.set_fraction(p.clamp(0.,1.));self.progress.set_text(Some(&format!("{:.0} %",p*100.)));},
            Message::Done(s)=>self.end(&s,true),
            Message::Error(s)=>self.end(&s,false),
        }
    }
    fn selected_action(&self,action:impl FnOnce(&mut Region)) {
        if self.busy.get()||self.dust_series.borrow().is_some(){return;}
        {let mut v=self.view.borrow_mut();if let Some(r)=v.regions.first_mut(){action(r);}}
        self.controls();
    }
    fn viewport_geometry(&self)->Option<PhotoGeometry>{
        if self.scanning.get(){return None;}
        let v=self.view.borrow();let img=v.image.as_ref()?;let r=v.regions.first()?;
        let crop=r.with_trim(self.trim_for_dpi(v.dpi),img.width(),img.height());
        Some(PhotoGeometry::new(self.canvas.width(),self.canvas.height(),&crop))
    }
    fn update_zoom_controls(&self){
        let Some(g)=self.viewport_geometry()else{
            self.zoom_bar.set_visible(false);
            self.comparison_caption.set_visible(!self.scanning.get());
            self.canvas.set_cursor_from_name(None);
            return;
        };
        let v=self.viewport.get().clamp(g);self.viewport.set(v);
        self.zoom_bar.set_visible(true);self.comparison_caption.set_visible(false);
        self.zoom_percent.set_text(&format!("{:.0} %",100.*v.zoom*g.fit));
        self.zoom_out.set_sensitive(v.zoom>g.min_zoom()+0.0001);
        self.zoom_in.set_sensitive(v.zoom<g.max_zoom()-0.0001);
        let (mx,my)=v.pan_limits(g);let can_pan=mx>0.||my>0.;
        self.canvas.set_cursor_from_name(if self.drag_start.get().is_some(){Some("grabbing")}else if can_pan{Some("grab")}else{None});
    }
    fn zoom_by(&self,factor:f64,at:Option<(f64,f64)>){
        let Some(g)=self.viewport_geometry()else{return;};
        let old=self.viewport.get();
        self.viewport.set(old.zoom_to(g,old.zoom*factor,at.unwrap_or((g.w/2.,g.h/2.))));
        self.update_zoom_controls();self.canvas.queue_draw();
    }
    fn zoom_reset(&self,native:bool){
        let Some(g)=self.viewport_geometry()else{return;};
        self.viewport.set(PhotoViewport{zoom:if native{1./g.fit}else{1.},..PhotoViewport::default()}.clamp(g));
        self.drag_start.set(None);self.update_zoom_controls();self.canvas.queue_draw();
    }
    fn high_res_tile(&self,view:usize,rect:SourceRect,img:&RgbImage,comparison:Option<&Comparison>)->Option<PreviewTile>{
        // Extra pixels around the visible area make ordinary dragging
        // reuse the cached tile instead of re-reading the scan every frame.
        let mut area=rect.expanded(128,img.dimensions());
        if area.area()>MAX_TILE_PIXELS{area=rect;}
        if area.area()>MAX_TILE_PIXELS{return None;}
        let data=match (view,comparison){
            (0,Some(c))=>c.details.original_tile(img,area.x,area.y,area.w,area.h),
            (1,Some(c))=>c.inspection[0].as_ref()?.tile(area.x,area.y,area.w,area.h).ok()?,
            (2,Some(c))=>c.inspection[1].as_ref()?.tile(area.x,area.y,area.w,area.h).ok()?,
            _=>image::imageops::crop_imm(img,area.x,area.y,area.w,area.h).to_image(),
        };
        Some(PreviewTile{view,rect:area,surface:surface_from_rgb(&data).ok()?})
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
        let active=self.compare_buttons.iter().position(|b|b.is_active()).unwrap_or(3);
        let surface=match (compare.as_ref(),active){
            (Some(c),0)=>Some(&c.original),
            (Some(c),1)=>Some(&c.second),
            (Some(c),2)=>Some(&c.third),
            _=>v.preview.as_ref(),
        };
        if let (Some(r),Some(surface),Some(img))=(v.regions.first(),surface,v.image.as_ref()){
            let crop=r.with_trim(self.trim_for_dpi(v.dpi),img.width(),img.height());
            let g=PhotoGeometry::new(w,h,&crop);let viewport=self.viewport.get().clamp(g);
            let density=(surface.width() as f64/img.width() as f64).min(surface.height() as f64/img.height() as f64);
            // Switch to the actual pixel data when the overview becomes
            // under-resolved. Bound temporary allocations even at large
            // screen sizes; further zooming always reduces the tile area.
            if density<0.999&&viewport.zoom*g.fit>density*1.10{
                if let Some(rect)=visible_source(g,viewport,&crop,img.dimensions()).filter(|r|r.area()<=MAX_TILE_PIXELS){
                    let cached=self.preview_tile.borrow().as_ref().is_some_and(|t|t.view==active&&t.rect.contains(rect));
                    if !cached{
                        self.preview_tile.replace(self.high_res_tile(active,rect,img,compare.as_ref()));
                    }
                    if let Some(t)=self.preview_tile.borrow().as_ref(){
                        if t.view==active&&t.rect.contains(rect){
                            draw_photo_view(cr,w,h,&t.surface,t.rect,&crop,viewport);return;
                        }
                    }
                }
            }
            draw_photo_view(cr,w,h,surface,SourceRect::full(img.dimensions()),&crop,viewport);
        }else{
            cr.set_source_rgb(0.83,0.84,0.85);cr.set_font_size(17.);
            let msg=if v.image.is_some(){"Kein Foto erkannt – erneut scannen"}else{"Scanner auswählen und scannen"};
            if let Ok(e)=cr.text_extents(msg){cr.move_to(((w as f64-e.width())/2.).max(8.),h as f64/2.);let _=cr.show_text(msg);}
        }
    }
    fn connect(self:&Rc<Self>,rx:mpsc::Receiver<Message>) {
        macro_rules! click{($field:ident,$action:expr)=>{{let u=Rc::clone(self);self.$field.connect_clicked(move |_|($action)(&u));}}}
        click!(refresh,|u:&Rc<Ui>|u.refresh(true));
        click!(scan,|u:&Rc<Ui>|u.scan());
        click!(browse,|u:&Rc<Ui>|u.folder_dialog());
        click!(export_button,|u:&Rc<Ui>|u.export());
        click!(cancel_button,|u:&Rc<Ui>|u.cancel_operation());
        click!(compare_detail,|u:&Rc<Ui>|u.show_comparison_detail());
        click!(zoom_in,|u:&Rc<Ui>|u.zoom_by(1.25,None));
        click!(zoom_out,|u:&Rc<Ui>|u.zoom_by(1./1.25,None));
        click!(zoom_fit,|u:&Rc<Ui>|u.zoom_reset(false));
        click!(zoom_native,|u:&Rc<Ui>|u.zoom_reset(true));
        for button in &self.compare_buttons{
            let canvas=self.canvas.clone();
            button.connect_toggled(move|b|{if b.is_active(){canvas.queue_draw();}});
        }
        let u=self.clone();self.scan_mode.connect_changed(move|_|u.controls());
        let u=self.clone();self.rotation.connect_changed(move|rotation|{
            if !u.changing_rotation.get(){
                if let Some(turns)=rotation.active_id().and_then(|s|s.parse::<u8>().ok()){
                    u.selected_action(|r|r.turns=turns%4);
                }
            }
        });
        let u=self.clone();self.trim.connect_value_changed(move|_|{u.update_zoom_controls();u.canvas.queue_draw();});
        let u=self.clone();self.format.connect_changed(move|_|u.controls());
        let u=self.clone();self.resolution.connect_changed(move|_|{
            if !u.changing_scan_resolution.get(){
                if let Some(dpi)=u.scan_dpi(){u.preferred_scan_dpi.set(dpi);}
                u.request_geometry();
            }
        });
        let u=self.clone();self.storage_resolution.connect_changed(move|_|{
            if !u.changing_storage_resolution.get(){
                if let Some(dpi)=u.output_dpi(){u.preferred_output_dpi.set(dpi);}
                u.refresh_scan_resolution_choices();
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
        let u=self.clone();self.canvas.connect_resize(move|_,_,_|u.update_zoom_controls());
        let motion=gtk::EventControllerMotion::new();
        let u=self.clone();motion.connect_motion(move|_,x,y|u.mouse_position.set(Some((x,y))));
        let u=self.clone();motion.connect_leave(move|_|u.mouse_position.set(None));
        self.canvas.add_controller(motion);
        let wheel=gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
        let u=self.clone();wheel.connect_scroll(move|_,_,dy|{
            if u.viewport_geometry().is_none(){return glib::Propagation::Proceed;}
            if dy.is_finite()&&dy!=0.{u.zoom_by(1.25_f64.powf(-dy.clamp(-4.,4.)),u.mouse_position.get());}
            glib::Propagation::Stop
        });self.canvas.add_controller(wheel);
        let drag=gtk::GestureDrag::new();drag.set_button(1);
        let u=self.clone();drag.connect_drag_begin(move|_,_,_|{
            if let Some(g)=u.viewport_geometry(){u.drag_start.set(Some(u.viewport.get().clamp(g)));u.update_zoom_controls();}
        });
        let u=self.clone();drag.connect_drag_update(move|_,dx,dy|{
            if let (Some(start),Some(g))=(u.drag_start.get(),u.viewport_geometry()){
                u.viewport.set(start.dragged(g,dx,dy));u.update_zoom_controls();u.canvas.queue_draw();
            }
        });
        let u=self.clone();drag.connect_drag_end(move|_,_,_|{u.drag_start.set(None);u.update_zoom_controls();});
        self.canvas.add_controller(drag);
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
    let app=gtk::Application::builder().application_id(APP_ID).build();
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
    fn viewport_zoom_anchor_pan_limits_and_fit(){
        let r=Region::from_rect(0.,0.,800.,400.);
        let g=PhotoGeometry::new(400,300,&r);
        let old=PhotoViewport::default();let point=(280.,130.);
        let new=old.zoom_to(g,3.,point);
        let x0=old.x+(point.0-g.w/2.)/(old.zoom*g.fit);
        let x1=new.x+(point.0-g.w/2.)/(new.zoom*g.fit);
        assert!((x0-x1).abs()<1e-8);
        let y0=old.y+(point.1-g.h/2.)/(old.zoom*g.fit);
        let y1=new.y+(point.1-g.h/2.)/(new.zoom*g.fit);
        assert!((y0-y1).abs()<1e-8);
        let dragged=new.dragged(g,1e6,-1e6);
        let scale=new.zoom*g.fit;
        // The dragged left and bottom edges have a 16-logical-pixel
        // strip of background instead of stopping flush at the canvas.
        let left=g.w/2.+(-g.ow/2.-dragged.x)*scale;
        let bottom=g.h/2.+(g.oh/2.-dragged.y)*scale;
        assert!((left-PAN_EDGE_MARGIN).abs()<1e-7);
        assert!((g.h-bottom-PAN_EDGE_MARGIN).abs()<1e-7);
        let other=new.dragged(g,-1e6,1e6);
        let right=g.w/2.+(g.ow/2.-other.x)*scale;
        let top=g.h/2.+(-g.oh/2.-other.y)*scale;
        assert!((g.w-right-PAN_EDGE_MARGIN).abs()<1e-7);
        assert!((top-PAN_EDGE_MARGIN).abs()<1e-7);
        assert_eq!(PhotoViewport::default().dragged(g,1e6,1e6),PhotoViewport::default());
        assert_eq!(dragged.zoom_to(g,1.,point),PhotoViewport::default());
        let visible=visible_source(g,new,&r,(800,400)).unwrap();
        assert!(SourceRect::full((800,400)).contains(visible));
        assert!(visible.w<800&&visible.h<400);
    }
    #[test]
    fn viewport_tiles_match_whole_scan_at_zoom_and_rotation(){
        let img=RgbImage::from_fn(160,120,|x,y|image::Rgb([x as u8,y as u8,(x+y) as u8]));
        let mut r=Region::from_rect(10.,10.,140.,110.);
        r.angle=0.07;r.turns=1;
        let g=PhotoGeometry::new(80,70,&r);
        let viewport=PhotoViewport{zoom:4.,x:4.,y:-6.}.clamp(g);
        let rect=visible_source(g,viewport,&r,img.dimensions()).unwrap();
        let tile=image::imageops::crop_imm(&img,rect.x,rect.y,rect.w,rect.h).to_image();
        let full=surface_from_rgb(&img).unwrap();let patch=surface_from_rgb(&tile).unwrap();
        let render=|surface:&cairo::ImageSurface,source:SourceRect|{
            let mut target=cairo::ImageSurface::create(cairo::Format::Rgb24,80,70).unwrap();
            let cr=cairo::Context::new(&target).unwrap();
            draw_photo_view(&cr,80,70,surface,source,&r,viewport);drop(cr);
            let data=target.data().unwrap().to_vec();data
        };
        let full=render(&full,SourceRect::full(img.dimensions()));let zoomed=render(&patch,rect);
        // Compare colour at the centre, away from antialiased crop edges.
        let offset=(35*80+40)*4;
        assert!(full[offset..offset+4].iter().zip(&zoomed[offset..offset+4]).all(|(a,b)|a.abs_diff(*b)<=1));
        assert!(rect.area()<160*120);
    }
    #[test]
    #[ignore="requires a graphical display (CI runs this test under Xvfb)"]
    fn gui_controls_date_and_resolution() {
        gtk::init().unwrap();
        let app=gtk::Application::builder().application_id("io.github.User14558.FotoScan.Test")
            .flags(gtk::gio::ApplicationFlags::NON_UNIQUE).build();
        app.register(None::<&gtk::gio::Cancellable>).unwrap();
        let cfg=Settings{dpi:1200,output_dpi:600,date:"06.05.2001".into(),..Settings::default()};
        let (ui,_rx)=Ui::with_settings(&app,cfg,ScannerCache::default());
        // Both the titlebar icon and the default for auxiliary windows
        // resolve without relying on an installed icon or the working dir.
        assert_eq!(ui.window.icon_name().as_deref(),Some(APP_ID));
        assert_eq!(gtk::Window::default_icon_name().as_deref(),Some(APP_ID));
        let theme=gtk::IconTheme::for_display(&gtk::gdk::Display::default().unwrap());
        assert!(theme.has_icon(APP_ID));
        let bytes=gtk::gio::resources_lookup_data(
            "/io/github/User14558/FotoScan/icons/scalable/apps/io.github.User14558.FotoScan.svg",
            gtk::gio::ResourceLookupFlags::NONE).unwrap();
        assert_eq!(bytes.as_ref(),include_bytes!("../assets/fotoscan.svg"));
        // Scanner selection stays at the top. The scan heading, scan DPI
        // and mode row are followed by crop controls and scan actions.
        let first_row=ui.device.parent().unwrap();
        let scan_row=ui.scan_mode.parent().unwrap();
        assert_eq!(ui.refresh.parent().unwrap(),first_row);
        assert_ne!(first_row,scan_row);
        let sidebar=scan_row.parent().unwrap();
        let heading=sidebar.first_child().unwrap().downcast::<gtk::Label>().unwrap();
        assert_eq!(heading.text().as_str(),"Scannen");
        let resolution_row=ui.resolution.parent().unwrap();
        assert_eq!(heading.next_sibling().unwrap(),resolution_row);
        assert_eq!(resolution_row.parent().unwrap(),sidebar);
        assert_eq!(resolution_row.next_sibling().unwrap(),scan_row);
        let scan_actions=ui.scan.parent().unwrap();
        assert_eq!(ui.cancel_button.parent().unwrap(),scan_actions);
        assert_eq!(scan_actions.parent().unwrap(),sidebar);
        assert_eq!(ui.trim.parent().unwrap().next_sibling().unwrap(),scan_actions);
        assert_eq!(ui.scan.next_sibling().unwrap(),ui.cancel_button.clone().upcast::<gtk::Widget>());
        let output_heading=scan_actions.next_sibling().unwrap().downcast::<gtk::Label>().unwrap();
        assert_eq!(output_heading.text().as_str(),"Ausgabe");
        assert!(output_heading.margin_top()>=10);
        ui.controls();
        assert_eq!(ui.scan_dpi(),None);
        assert!(!ui.scan.is_sensitive());
        ui.apply_scan_resolutions(&[150,300]);
        ui.controls();
        assert_eq!(ui.scan_dpi(),Some(300));
        assert_eq!(ui.output_dpi(),Some(300));
        assert_eq!(ui.settings().dpi,1200);
        let geometry=scanner::parse_geometry(" -l 0..216mm [0]\n -t 0..297mm [0]\n -x 0..216mm [216]\n -y 0..297mm [297]").unwrap();
        ui.apply_scan_geometry(Some(geometry));ui.controls();
        assert!(ui.geometry_ready.get());
        assert!(ui.scan_geometry.get().is_some());
        ui.apply_scan_geometry(None);ui.controls();
        assert!(ui.geometry_ready.get());
        assert!(ui.scan_geometry.get().is_none());
        ui.apply_scan_geometry(Some(geometry));ui.controls();
        ui.apply_scan_resolutions(&[150,300,600,1200,2400,4800]);
        ui.controls();
        assert_eq!(ui.scan_dpi(),Some(1200));
        assert_eq!(ui.output_dpi(),Some(600));
        // Lower scan resolutions cannot be selected until output is lowered.
        assert!(!ui.resolution.set_active_id(Some("300")));
        assert_eq!(ui.scan_dpi(),Some(1200));
        assert!(!ui.storage_resolution.set_active_id(Some("2400")));
        assert!(ui.resolution.set_active_id(Some("4800")));
        ui.controls();
        assert_eq!(ui.scan_dpi(),Some(4800));
        assert!(ui.storage_resolution.set_active_id(Some("4800")));
        ui.preferred_output_dpi.set(4800);
        ui.refresh_scan_resolution_choices();
        assert!(!ui.resolution.set_active_id(Some("1200")));
        assert_eq!(ui.scan_dpi(),Some(4800));
        assert!(ui.storage_resolution.set_active_id(Some("300")));
        ui.preferred_output_dpi.set(300);
        ui.refresh_scan_resolution_choices();
        assert!(ui.resolution.set_active_id(Some("300")));
        ui.controls();
        assert_eq!(ui.output_dpi(),Some(300));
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
        assert!(!ui.resolution.set_active_id(Some("300")));
        assert!(!ui.storage_resolution.set_active_id(Some("1200")));
        assert_eq!(ui.scan_dpi(),Some(1200));
        assert_eq!(ui.trim_label.text().as_str(),"Zusätzlicher Rand (mm)");
        assert_eq!(ui.trim.value(),0.);
        assert!((ui.trim_for_dpi(Some(600))-0.5*600./25.4).abs()<0.0001);
        assert_eq!(ui.trim.adjustment().lower(),0.);
        assert_eq!(ui.trim.adjustment().upper(),5.);
        assert_eq!(ui.trim.digits(),1);
        assert!((ui.trim.adjustment().step_increment()-0.1).abs()<0.0001);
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
        // The cropped preview must show the photo without a colored overlay.
        {
            let mut view=ui.view.borrow_mut();
            view.preview=Some(preview_surface(view.image.as_ref().unwrap()).unwrap());
            view.regions=vec![Region::from_rect(2.,2.,30.,30.)];
        }
        {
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
            view.preview=None;view.regions.clear();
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
        // The save button is now directly below the date, in the same section.
        let date_row=ui.date.parent().unwrap();
        assert_eq!(ui.export_button.parent().unwrap(),date_row.parent().unwrap());
        assert_eq!(date_row.next_sibling().unwrap(),ui.export_button.clone().upcast::<gtk::Widget>());
        // A recognized scanner with a valid cache must be immediately usable.
        // Its identifier is deliberately fictional: probing it would fail.
        let device=scanner::Device{id:"fake:cached-scanner".into(),make:"Example".into(),model:"Cached".into()};
        ui.preferred_output_dpi.set(600);
        ui.scanner_cache.borrow_mut().insert(&device,scanner::Capabilities{
            resolutions:vec![150,300,600,4800],geometry:Some(geometry),geometry_dpi:Some(300)
        });
        ui.receive(Message::Devices(vec![device],false));
        assert!(!ui.busy.get());
        assert_eq!(ui.scan_dpi(),Some(600));
        assert!(ui.scan.is_sensitive());
        assert!(ui.geometry_ready.get());
        assert!(ui.resolution.set_active_id(Some("4800")));
        ui.request_geometry();
        assert!(!ui.busy.get());
        assert!(ui.geometry_ready.get());
        // Verify all four absolute clockwise rotations on a non-square image.
        let colors=[[255,0,0],[0,255,0],[0,0,255],[255,255,0]];
        let rgb=RgbImage::from_fn(40,20,|x,y|image::Rgb(colors[(x>=20) as usize+2*(y>=10) as usize]));
        let surface=preview_surface(&rgb).unwrap();
        let mut r=Region::from_rect(0.,0.,40.,20.);
        for (turn,expected) in [0x00ff0000u32,0x000000ff,0x00ffff00,0x0000ff00].into_iter().enumerate(){
            r.turns=turn as _;
            let mut target=cairo::ImageSurface::create(cairo::Format::Rgb24,200,200).unwrap();
            let cr=cairo::Context::new(&target).unwrap();
            draw_photo(&cr,200,200,&surface,(40,20),&r);
            drop(cr);
            let offset=80*target.stride() as usize+70*4;
            let data=target.data().unwrap();
            assert_eq!(u32::from_ne_bytes(data[offset..offset+4].try_into().unwrap()) & 0x00ffffff,expected);
        }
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
        let details=dust::Details::from_groups(vec![
            (dust::Spot{left:16,top:16,right:16,bottom:16},vec![(16*32+16,[80,90,100],[11,22,33])]),
            (dust::Spot{left:23,top:24,right:23,bottom:24},vec![(24*32+23,[80,90,100],[44,55,66])]),
        ]);
        ui.receive(Message::DustFinished(dust::Outcome{image:corrected,pixels:2,spots:2,details},[
            RgbImage::from_pixel(32,32,image::Rgb([120,130,140])),RgbImage::from_pixel(32,32,image::Rgb([150,160,170]))],[None,None]));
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
        // Each original view uses the same geometry, but selecting one
        // never changes which high-resolution image is saved.
        assert!(ui.compare_buttons[3].is_active());
        let zoom=PhotoViewport{zoom:2.,x:0.,y:0.};ui.viewport.set(zoom);
        for (i,expected) in [0x00505a64u32,0x0078828c,0x0096a0aa].into_iter().enumerate(){
            ui.compare_buttons[i].set_active(true);
            assert!(ui.compare_buttons[i].is_active());
            assert_eq!(ui.viewport.get(),zoom);
            assert_eq!(ui.compare_buttons.iter().filter(|b|b.is_active()).count(),1);
            let mut target=cairo::ImageSurface::create(cairo::Format::Rgb24,200,200).unwrap();
            let cr=cairo::Context::new(&target).unwrap();ui.draw(&cr,200,200);drop(cr);
            let offset=100*target.stride() as usize+100*4;let data=target.data().unwrap();
            assert_eq!(u32::from_ne_bytes(data[offset..offset+4].try_into().unwrap()) & 0x00ffffff,expected);
            assert_eq!(ui.view.borrow().image.as_ref().unwrap().get_pixel(16,16).0,[11,22,33]);
        }
        ui.compare_buttons[3].set_active(true);
        assert_eq!(ui.compare_buttons.iter().filter(|b|b.is_active()).count(),1);
        assert!(ui.compare_buttons[3].is_active());
        let dialog=ui.comparison_dialog().unwrap();
        assert_eq!(dialog.counter.text().as_str(),"2 von 2");
        dialog.toggle.emit_by_name::<()>("clicked",&[]);
        assert_eq!(dialog.toggle.label().as_deref(),Some("Korrektur aktivieren"));
        assert_eq!(ui.view.borrow().image.as_ref().unwrap().get_pixel(23,24).0,[80,90,100]);
        assert_eq!(ui.view.borrow().image.as_ref().unwrap().get_pixel(16,16).0,[11,22,33]);
        dialog.toggle.emit_by_name::<()>("clicked",&[]);
        assert_eq!(ui.view.borrow().image.as_ref().unwrap().get_pixel(23,24).0,[44,55,66]);
        dialog.window.close();
        ui.window.close();
    }
}
