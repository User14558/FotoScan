//! Experimental three-pass dust removal. All coordinates refer to pixel
//! edges in the original scanner image; only confirmed defects are replaced.
use crate::photos::Region;
use image::{Rgb,RgbImage,imageops::FilterType};
use std::{collections::VecDeque,fs::File,io::Write,os::unix::fs::FileExt,sync::{Arc,atomic::{AtomicBool,Ordering}}};

pub const MAX_PIXELS:u64=160_000_000;
pub const MAX_PHOTOS:usize=12;
#[derive(Clone)]
pub struct Frame {
    pub image:Arc<RgbImage>,
    pub regions:Vec<Region>,
}
#[derive(Clone,Copy,Debug)]
struct Affine {
    // Image coordinates at the centre, and vectors to the local half-axes.
    p:[f32;6],
}
impl Affine{
    fn for_region(r:&Region,quarter:usize)->Self{
        let angle=r.angle+quarter as f32*std::f32::consts::FRAC_PI_2;
        let (s,c)=angle.sin_cos();
        let (w,h)=if quarter%2==0{(r.width,r.height)}else{(r.height,r.width)};
        Self{p:[r.cx,r.cy,c*w/2.,s*w/2.,-s*h/2.,c*h/2.]}
    }
    fn map(self,u:f32,v:f32)->(f32,f32){
        (self.p[0]+self.p[2]*u+self.p[4]*v,self.p[1]+self.p[3]*u+self.p[5]*v)
    }
    fn axis_lengths(self)->(f32,f32){
        (self.p[2].hypot(self.p[3])*2.,self.p[4].hypot(self.p[5])*2.)
    }
    fn distinct(self,other:Self,dpi:u32)->bool{
        // A 180° rotation may leave the centre unchanged.
        let sum=[(0.,0.),(-0.65,-0.65),(0.65,-0.65),(-0.65,0.65),(0.65,0.65)]
            .iter().map(|&(u,v)|{let a=self.map(u,v);let b=other.map(u,v);(a.0-b.0).hypot(a.1-b.1)}).sum::<f32>();
        sum/5.>=dpi as f32/25.4
    }
}
#[derive(Clone,Debug)]
struct Match {
    map:Affine,
    offset:[f32;3],
}
#[derive(Clone)]
pub struct Registered{
    pub image:Arc<RgbImage>,
    matches:Vec<Match>,
}
#[derive(Clone,Copy,Debug)]
pub struct Spot{
    pub left:u32,pub top:u32,pub right:u32,pub bottom:u32,
}
pub struct DetailPatch{
    pub before:RgbImage,
    pub after:RgbImage,
    pub mark:(f64,f64,f64,f64),
}
/// Store sparse original and corrected pixels with an explicit component
/// membership. Bounding boxes may overlap; disabling one spot must never
/// revert a neighbouring correction accidentally.
#[derive(Clone,Copy)]
struct PixelChange{
    index:u32,before:[u8;3],after:[u8;3],spot:usize,
}
type PatchPixel=(u32,[u8;3],[u8;3]);
pub struct Details{
    spots:Vec<Spot>,
    changes:Vec<PixelChange>,
    groups:Vec<Vec<usize>>,
    enabled:Vec<bool>,
}
impl Details{
    pub(crate) fn from_groups(patches:Vec<(Spot,Vec<PatchPixel>)>)->Self{
        let mut spots=Vec::new();let mut changes=Vec::new();
        for (spot,pixels) in patches{
            if pixels.is_empty(){continue;}
            let n=spots.len();spots.push(spot);
            changes.extend(pixels.into_iter().map(|(index,before,after)|PixelChange{index,before,after,spot:n}));
        }
        changes.sort_unstable_by_key(|p|p.index);
        changes.dedup_by_key(|p|p.index);
        let mut groups=vec![Vec::new();spots.len()];
        for (i,p) in changes.iter().enumerate(){groups[p.spot].push(i);}
        let enabled=vec![true;spots.len()];
        Self{spots,changes,groups,enabled}
    }
    pub fn len(&self)->usize{self.spots.len()}
    pub fn is_empty(&self)->bool{self.spots.is_empty()}
    pub fn enabled(&self,index:usize)->bool{self.enabled.get(index).copied().unwrap_or(false)}
    pub fn active_count(&self)->usize{self.enabled.iter().filter(|&&b|b).count()}
    pub fn active_pixels(&self)->usize{self.groups.iter().zip(&self.enabled).filter(|(_,on)|**on).map(|(g,_)|g.len()).sum()}
    pub fn toggle(&mut self,img:&mut RgbImage,index:usize)->Option<bool>{
        let active=!*self.enabled.get(index)?;
        let w=img.width();
        if w==0{return None;}
        let group=self.groups.get(index)?;
        if group.iter().any(|&i|self.changes[i].index/w>=img.height()){return None;}
        for &i in group{
            let p=self.changes[i];img.put_pixel(p.index%w,p.index/w,Rgb(if active{p.after}else{p.before}));
        }
        self.enabled[index]=active;Some(active)
    }
    // Recover the unmodified first scan at full resolution without
    // retaining a second in-memory copy of the complete image.
    pub fn original_tile(&self,corrected:&RgbImage,left:u32,top:u32,w:u32,h:u32)->RgbImage{
        let mut tile=image::imageops::crop_imm(corrected,left,top,w,h).to_image();
        let stride=corrected.width();
        for row in 0..h{
            let start=(top+row)*stride+left;let end=start+w;
            let i=self.changes.partition_point(|p|p.index<start);
            for change in &self.changes[i..]{
                if change.index>=end{break;}
                tile.put_pixel(change.index-start,row,Rgb(change.before));
            }
        }
        tile
    }
    pub fn patch(&self,corrected:&RgbImage,index:usize)->Option<DetailPatch>{
        let spot=*self.spots.get(index)?;
        let (w,h)=(160.min(corrected.width()),160.min(corrected.height()));
        if w==0||h==0{return None;}
        let (x,y)=(spot.left+(spot.right-spot.left)/2,spot.top+(spot.bottom-spot.top)/2);
        let l=x.saturating_sub(w/2).min(corrected.width()-w);
        let t=y.saturating_sub(h/2).min(corrected.height()-h);
        let after=image::imageops::crop_imm(corrected,l,t,w,h).to_image();
        let mut before=after.clone();
        let stride=corrected.width();
        for row in 0..h{
            let start=(t+row)*stride+l;
            let end=start+w;
            let i=self.changes.partition_point(|p|p.index<start);
            for change in &self.changes[i..]{
                if change.index>=end{break;}
                before.put_pixel(change.index-start,row,Rgb(change.before));
            }
        }
        // Display the full corrected component, with a small margin. For
        // very small grains retain a visible 16-pixel marker.
        let (cx,cy)=((spot.left as f64+spot.right as f64+1.)/2.-l as f64,
            (spot.top as f64+spot.bottom as f64+1.)/2.-t as f64);
        let (mw,mh)=(((spot.right-spot.left+1) as f64+6.).max(16.),
            ((spot.bottom-spot.top+1) as f64+6.).max(16.));
        let (x1,y1)=((cx-mw/2.).max(0.5),(cy-mh/2.).max(0.5));
        let (x2,y2)=((cx+mw/2.).min(w as f64-0.5),(cy+mh/2.).min(h as f64-0.5));
        Some(DetailPatch{before,after,mark:(x1,y1,(x2-x1).max(0.),(y2-y1).max(0.))})
    }
}
pub struct Outcome{
    pub image:RgbImage,
    pub pixels:usize,
    pub spots:usize,
    pub details:Details,
}
fn check_cancel(cancel:&AtomicBool)->Result<(),String>{
    if cancel.load(Ordering::Acquire){Err("Dreifachscan abgebrochen.".into())}else{Ok(())}
}
pub fn validate_frame(frame:&Frame)->Result<(),String>{
    let (w,h)=frame.image.dimensions();
    if w as u64*h as u64>MAX_PIXELS{return Err("Dreifachscan: Scanfläche zu groß. Bitte das Foto weiter oben auflegen oder eine niedrigere Scanauflösung wählen.".into());}
    if frame.regions.is_empty(){return Err("Dreifachscan: Kein Foto erkannt. Bitte die Fotos mit Abstand vom Rand auflegen.".into());}
    if frame.regions.len()>MAX_PHOTOS{return Err("Dreifachscan unterstützt zunächst höchstens 12 Fotos pro Scan.".into());}
    Ok(())
}
fn sample(img:&RgbImage,x:f32,y:f32)->Option<[f32;3]>{
    let (x,y)=(x-0.5,y-0.5);
    let (w,h)=img.dimensions();
    if !x.is_finite()||!y.is_finite()||x<0.||y<0.||x>w as f32-1.||y>h as f32-1.{return None;}
    let (x0,y0)=(x.floor() as u32,y.floor() as u32);
    let (x1,y1)=((x0+1).min(w-1),(y0+1).min(h-1));
    let (fx,fy)=(x-x0 as f32,y-y0 as f32);
    let (a,b,c,d)=(img.get_pixel(x0,y0).0,img.get_pixel(x1,y0).0,img.get_pixel(x0,y1).0,img.get_pixel(x1,y1).0);
    Some(std::array::from_fn(|k|(a[k] as f32*(1.-fx)+b[k] as f32*fx)*(1.-fy)+(c[k] as f32*(1.-fx)+d[k] as f32*fx)*fy))
}
fn gray(p:[f32;3])->f32{p[0]*0.299+p[1]*0.587+p[2]*0.114}
fn distance(a:[f32;3],b:[f32;3])->f32{
    (a[0]-b[0]).abs().max((a[1]-b[1]).abs()).max((a[2]-b[2]).abs())
}
struct Level<'a>{image:&'a RgbImage,sx:f32,sy:f32}
impl<'a> Level<'a>{
    fn new(image:&'a RgbImage,original:&RgbImage)->Self{
        Self{image,sx:image.width() as f32/original.width() as f32,sy:image.height() as f32/original.height() as f32}
    }
    fn at(&self,p:(f32,f32))->Option<[f32;3]>{sample(self.image,p.0*self.sx,p.1*self.sy)}
}
fn small_image(img:&RgbImage)->RgbImage{
    let scale=(1600./img.width().max(img.height()) as f32).min(1.);
    image::imageops::resize(img,(img.width() as f32*scale).round().max(1.) as u32,
        (img.height() as f32*scale).round().max(1.) as u32,FilterType::Triangle)
}
#[derive(Clone,Copy)]
struct Point{u:f32,v:f32,rgb:[f32;3]}
fn points(level:&Level,reference:Affine,n:usize)->Vec<Point>{
    let mut out=Vec::with_capacity(n*n);
    for j in 0..n{for i in 0..n{
        // Slight deterministic jitter avoids repeatedly sampling a regular
        // pattern; the outer edge is not reliable for registration.
        let u=1.66*((i as f32+0.35+0.3*((j*13+i*7)%11) as f32/10.)/n as f32-0.5);
        let v=1.66*((j as f32+0.35+0.3*((j*3+i*11)%13) as f32/12.)/n as f32-0.5);
        if let Some(rgb)=level.at(reference.map(u,v)){out.push(Point{u,v,rgb});}
    }}
    out
}
fn score(points:&[Point],target:&Level,map:Affine)->f32{
    // Robust weighted Pearson correlation. A few dark dust grains must
    // not pull the geometric registration toward their own positions.
    let mut pairs=Vec::with_capacity(points.len());
    let (mut sx,mut sy,mut xx,mut yy,mut xy)=(0f64,0f64,0f64,0f64,0f64);
    for p in points{
        if let Some(b)=target.at(map.map(p.u,p.v)){
            let a=gray(p.rgb) as f64;let b=gray(b) as f64;
            pairs.push((a,b));sx+=a;sy+=b;xx+=a*a;yy+=b*b;xy+=a*b;
        }
    }
    let n=pairs.len();
    if n<64||n*100<points.len()*98{return -1.;}
    let nn=n as f64;let vx=xx-sx*sx/nn;let vy=yy-sy*sy/nn;
    if vx<nn*16.||vy<nn*16.{return -1.;}
    let gain=((xy-sx*sy/nn)/vy).clamp(0.7,1.3);
    let offset=(sx-gain*sy)/nn;
    let (mut weight,mut ax,mut ay,mut axx,mut ayy,mut axy)=(0f64,0f64,0f64,0f64,0f64,0f64);
    for (a,b) in pairs{
        let error=(a-gain*b-offset).abs();
        let w=(8./error.max(8.)).powi(2);
        weight+=w;ax+=w*a;ay+=w*b;axx+=w*a*a;ayy+=w*b*b;axy+=w*a*b;
    }
    if weight<nn*0.25{return -1.;}
    let vx=axx-ax*ax/weight;let vy=ayy-ay*ay/weight;
    if vx<weight*16.||vy<weight*16.{return -1.;}
    // Penalize excluding large portions of an unrelated image.
    ((axy-ax*ay/weight)/(vx*vy).sqrt()-0.08*(1.-weight/nn)) as f32
}
fn optimize(points:&[Point],target:&Level,mut map:Affine,initial:Affine,steps:&[f32],cancel:&AtomicBool)->Result<(Affine,f32),String>{
    let mut best=score(points,target,map);
    let (w,h)=initial.axis_lengths();
    let limit=(w.min(h)*0.065).max(6.);
    for &step in steps{
        for _ in 0..6{
            check_cancel(cancel)?;
            let previous=best;
            for k in 0..6{
                let base=map;
                for direction in [-1.,1.]{
                    let mut candidate=base;candidate.p[k]+=step*direction;
                    if (candidate.p[k]-initial.p[k]).abs()>limit{continue;}
                    let value=score(points,target,candidate);
                    if value>best+0.0000001{best=value;map=candidate;}
                }
            }
            if best-previous<0.0000001{break;}
        }
    }
    Ok((map,best))
}
fn median(mut v:Vec<f32>)->f32{
    v.sort_unstable_by(f32::total_cmp);v[v.len()/2]
}
fn photometric(points:&[Point],target:&Level,map:Affine)->Option<[f32;3]>{
    let pairs:Vec<_>=points.iter().filter_map(|p|target.at(map.map(p.u,p.v)).map(|rgb|(p.rgb,rgb))).collect();
    if pairs.len()<64||pairs.len()*100<points.len()*98{return None;}
    let offset=std::array::from_fn(|k|median(pairs.iter().map(|(a,b)|a[k]-b[k]).collect()));
    if offset.iter().any(|v|v.abs()>18.){return None;}
    let mut valid=0;
    let mut residuals=Vec::with_capacity(pairs.len());
    for (a,b) in pairs{
        let d=distance(a,std::array::from_fn(|k|(b[k]+offset[k]).clamp(0.,255.)));
        if d<=18. {valid+=1;}residuals.push(d);
    }
    if valid*100<residuals.len()*80||median(residuals)>8.{return None;}
    Some(offset)
}
pub fn register(reference:&Frame,target:Frame,dpi:u32,previous:Option<&Registered>,cancel:&AtomicBool,
    progress:impl Fn(f64))->Result<Registered,String>{
    validate_frame(reference)?;validate_frame(&target)?;
    let count=reference.regions.len();
    if target.regions.len()!=count{return Err(format!("Dreifachscan: {count} Foto(s) im ersten Scan, {} im neuen Scan. Bitte Positionen und Erkennung prüfen, dann erneut scannen.",target.regions.len()));}
    // Automatic termination can produce a different number of rows for
    // each position. The width and the scanner coordinate origin stay
    // identical, and registration uses the actual height of each image.
    if reference.image.width()!=target.image.width(){return Err("Dreifachscan: Scanbreiten stimmen nicht überein.".into());}
    let ref_small=small_image(&reference.image);let target_small=small_image(&target.image);
    let low_ref=Level::new(&ref_small,&reference.image);let low_target=Level::new(&target_small,&target.image);
    let high_ref=Level::new(&reference.image,&reference.image);let high_target=Level::new(&target.image,&target.image);
    let factor=1./low_target.sx.min(low_target.sy);
    let mut matches=Vec::with_capacity(count);
    let mut used=vec![false;count];
    for (index,r) in reference.regions.iter().enumerate(){
        check_cancel(cancel)?;
        let base=Affine::for_region(r,0);
        let pts=points(&low_ref,base,25);
        let mut candidates=Vec::new();
        for (j,other) in target.regions.iter().enumerate(){
            // Rank all candidates, including already assigned ones, to
            // reject ambiguous or many-to-one matches instead of guessing.
            let mut best:Option<(Affine,f32,Affine)>=None;
            for q in 0..4{
                let initial=Affine::for_region(other,q);
                let (w,h)=initial.axis_lengths();
                if (w/r.width-1.).abs()>0.15||(h/r.height-1.).abs()>0.15{continue;}
                let raw=score(&pts,&low_target,initial);
                if raw<0.40{continue;}
                let steps=[4.*factor,2.*factor,factor,0.5*factor,0.25*factor];
                let (map,quality)=optimize(&pts,&low_target,initial,initial,&steps,cancel)?;
                if best.as_ref().map_or(true,|b|quality>b.1){best=Some((map,quality,initial));}
            }
            if let Some(best)=best{candidates.push((j,best));}
        }
        candidates.sort_by(|a,b|b.1.1.total_cmp(&a.1.1));
        let Some(&(j,(map,quality,initial)))=candidates.first()else{
            return Err(format!("Dreifachscan: Foto {} nicht sicher zugeordnet. Bitte erneut positionieren und scannen.",index+1));
        };
        if quality<0.86||used[j]||candidates.get(1).is_some_and(|c|quality-c.1.1<0.025){
            return Err(format!("Dreifachscan: Zuordnung von Foto {} mehrdeutig. Bitte Fotos mit unterschiedlichen Motiven und gutem Abstand erneut scannen.",index+1));
        }
        let fine=points(&high_ref,base,53);
        let (map,quality)=optimize(&fine,&high_target,map,initial,&[4.,2.,1.,0.5,0.25,0.125],cancel)?;
        // Validate on a different sampling grid to avoid overfitting the
        // optimization samples. Reject uncertain registration entirely.
        let validation=points(&high_ref,base,67);
        let validation_quality=score(&validation,&high_target,map);
        let offset=photometric(&validation,&high_target,map);
        if quality<0.94||validation_quality<0.94||offset.is_none(){
            return Err(format!("Dreifachscan: Foto {} konnte nicht genau genug ausgerichtet werden. Bitte erneut scannen.",index+1));
        }
        if !map.distinct(base,dpi)||previous.is_some_and(|p|!map.distinct(p.matches[index].map,dpi)){
            return Err(format!("Dreifachscan: Foto {} wurde nicht ausreichend verschoben. Bitte jedes Foto um etwa 5–10 mm versetzen.",index+1));
        }
        used[j]=true;
        matches.push(Match{map,offset:offset.unwrap()});
        progress((index+1) as f64/count as f64);
    }
    Ok(Registered{image:target.image,matches})
}
fn aligned(img:&RgbImage,m:&Match,u:f32,v:f32)->Option<[f32;3]>{
    let (x,y)=m.map.map(u,v);
    sample(img,x,y).map(|p|std::array::from_fn(|k|(p[k]+m.offset[k]).clamp(0.,255.)))
}
/// Anonymous lossless backing storage for an original comparison scan.
    /// Automatic cleanup on drop; nothing is written to the output folder.
    pub struct InspectionSource{
        file:File,width:u32,height:u32,reference:Region,map:Affine,
    }
    impl InspectionSource{
        pub fn new(reference:&Frame,target:&Registered,cancel:&AtomicBool)->Result<Self,String>{
            let r=reference.regions.first().ok_or("Referenzfoto fehlt.")?.clone();
            let m=target.matches.first().ok_or("Fotozuordnung fehlt.")?;
            // Arch-based systems may mount /tmp in RAM. Prefer the user
            // cache directory so large original scans can actually spill to disk.
            let cache=std::env::var_os("XDG_CACHE_HOME").map(std::path::PathBuf::from).filter(|p|p.is_absolute())
                .or_else(||std::env::var_os("HOME").map(|p|std::path::PathBuf::from(p).join(".cache")));
            let mut file=if let Some(cache)=cache{
                let dir=cache.join("FotoScan");std::fs::create_dir_all(&dir).map_err(|e|format!("Vergleichsscan: {e}"))?;
                tempfile::tempfile_in(dir)
            }else{tempfile::tempfile()}.map_err(|e|format!("Vergleichsscan: {e}"))?;
            for chunk in target.image.as_raw().chunks(4*1024*1024){
                check_cancel(cancel)?;
                file.write_all(chunk).map_err(|e|format!("Vergleichsscan: {e}"))?;
            }
            Ok(Self{file,width:target.image.width(),height:target.image.height(),reference:r,map:m.map})
        }
        // Map first-scan coordinates into the actual original comparison
        // scan, including any independently measured rotation and scale.
        fn map_pixel(&self,x:f32,y:f32)->(f32,f32){
            let r=&self.reference;let (s,c)=r.angle.sin_cos();
            let (dx,dy)=(x-r.cx,y-r.cy);
            self.map.map((c*dx+s*dy)*2./r.width,(-s*dx+c*dy)*2./r.height)
        }
        pub fn tile(&self,left:u32,top:u32,w:u32,h:u32)->Result<RgbImage,String>{
            if w==0||h==0{return Err("Leerer Vorschauausschnitt.".into());}
            let corners=[(left as f32,top as f32),((left+w) as f32,top as f32),
                (left as f32,(top+h) as f32),((left+w) as f32,(top+h) as f32)]
                .map(|(x,y)|self.map_pixel(x,y));
            let x0=(corners.iter().map(|p|p.0).fold(f32::INFINITY,f32::min).floor()-2.).clamp(0.,self.width as f32) as u32;
            let y0=(corners.iter().map(|p|p.1).fold(f32::INFINITY,f32::min).floor()-2.).clamp(0.,self.height as f32) as u32;
            let x1=(corners.iter().map(|p|p.0).fold(f32::NEG_INFINITY,f32::max).ceil()+2.).clamp(0.,self.width as f32) as u32;
            let y1=(corners.iter().map(|p|p.1).fold(f32::NEG_INFINITY,f32::max).ceil()+2.).clamp(0.,self.height as f32) as u32;
            let mut output=RgbImage::from_pixel(w,h,Rgb([255;3]));
            if x1<=x0||y1<=y0{return Ok(output);}
            let (tw,th)=(x1-x0,y1-y0);
            let len=tw as usize*th as usize*3;
            // Do not allow pathological affine mappings to allocate a
            // complete scan during a high-resolution canvas redraw.
            if len>96_000_000{return Err("Vergleichsausschnitt zu groß.".into());}
            let mut raw=vec![0u8;len];let stride=tw as usize*3;
            for y in 0..th{
                let i=y as usize*stride;
                let offset=((y0+y) as u64*self.width as u64+x0 as u64)*3;
                self.file.read_exact_at(&mut raw[i..i+stride],offset).map_err(|e|e.to_string())?;
            }
            let tile=RgbImage::from_raw(tw,th,raw).ok_or("Vergleichsausschnitt konnte nicht gelesen werden.")?;
            for y in 0..h{for x in 0..w{
                let (sx,sy)=self.map_pixel((left+x) as f32+0.5,(top+y) as f32+0.5);
                if let Some(rgb)=sample(&tile,sx-x0 as f32,sy-y0 as f32){
                    output.put_pixel(x,y,Rgb(rgb.map(|v|v.round().clamp(0.,255.) as u8)));
                }
            }}
            Ok(output)
        }
    }
