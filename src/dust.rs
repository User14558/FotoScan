//! Experimental three-pass dust removal. All coordinates refer to pixel
//! edges in the original scanner image; only confirmed defects are replaced.
use crate::photos::Region;
use image::{Rgb,RgbImage,imageops::FilterType};
use std::{collections::VecDeque,sync::{Arc,atomic::{AtomicBool,Ordering}}};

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
/// Sparse undo information: retain the original value of only the pixels
/// that were actually changed. Recreate any before/after crop on demand,
/// without keeping another entire high-resolution scan in memory.
pub struct Details{
    spots:Vec<Spot>,
    changes:Vec<(u32,[u8;3])>,
}
impl Details{
    pub(crate) fn new(spots:Vec<Spot>,mut changes:Vec<(u32,[u8;3])>)->Self{
        changes.sort_unstable_by_key(|p|p.0);
        changes.dedup_by_key(|p|p.0);
        Self{spots,changes}
    }
    pub fn len(&self)->usize{self.spots.len()}
    pub fn is_empty(&self)->bool{self.spots.is_empty()}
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
            let i=self.changes.partition_point(|&(p,_)|p<start);
            for &(p,rgb) in &self.changes[i..]{
                if p>=end{break;}
                before.put_pixel(p-start,row,Rgb(rgb));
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
pub fn correct(reference:&Frame,second:&Registered,third:&Registered,dpi:u32,cancel:&AtomicBool,
    progress:impl Fn(f64))->Result<Outcome,String>{
    check_cancel(cancel)?;
    let mut output=(*reference.image).clone();
    let mut places=Vec::new();let mut changes=Vec::new();
    let count=reference.regions.len();
    // Dust grains, not larger defects or real image structures. The
    // maximum component width/height is 0.8 mm in the original photo.
    let max_side=(0.8*dpi as f32/25.4).ceil().max(3.) as usize;
    let max_area=max_side*max_side;
    let guard=(0.2*dpi as f32/25.4).max(3.);
    let lanczos=crate::photos::Lanczos::new(1.);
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
            // A compact outlier must be surrounded by matching original
            // content, otherwise it may be a locally misregistered detail.
            let (mut ring_ok,mut ring_n)=(0usize,0usize);
            let step=((maxx-minx+1).max(maxy-miny+1)/12).max(1);
            let mut probe=|xx:usize,yy:usize|{
                if mask[yy*b.w+xx]!=0{return;}
                let (x,y)=(b.x+xx as u32,b.y+yy as u32);
                let (u,v)=local(x,y);
                if u.abs()>umax||v.abs()>vmax{return;}
                let a=reference.image.get_pixel(x,y).0.map(|v|v as f32);
                if let (Some(p2),Some(p3))=(aligned(&second.image,m2,u,v),aligned(&third.image,m3,u,v)){
                    ring_n+=1;if distance(a,p2)<=16.&&distance(a,p3)<=16.{ring_ok+=1;}
                }
            };
            for xx in (minx.saturating_sub(2)..=(maxx+2).min(b.w-1)).step_by(step){
                probe(xx,miny.saturating_sub(2));probe(xx,(maxy+2).min(b.h-1));
            }
            for yy in (miny.saturating_sub(2)..=(maxy+2).min(b.h-1)).step_by(step){
                probe(minx.saturating_sub(2),yy);probe((maxx+2).min(b.w-1),yy);
            }
            if ring_n<8||ring_ok*100<ring_n*75{continue;}
            let mut spot:Option<Spot>=None;
            for &i in &component{
                let (x,y)=(b.x+(i%b.w) as u32,b.y+(i/b.w) as u32);
                let (u,v)=local(x,y);
                let (sx,sy)=m2.map.map(u,v);
                // Only the affected original pixels get interpolated.
                // Keep the entire remaining first scan byte-identical.
                let replacement=lanczos.sample(&second.image,sx,sy);
                let replacement=std::array::from_fn(|k|(replacement[k] as f32+m2.offset[k]).round().clamp(0.,255.) as u8);
                // The high-quality interpolated replacement must also
                // agree with the independent third scan.
                if let Some(p3)=aligned(&third.image,m3,u,v){
                    if distance(replacement.map(|v|v as f32),p3)<=14.{
                        output.put_pixel(x,y,Rgb(replacement));
                        changes.push((y*reference.image.width()+x,reference.image.get_pixel(x,y).0));
                        if let Some(s)=spot.as_mut(){
                            s.left=s.left.min(x);s.right=s.right.max(x);
                            s.top=s.top.min(y);s.bottom=s.bottom.max(y);
                        }else{spot=Some(Spot{left:x,top:y,right:x,bottom:y});}
                    }
                }
            }
            if let Some(spot)=spot{places.push(spot);}
        }
        progress((index+1) as f64/count as f64);
    }
    check_cancel(cancel)?;
    let details=Details::new(places,changes);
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
        let spots=coords.iter().map(|&(x,y)|Spot{left:x,top:y,right:x,bottom:y}).collect();
        let changes=coords.iter().enumerate().map(|(i,&(x,y))|(y*350+x,[i as u8+1,2,3])).collect();
        for &(x,y) in &coords{img.put_pixel(x,y,Rgb([200,201,202]));}
        let details=Details::new(spots,changes);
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