/// Small inspection preview in exactly the first scan's coordinate system.
    /// The optional original-resolution inspection source is disk-backed.
    pub fn aligned_preview(reference:&Frame,target:&Registered,cancel:&AtomicBool)->Result<RgbImage,String>{
        let r=reference.regions.first().ok_or("Referenzfoto fehlt.")?;
        let m=target.matches.first().ok_or("Fotozuordnung fehlt.")?;
        let width=reference.image.width();let height=reference.image.height();
        let scale=(1800./width.max(height) as f32).min(1.);
        let w=(width as f32*scale).round().max(1.) as u32;
        let h=(height as f32*scale).round().max(1.) as u32;
        let (sin,cos)=r.angle.sin_cos();
        // Pre-filter large scans for the screen rather than sampling high
        // frequency sensor noise. This does not modify the source scans.
        let small=image::imageops::resize(target.image.as_ref(),(target.image.width() as f32*scale).round().max(1.) as u32,
            (target.image.height() as f32*scale).round().max(1.) as u32,FilterType::Triangle);
        let sx=small.width() as f32/target.image.width() as f32;
        let sy=small.height() as f32/target.image.height() as f32;
        let mut preview=RgbImage::from_pixel(w,h,Rgb([255;3]));
        for y in 0..h{
            if y%32==0{check_cancel(cancel)?;}
            for x in 0..w{
                let dx=(x as f32+0.5)*width as f32/w as f32-r.cx;
                let dy=(y as f32+0.5)*height as f32/h as f32-r.cy;
                let u=(cos*dx+sin*dy)*2./r.width;
                let v=(-sin*dx+cos*dy)*2./r.height;
                let (tx,ty)=m.map.map(u,v);
                if let Some(rgb)=sample(&small,tx*sx,ty*sy){
                    preview.put_pixel(x,y,Rgb(rgb.map(|p|p.round().clamp(0.,255.) as u8)));
                }
            }
        }
        Ok(preview)
    }
fn needs_replacement(a:[f32;3],b:[f32;3],c:[f32;3])->bool{
    let agreement=distance(b,c);
    // Both independent scans must agree closely and differ substantially
    // from the reference. Never "repair" an ambiguous pixel.
    agreement<=9.&&distance(a,b)>=22.&&distance(a,c)>=22.
        &&distance(a,b).min(distance(a,c))>=agreement*2.5+10.
}
struct Bounds{x:u32,y:u32,w:usize,h:usize}
fn bounds(r:&Region,img:&RgbImage)->Bounds{
    let corners=r.corners();
    let l=corners.iter().map(|p|p.0).fold(f32::INFINITY,f32::min).floor().clamp(0.,img.width() as f32) as u32;
    let t=corners.iter().map(|p|p.1).fold(f32::INFINITY,f32::min).floor().clamp(0.,img.height() as f32) as u32;
    let rr=corners.iter().map(|p|p.0).fold(f32::NEG_INFINITY,f32::max).ceil().clamp(0.,img.width() as f32) as u32;
    let bb=corners.iter().map(|p|p.1).fold(f32::NEG_INFINITY,f32::max).ceil().clamp(0.,img.height() as f32) as u32;
    Bounds{x:l,y:t,w:rr.saturating_sub(l) as usize,h:bb.saturating_sub(t) as usize}
}
// Fit only the clean surrounding pixels; never use the suspected dust
// itself to estimate a local translation or colour offset.
fn local_match(img:&RgbImage,base:&Match,ring:&[Point])->Option<Match>{
    if ring.len()<12{return None;}
    let fit=|dx:f32,dy:f32|->Option<(f32,Match)>{
        let mut m=base.clone();m.map.p[0]+=dx;m.map.p[1]+=dy;
        let pairs:Vec<_>=ring.iter().filter_map(|p|aligned(img,&m,p.u,p.v).map(|rgb|(p.rgb,rgb))).collect();
        if pairs.len()*100<ring.len()*95{return None;}
        let delta:[f32;3]=std::array::from_fn(|k|median(pairs.iter().map(|(a,b)|a[k]-b[k]).collect()));
        if delta.iter().any(|d|d.abs()>8.){return None;}
        for k in 0..3{m.offset[k]+=delta[k];}
        let mut errors:Vec<f32>=pairs.iter().map(|(a,b)|distance(*a,std::array::from_fn(|k|(b[k]+delta[k]).clamp(0.,255.)))).collect();
        errors.sort_unstable_by(f32::total_cmp);
        let n=errors.len()*9/10;
        // A small displacement penalty prefers the global map on a flat
        // area, where a local shift cannot be measured reliably.
        let cost=errors[..n].iter().sum::<f32>()/n as f32+0.7*dx.hypot(dy);
        if errors[errors.len()*85/100]>12.{return None;}
        Some((cost,m))
    };
    let mut best=fit(0.,0.);
    let mut shift=(0.,0.);
    for step in [0.5_f32,0.25]{
        let center=shift;
        for dy in [-step,0.,step]{for dx in [-step,0.,step]{
            let (x,y)=(center.0+dx,center.1+dy);
            if x.abs()>0.75||y.abs()>0.75{continue;}
            if let Some(candidate)=fit(x,y){
                if best.as_ref().is_none_or(|b|candidate.0+0.15<b.0){
                    best=Some(candidate);shift=(x,y);
                }
            }
        }}
    }
    best.map(|(_,m)|m)
}
fn consensus(second:&Registered,m2:&Match,third:&Registered,m3:&Match,u:f32,v:f32)->Option<([f32;3],f32)>{
    let b=aligned(&second.image,m2,u,v)?;
    let c=aligned(&third.image,m3,u,v)?;
    Some((std::array::from_fn(|k|(b[k]+c[k])*0.5),distance(b,c)))
}
fn residual(a:[f32;3],b:[f32;3])->[f32;3]{std::array::from_fn(|k|b[k]-a[k])}
fn dot(a:[f32;3],b:[f32;3])->f32{a.iter().zip(b).map(|(x,y)|x*y).sum()}
fn strong_edge(img:&RgbImage,m:&Match,u:f32,v:f32,du:f32,dv:f32)->bool{
    for (x,y) in [(du,0.),(0.,dv)]{
        match (aligned(img,m,u-x,v-y),aligned(img,m,u+x,v+y)){
            (Some(a),Some(b)) if distance(a,b)<=24.=>{},
            _=>return true,
        }
    }
    false
}
pub fn correct(reference:&Frame,second:&Registered,third:&Registered,dpi:u32,cancel:&AtomicBool,
    progress:impl Fn(f64))->Result<Outcome,String>{
    check_cancel(cancel)?;
    let mut output=(*reference.image).clone();
    let mut patches=Vec::new();
    let count=reference.regions.len();
    // Dust grains, not larger defects or real image structures. The
    // maximum component width/height is 0.8 mm in the original photo.
    let max_side=(0.8*dpi as f32/25.4).ceil().max(3.) as usize;
    let max_area=max_side*max_side;
    let guard=(0.2*dpi as f32/25.4).max(3.);
    let feather=(0.045*dpi as f32/25.4).round().clamp(1.,3.) as usize;
    let edge_radius=(0.06*dpi as f32/25.4).round().clamp(1.,4.) as f32;
    let ring_pad=(0.10*dpi as f32/25.4).round().clamp(2.,6.) as usize;
    for (index,r) in reference.regions.iter().enumerate(){
        check_cancel(cancel)?;
        let (m2,m3)=(&second.matches[index],&third.matches[index]);
        let b=bounds(r,&reference.image);
        if b.w==0||b.h==0{continue;}
        let (s,c)=r.angle.sin_cos();
        let local=|x:u32,y:u32|{
            let dx=x as f32+0.5-r.cx;let dy=y as f32+0.5-r.cy;
            ((c*dx+s*dy)*2./r.width,(-s*dx+c*dy)*2./r.height)
        };
        let (umax,vmax)=(1.-2.*guard/r.width,1.-2.*guard/r.height);
        let mut mask=vec![0u8;b.w*b.h];
        for yy in 0..b.h{
            if yy%32==0{check_cancel(cancel)?;progress((index as f64+0.72*yy as f64/b.h as f64)/count as f64);}
            let y=b.y+yy as u32;
            for xx in 0..b.w{
                let x=b.x+xx as u32;
                let (u,v)=local(x,y);
                if u.abs()>umax||v.abs()>vmax{continue;}
                let a=reference.image.get_pixel(x,y).0.map(|v|v as f32);
                if let (Some(p2),Some(p3))=(aligned(&second.image,m2,u,v),aligned(&third.image,m3,u,v)){
                    if needs_replacement(a,p2,p3){mask[yy*b.w+xx]=1;}
                }
            }
        }
        // Connected components prevent patching broad differences caused
        // by registration, exposure, or changes in the original.
        let mut queue=VecDeque::new();let mut component=Vec::new();
        for start in 0..mask.len(){
            if start%(b.w*32).max(1)==0{check_cancel(cancel)?;progress((index as f64+0.72+0.28*start as f64/mask.len() as f64)/count as f64);}
            if mask[start]!=1{continue;}
            queue.push_back(start);mask[start]=2;component.clear();
            let (mut minx,mut miny,mut maxx,mut maxy)=(b.w,b.h,0,0);
            let mut size=0usize;
            while let Some(i)=queue.pop_front(){
                size+=1;if size%4096==0{check_cancel(cancel)?;}
                if size<=max_area{component.push(i);}
                let (x,y)=(i%b.w,i/b.w);
                minx=minx.min(x);maxx=maxx.max(x);miny=miny.min(y);maxy=maxy.max(y);
                for yy in y.saturating_sub(1)..=(y+1).min(b.h-1){
                    for xx in x.saturating_sub(1)..=(x+1).min(b.w-1){
                        let j=yy*b.w+xx;if mask[j]==1{mask[j]=2;queue.push_back(j);}
                    }
                }
            }
            if size>max_area||maxx-minx+1>max_side||maxy-miny+1>max_side{continue;}
            // Sample two complete surrounding rings. A mostly flat area
            // remains in the global registration; small measurable local
            // shifts are refined independently for the two other scans.
            let mut ring=Vec::new();
            for pad in [ring_pad,ring_pad*2]{
                if minx<pad||miny<pad||maxx+pad>=b.w||maxy+pad>=b.h{continue;}
                let (l,t,rr,bb)=(minx-pad,miny-pad,maxx+pad,maxy+pad);
                let step=((rr-l).max(bb-t)/12).max(1);
                let mut probe=|xx:usize,yy:usize|{
                    if mask[yy*b.w+xx]!=0{return;}
                    let (x,y)=(b.x+xx as u32,b.y+yy as u32);
                    let (u,v)=local(x,y);
                    if u.abs()>umax||v.abs()>vmax{return;}
                    ring.push(Point{u,v,rgb:reference.image.get_pixel(x,y).0.map(|v|v as f32)});
                };
                for xx in (l..=rr).step_by(step){probe(xx,t);probe(xx,bb);}
                for yy in (t+1..bb).step_by(step){probe(l,yy);probe(rr,yy);}
            }
            let (Some(local2),Some(local3))=(local_match(&second.image,m2,&ring),local_match(&third.image,m3,&ring))else{continue;};
            // Both clean scans and the first scan must agree in the
            // surroundings, not merely on the pixels selected as dust.
            if ring.iter().filter(|p|consensus(second,&local2,third,&local3,p.u,p.v)
                .is_some_and(|(rgb,d)|d<=9.&&distance(p.rgb,rgb)<=12.)).count()*100<ring.len()*90{continue;}
            let edge_u=2.*edge_radius/r.width;let edge_v=2.*edge_radius/r.height;
            // Test the other scans, not the reference where the dust itself
            // creates a gradient. Protect a real edge even if the global
            // misregistration produced only a few isolated outlier pixels.
            if component.iter().any(|&i|{
                let (u,v)=local(b.x+(i%b.w) as u32,b.y+(i/b.w) as u32);
                strong_edge(&second.image,&local2,u,v,edge_u,edge_v)||strong_edge(&third.image,&local3,u,v,edge_u,edge_v)
            }){continue;}
            let mut direction=[0.;3];let mut confirmed=0usize;
            for &i in &component{
                let (x,y)=(b.x+(i%b.w) as u32,b.y+(i/b.w) as u32);
                let (u,v)=local(x,y);let original=reference.image.get_pixel(x,y).0.map(|v|v as f32);
                let (Some(a),Some(c))=(aligned(&second.image,&local2,u,v),aligned(&third.image,&local3,u,v))else{continue;};
                if needs_replacement(original,a,c){
                    confirmed+=1;let d=residual(original,std::array::from_fn(|k|(a[k]+c[k])*0.5));
                    for k in 0..3{direction[k]+=d[k];}
                }
            }
            if confirmed*100<component.len()*80||dot(direction,direction)<1.{continue;}
            // The core and a narrow, physically scaled feather are staged
            // as one patch. Never claim pixels belonging to another spot.
            let (l,t,rr,bb)=(minx.saturating_sub(feather+1),miny.saturating_sub(feather+1),
                (maxx+feather+1).min(b.w-1),(maxy+feather+1).min(b.h-1));
            let (pw,ph)=(rr-l+1,bb-t+1);
            let mut distance_to_core=vec![usize::MAX;pw*ph];
            for &i in &component{
                let (x,y)=(i%b.w,i/b.w);
                for yy in y.saturating_sub(feather).max(t)..=(y+feather).min(bb){
                    for xx in x.saturating_sub(feather).max(l)..=(x+feather).min(rr){
                        let j=(yy-t)*pw+xx-l;
                        distance_to_core[j]=distance_to_core[j].min(x.abs_diff(xx).max(y.abs_diff(yy)));
                    }
                }
            }
            let mut proposal=vec![None::<[u8;3]>;pw*ph];
            let mut original_values=Vec::with_capacity(pw*ph);let mut clean_values=Vec::with_capacity(pw*ph);
            for yy in t..=bb{
                for xx in l..=rr{
                    let (x,y)=(b.x+xx as u32,b.y+yy as u32);
                    let original=reference.image.get_pixel(x,y).0;
                    let a=original.map(|v|v as f32);
                    let (u,v)=local(x,y);
                    let clean=consensus(second,&local2,third,&local3,u,v);
                    original_values.push(original);clean_values.push(clean.map(|p|p.0));
                    let j=(yy-t)*pw+xx-l;let d=distance_to_core[j];
                    if d>feather||u.abs()>umax||v.abs()>vmax||(d>0&&mask[yy*b.w+xx]!=0){continue;}
                    let Some((rgb,agree))=clean else{continue;};
                    let delta=residual(a,rgb);
                    let difference=distance(a,rgb);
                    if agree>8.||difference<8.||dot(delta,direction)<=0.{continue;}
                    if d>0&&(strong_edge(&second.image,&local2,u,v,edge_u,edge_v)||strong_edge(&third.image,&local3,u,v,edge_u,edge_v)){continue;}
                    // No Lanczos ringing or hard substitution of a single
                    // comparison scan. Average the two independent aligned
                    // values, fading weak residuals and fringe pixels.
                    let alpha=if d==0{((difference-10.)/26.).clamp(0.,1.)}
                        else{((difference-8.)/20.).clamp(0.,1.)*(1.-d as f32/(feather+1) as f32)};
                    let value=std::array::from_fn(|k|(a[k]+alpha*delta[k]).round().clamp(0.,255.) as u8);
                    if value!=original{proposal[j]=Some(value);}
                }
            }
            // Validate actual output gradients against the two clean images.
            // If an artificial new seam/contrast spike is introduced, reject
            // the entire component rather than committing a partial repair.
            let mut valid=true;
            let mut improvement=0.;
            for j in 0..proposal.len(){
                let Some(value)=proposal[j]else{continue;};
                let Some(clean)=clean_values[j]else{valid=false;break;};
                let before=original_values[j].map(|v|v as f32);let after=value.map(|v|v as f32);
                improvement+=distance(before,clean)-distance(after,clean);
                let (xx,yy)=(j%pw,j/pw);
                for (nx,ny) in [(xx.saturating_sub(1),yy),((xx+1).min(pw-1),yy),(xx,yy.saturating_sub(1)),(xx,(yy+1).min(ph-1))]{
                    let k=ny*pw+nx;
                    let Some(other_clean)=clean_values[k]else{valid=false;break;};
                    let other_before=original_values[k].map(|v|v as f32);
                    let other_after=proposal[k].unwrap_or(original_values[k]).map(|v|v as f32);
                    let expected=residual(clean,other_clean);
                    let old_err=distance(residual(before,other_before),expected);
                    let new_err=distance(residual(after,other_after),expected);
                    if new_err>14.&&new_err>old_err+2.{valid=false;break;}
                    if distance(after,other_after)>distance(before,other_before)+6.
                        &&distance(after,other_after)>distance(clean,other_clean)+12.{valid=false;break;}
                }
                if !valid{break;}
            }
            if !valid||improvement<=0.{continue;}
            let mut spot:Option<Spot>=None;let mut pixels=Vec::new();
            for (j,value) in proposal.into_iter().enumerate(){
                let Some(value)=value else{continue;};
                let (xx,yy)=(l+j%pw,t+j/pw);let (x,y)=(b.x+xx as u32,b.y+yy as u32);
                let original=original_values[j];output.put_pixel(x,y,Rgb(value));
                mask[yy*b.w+xx]=3;pixels.push((y*reference.image.width()+x,original,value));
                if let Some(s)=spot.as_mut(){
                    s.left=s.left.min(x);s.right=s.right.max(x);
                    s.top=s.top.min(y);s.bottom=s.bottom.max(y);
                }else{spot=Some(Spot{left:x,top:y,right:x,bottom:y});}
            }
            if let Some(spot)=spot{patches.push((spot,pixels));}
        }
        progress((index+1) as f64/count as f64);
    }
    check_cancel(cancel)?;
    let details=Details::from_groups(patches);
    Ok(Outcome{image:output,pixels:details.changes.len(),spots:details.len(),details})
}

#[cfg(test)]
mod tests{
    use super::*;
    fn photo(x:u32,y:u32)->Rgb<u8>{
        // Detailed smooth content with different features in X and Y.
        let (x,y)=(x as f32,y as f32);
        let r=(128.+42.*(x/19.).sin()+35.*((y+x)/37.).cos()).round() as u8;
        let g=(122.+55.*(y/23.).sin()+34.*((2.*x-y)/41.).cos()).round() as u8;
        let b=(140.+53.*((x+y)/29.).sin()+30.*(y/11.).cos()).round() as u8;
        Rgb([r,g,b])
    }
    fn frame(dx:u32,dy:u32,dust:(u32,u32))->Frame{
        let r=Region::from_rect(dx as f32,dy as f32,(dx+200) as f32,(dy+150) as f32);
        let mut img=RgbImage::from_pixel(360,270,Rgb([248;3]));
        for y in 0..150{for x in 0..200{img.put_pixel(dx+x,dy+y,photo(x,y));}}
        for y in dust.1..dust.1+3{for x in dust.0..dust.0+3{img.put_pixel(dx+x,dy+y,Rgb([0;3]));}}
        Frame{image:Arc::new(img),regions:vec![r]}
    }
    #[test]
    fn three_scans_patch_only_reference_dust(){
        let cancel=AtomicBool::new(false);
        let first=frame(30,40,(70,65));
        let second=register(&first,frame(68,45,(25,20)),600,None,&cancel,|_|{}).unwrap();
        let third=register(&first,frame(45,76,(150,95)),600,Some(&second),&cancel,|_|{}).unwrap();
        let outcome=correct(&first,&second,&third,600,&cancel,|_|{}).unwrap();
        assert_eq!(outcome.pixels,9);
        assert_eq!(outcome.details.len(),1);
        let patch=outcome.details.patch(&outcome.image,0).unwrap();
        assert_ne!(patch.before,patch.after);
        assert!(outcome.details.patch(&outcome.image,1).is_none());
        for (x,y,p) in outcome.image.enumerate_pixels(){
            if (100..103).contains(&x)&&(105..108).contains(&y){
                let expected=photo(x-30,y-40).0;
                assert!(distance(p.0.map(|v|v as f32),expected.map(|v|v as f32))<=1.);
            }else{assert_eq!(p,first.image.get_pixel(x,y));}
        }
    }
    #[test]
    fn all_detail_crops_reconstruct_exact_original_pixels(){
        let mut img=RgbImage::from_pixel(350,300,Rgb([100,110,120]));
        let coords=[(15u32,20u32),(95,90),(340,290)];
        let groups=coords.iter().enumerate().map(|(i,&(x,y))|(Spot{left:x,top:y,right:x,bottom:y},vec![(y*350+x,[i as u8+1,2,3],[200,201,202])])).collect();
        for &(x,y) in &coords{img.put_pixel(x,y,Rgb([200,201,202]));}
        let mut details=Details::from_groups(groups);
        assert_eq!(details.len(),3);
        for (i,&(x,y)) in coords.iter().enumerate(){
            let patch=details.patch(&img,i).unwrap();
            let l=x.saturating_sub(80).min(190);let t=y.saturating_sub(80).min(140);
            assert_eq!(patch.before.get_pixel(x-l,y-t).0,[i as u8+1,2,3]);
            assert_eq!(patch.after.get_pixel(x-l,y-t).0,[200,201,202]);
            for (p,&(xx,yy)) in coords.iter().enumerate(){
                if (l..l+160).contains(&xx)&&(t..t+160).contains(&yy){
                    assert_eq!(patch.before.get_pixel(xx-l,yy-t).0,[p as u8+1,2,3]);
                }
            }
        }
        assert!(details.patch(&img,3).is_none());
        assert_eq!(details.toggle(&mut img,1),Some(false));
        assert_eq!(img.get_pixel(95,90).0,[2,2,3]);
        assert_eq!(img.get_pixel(15,20).0,[200,201,202]);
        assert_eq!(details.active_count(),2);assert_eq!(details.active_pixels(),2);
        assert_eq!(details.toggle(&mut img,1),Some(true));
        assert_eq!(img.get_pixel(95,90).0,[200,201,202]);
        assert_eq!(details.active_count(),3);
    }
    #[test]
    fn multiple_photos_are_matched_by_content_not_position(){
        let cancel=AtomicBool::new(false);
        let make=|swap:bool|{
            let mut img=RgbImage::from_pixel(540,370,Rgb([248;3]));
            let locations=if swap{[(322u32,165u32),(42,92)]}else{[(20,40),(300,90)]};
            let mut regions=Vec::new();
            for (i,(dx,dy)) in locations.into_iter().enumerate(){
                for y in 0..150{for x in 0..200{
                    let p=if i==0{photo(x,y)}else{
                        let p=photo(y+58,x+84).0;Rgb([p[2],p[0],p[1]])
                    };
                    img.put_pixel(dx+x,dy+y,p);
                }}
                regions.push(Region::from_rect(dx as f32,dy as f32,(dx+200) as f32,(dy+150) as f32));
            }
            if swap{regions.reverse();}
            Frame{image:Arc::new(img),regions}
        };
        let first=make(false);
        let registered=register(&first,make(true),600,None,&cancel,|_|{}).unwrap();
        let a=registered.matches[0].map.map(0.,0.);
        let b=registered.matches[1].map.map(0.,0.);
        assert!((a.0-422.).abs()<0.5&&(a.1-240.).abs()<0.5,"{a:?}");
        assert!((b.0-142.).abs()<0.5&&(b.1-167.).abs()<0.5,"{b:?}");
    }
    #[test]
    fn automatically_shortened_scans_may_have_different_heights(){
        let cancel=AtomicBool::new(false);
        let first=frame(30,40,(70,65));
        let next=frame(68,45,(25,20));
        let shortened=Frame{image:Arc::new(image::imageops::crop_imm(&*next.image,0,0,360,235).to_image()),regions:next.regions};
        let second=register(&first,shortened,600,None,&cancel,|_|{}).unwrap();
        let third=frame(45,76,(150,95));
        let third=register(&first,third,600,Some(&second),&cancel,|_|{}).unwrap();
        assert_eq!(correct(&first,&second,&third,600,&cancel,|_|{}).unwrap().pixels,9);
    }
    #[test]
    fn fractional_shift_and_rotation_are_refined(){
        let cancel=AtomicBool::new(false);
        let first=frame(30,40,(70,65));
        let true_region=Region{cx:169.4,cy:152.7,width:200.,height:150.,angle:1.4_f32.to_radians(),turns:0};
        let true_map=Affine::for_region(&true_region,0);
        let (s,c)=true_region.angle.sin_cos();
        // Render the displaced image from the same reference using a
        // fractional translation and rotation; the first scan's dust
        // island is replaced by the underlying synthetic photo content.
        let mut clean=(*first.image).clone();
        for y in 65..68{for x in 70..73{clean.put_pixel(30+x,40+y,photo(x,y));}}
        let im=RgbImage::from_fn(360,270,|x,y|{
            let dx=x as f32+0.5-true_region.cx;let dy=y as f32+0.5-true_region.cy;
            let u=c*dx+s*dy;let v=-s*dx+c*dy;
            if u.abs()<100.&&v.abs()<75.{
                let p=sample(&clean,130.+u,115.+v).unwrap_or([248.;3]);
                Rgb(p.map(|v|v.round() as u8))
            }else{Rgb([248;3])}
        });
        let approximate=Region{cx:true_region.cx+0.9,cy:true_region.cy-0.8,angle:true_region.angle+0.3_f32.to_radians(),..true_region};
        let next=Frame{image:Arc::new(im),regions:vec![approximate]};
        let reg=register(&first,next,600,None,&cancel,|_|{}).unwrap();
        for (u,v) in [(0.,0.),(0.65,0.65),(-0.65,-0.65),(0.65,-0.65),(-0.65,0.65)]{
            let expected=true_map.map(u,v);let actual=reg.matches[0].map.map(u,v);
            assert!((actual.0-expected.0).hypot(actual.1-expected.1)<0.8,"{expected:?} {actual:?}");
        }
    }
    fn direct_match(img:&RgbImage,r:&Region,shift:f32)->Registered{
        let mut map=Affine::for_region(r,0);map.p[0]+=shift;
        Registered{image:Arc::new(img.clone()),matches:vec![Match{map,offset:[0.;3]}]}
    }
    #[test]
    fn small_misregistered_color_edges_are_not_dust(){
        let r=Region::from_rect(5.,5.,95.,95.);
        let image=RgbImage::from_fn(100,100,|x,y|if (30..45).contains(&x)&&(27..40).contains(&y){Rgb([155,42,38])}else{Rgb([222,223,220])});
        let first=Frame{image:Arc::new(image.clone()),regions:vec![r.clone()]};
        // Both follow-up scans share a subpixel error. This previously
        // made the red/white edge look like a compact dust component.
        let second=direct_match(&image,&r,0.65);
        let third=direct_match(&image,&r,0.60);
        let result=correct(&first,&second,&third,600,&AtomicBool::new(false),|_|{}).unwrap();
        assert_eq!(result.pixels,0);assert_eq!(result.image,image);
    }
    #[test]
    fn smooth_dust_repair_does_not_create_a_bright_patch(){
        let r=Region::from_rect(5.,5.,95.,95.);
        let mut original=RgbImage::from_pixel(100,100,Rgb([180,185,182]));
        for y in 48u32..53{for x in 48u32..53{
            let d=x.abs_diff(50).max(y.abs_diff(50));
            let amount=if d<=1{50}else{13};
            original.put_pixel(x,y,Rgb([180-amount,185-amount,182-amount]));
        }}
        let mut clean=RgbImage::from_pixel(100,100,Rgb([184,189,186]));
        let first=Frame{image:Arc::new(original.clone()),regions:vec![r.clone()]};
        let second=direct_match(&clean,&r,0.);
        clean=RgbImage::from_pixel(100,100,Rgb([178,183,180]));
        let third=direct_match(&clean,&r,0.);
        let result=correct(&first,&second,&third,600,&AtomicBool::new(false),|_|{}).unwrap();
        assert_eq!(result.spots,1);assert!(result.pixels>=9);
        assert_eq!(result.image.get_pixel(50,50).0,[180,185,182]);
        for (x,y,p) in result.image.enumerate_pixels(){
            assert!(p[0]<=180&&p[1]<=185&&p[2]<=182);
            if !(48..53).contains(&x)||!(48..53).contains(&y){assert_eq!(p,original.get_pixel(x,y));}
        }
    }
    #[test]
    fn undo_uses_exact_membership_not_overlapping_boxes(){
        let mut image=RgbImage::from_pixel(30,30,Rgb([120;3]));
        let a=Spot{left:10,top:10,right:12,bottom:12};
        let b=Spot{left:11,top:11,right:11,bottom:11};
        let mut details=Details::from_groups(vec![(a,vec![(310,[10;3],[120;3]),(372,[20;3],[120;3])]),(b,vec![(341,[30;3],[120;3])])]);
        assert_eq!(details.toggle(&mut image,0),Some(false));
        assert_eq!(image.get_pixel(11,11).0,[120;3]);
        assert_eq!(image.get_pixel(10,10).0,[10;3]);
        assert_eq!(image.get_pixel(12,12).0,[20;3]);
        assert_eq!(details.toggle(&mut image,0),Some(true));
        assert_eq!(image.get_pixel(10,10).0,[120;3]);
    }
    #[test]
    fn aligned_inspection_preview_uses_reference_coordinates(){
        let first=frame(30,40,(70,65));
        let target=frame(68,45,(25,20));
        let registered=direct_match(&target.image,&target.regions[0],0.);
        let preview=aligned_preview(&first,&registered,&AtomicBool::new(false)).unwrap();
        assert_eq!(preview.dimensions(),first.image.dimensions());
        assert_eq!(preview.get_pixel(100,105).0,photo(70,65).0);
        assert_eq!(preview.get_pixel(120,130).0,first.image.get_pixel(120,130).0);
    }
    #[test]
    fn disk_backed_comparison_tiles_are_aligned_at_native_resolution(){
        let first=frame(30,40,(70,65));
        let target=frame(68,45,(25,20));
        let registered=direct_match(&target.image,&target.regions[0],0.);
        let disk=InspectionSource::new(&first,&registered,&AtomicBool::new(false)).unwrap();
        let tile=disk.tile(98,103,10,10).unwrap();
        assert_eq!(tile.dimensions(),(10,10));
        assert_eq!(tile.get_pixel(2,2).0,photo(70,65).0);
        let edge=disk.tile(350,0,10,10).unwrap();
        // Missing target pixels are rendered white, never repeated.
        assert_eq!(edge.get_pixel(0,0).0,[255;3]);
    }
    #[test]
    fn stationary_and_ambiguous_scans_are_rejected(){
        let cancel=AtomicBool::new(false);
        let first=frame(30,40,(70,65));
        assert!(register(&first,frame(30,40,(25,20)),600,None,&cancel,|_|{}).is_err());
        let next=frame(65,40,(25,20));
        let second=register(&first,next.clone(),600,None,&cancel,|_|{}).unwrap();
        assert!(register(&first,next,600,Some(&second),&cancel,|_|{}).is_err());
        assert!(!needs_replacement([10.;3],[100.;3],[200.;3]));
        assert!(!needs_replacement([100.;3],[100.;3],[0.;3]));
        assert!(needs_replacement([10.;3],[100.;3],[103.;3]));
    }
}
