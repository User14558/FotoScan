use image::{Rgb, RgbImage, imageops::FilterType};
use std::collections::VecDeque;

#[derive(Clone, Debug)]
pub struct Region {
    pub cx: f32,
    pub cy: f32,
    pub width: f32,
    pub height: f32,
    pub angle: f32, // tilt in scan coordinates, radians
    pub turns: u8, // additional clockwise quarter-turns at export
}
impl Region {
    pub fn from_rect(x1: f32, y1: f32, x2: f32, y2: f32) -> Self {
        Self { cx: (x1 + x2) / 2.0, cy: (y1 + y2) / 2.0,
            width: (x2-x1).abs(), height: (y2-y1).abs(), angle: 0.0, turns: 0 }
    }
    fn transform(&self, x: f32, y: f32) -> (f32, f32) {
        let (s,c) = self.angle.sin_cos();
        (self.cx + c*x - s*y, self.cy + s*x + c*y)
    }
    pub fn corners(&self) -> [(f32, f32);4] {
        let (w,h) = (self.width/2.0, self.height/2.0);
        [self.transform(-w,-h), self.transform(w,-h), self.transform(w,h), self.transform(-w,h)]
    }
    /// Apply a non-destructive edge adjustment in original scan pixels.
    /// Positive values inset the four sides; negative values add captured
    /// surroundings, limited by the scan boundaries where possible.
    pub fn with_trim(&self,pixels:f32,scan_width:u32,scan_height:u32)->Self {
        if !pixels.is_finite() || pixels==0. {return self.clone();}
        if pixels>0. {
            // A tiny manually drawn region must never become empty.
            let inset=pixels.min(((self.width.min(self.height)-1.)*0.5).max(0.));
            return Self{width:self.width-2.*inset,height:self.height-2.*inset,..self.clone()};
        }
        let amount=-pixels;
        let (s,c)=self.angle.sin_cos();
        // Keep the original rectangle orientation. Each side can expand
        // independently if another side already touches the scanner edge.
        let (mut l,mut r,mut t,mut b)=(-self.width*0.5,self.width*0.5,-self.height*0.5,self.height*0.5);
        let max_extension=|a:(f32,f32),b:(f32,f32),dx:f32,dy:f32|->f32{
            let mut extension=amount;
            for (x,y) in [self.transform(a.0,a.1),self.transform(b.0,b.1)] {
                for (p,d,limit) in [(x,dx,scan_width as f32),(y,dy,scan_height as f32)] {
                    // Ignore numerical noise for exactly axis-parallel directions.
                    if d>1e-6 {extension=extension.min(((limit-p)/d).max(0.));}
                    else if d< -1e-6 {extension=extension.min((p/-d).max(0.));}
                }
            }
            extension
        };
        l-=max_extension((l,t),(l,b),-c,-s);
        r+=max_extension((r,t),(r,b),c,s);
        t-=max_extension((l,t),(r,t),s,-c);
        b+=max_extension((l,b),(r,b),-s,c);
        let (cx,cy)=self.transform((l+r)*0.5,(t+b)*0.5);
        Self{cx,cy,width:r-l,height:b-t,..self.clone()}
    }
    pub fn contains(&self, x: f32, y: f32) -> bool {
        let (s,c) = self.angle.sin_cos();
        let (dx,dy) = (x-self.cx, y-self.cy);
        (c*dx+s*dy).abs() <= self.width/2.0 && (-s*dx+c*dy).abs() <= self.height/2.0
    }
}

/// A physical edge adjustment is always converted using the source scan
/// density, never the chosen output resolution. Imported images with an
/// unknown density use an independent pixel adjustment.
pub fn trim_pixels(mm:f64,px:f64,scan_dpi:Option<u32>)->f32 {
    let v=match scan_dpi {Some(dpi)=>mm*dpi as f64/25.4,None=>px};
    if v.is_finite(){v as f32}else{0.}
}

/// A positive additional margin undoes the automatic inset and can
/// then extend the region into captured surroundings.
pub const BASE_TRIM_MM:f64=0.5;
pub const MAX_EXTRA_MARGIN_MM:f64=5.;
pub const MAX_EXTRA_MARGIN_PX:f64=150.;
pub fn margin_trim_pixels(extra_mm:f64,extra_px:f64,scan_dpi:Option<u32>)->f32{
    let extra=if extra_mm.is_finite(){extra_mm.clamp(0.,MAX_EXTRA_MARGIN_MM)}else{0.};
    let px=if extra_px.is_finite(){extra_px.clamp(0.,MAX_EXTRA_MARGIN_PX)}else{0.};
    // Without a known physical density a millimetre inset cannot be computed.
    trim_pixels(BASE_TRIM_MM-extra,-px,scan_dpi)
}

// A small closing operation connects weak edges and bridges tiny highlights.
fn morphology(src: &[bool], w: usize, h: usize, dilate: bool) -> Vec<bool> {
    let mut dst = vec![false; w*h];
    for y in 0..h {
        for x in 0..w {
            let mut value = !dilate;
            'neighbors: for yy in y.saturating_sub(1)..=(y+1).min(h-1) {
                for xx in x.saturating_sub(1)..=(x+1).min(w-1) {
                    if src[yy*w+xx] == dilate {
                        value = dilate;
                        break 'neighbors;
                    }
                }
            }
            dst[y*w+x] = value;
        }
    }
    dst
}

fn oriented_bounds(points: &[(f32,f32)]) -> Region {
    let mut best = (f32::INFINITY, Region::from_rect(0.,0.,0.,0.));
    let mut evaluate=|deg:f32| {
        let a=deg.to_radians();
        let (s,c)=a.sin_cos();
        let (mut l,mut r,mut t,mut b)=(f32::INFINITY,f32::NEG_INFINITY,f32::INFINITY,f32::NEG_INFINITY);
        for &(x,y) in points {
            let (u,v)=(c*x+s*y,-s*x+c*y);
            l=l.min(u);r=r.max(u);t=t.min(v);b=b.max(v);
        }
        let area=(r-l)*(b-t);
        if area<best.0 {
            let (u,v)=((l+r)/2.,(t+b)/2.);
            best=(area,Region{cx:c*u-s*v,cy:s*u+c*v,width:r-l+2.,height:b-t+2.,angle:a,turns:0});
        }
        best.1.angle.to_degrees()
    };
    let mut center=0.;
    for deg in -45..45 {center=evaluate(deg as f32);}
    // Finer fallback if the original-resolution edge fit has insufficient contrast.
    for step in [0.1,0.01] {
        let base=center;
        for i in -10..=10 {center=evaluate(base+i as f32*step);}
    }
    best.1
}

fn color_distance(a:[u8;3],b:[u8;3])->u8 {
    (0..3).map(|k|a[k].abs_diff(b[k])).max().unwrap_or(0)
}

// Sample the entire platen, not only its perimeter. A photo touching several
// sides or a dark edge of the scanner must not become the estimated background.
fn background(img:&RgbImage)->[u8;3] {
    let (w,h)=(img.width() as usize,img.height() as usize);
    let stride=(w.max(h)/160).max(1);
    // Keep an inset so the hardware's very outer border is not sampled.
    let inset_x=(w/40).max(1).min((w-1)/2);
    let inset_y=(h/40).max(1).min((h-1)/2);
    let mut count=vec![0u32;4096];
    let mut border=vec![0u32;4096];
    let mut sides=vec![0u8;4096];
    let mut sum=vec![[0u64;3];4096];
    let mut sampled=0u32;
    for y in (inset_y..h-inset_y).step_by(stride) {
        for x in (inset_x..w-inset_x).step_by(stride) {
            sampled+=1;
            let p=img.get_pixel(x as u32,y as u32).0;
            // Flat samples are evidence of the lid rather than patterned photo content.
            let flat=[(x.saturating_sub(2),y),((x+2).min(w-1),y),
                      (x,y.saturating_sub(2)),(x,(y+2).min(h-1))]
                .iter().all(|&(xx,yy)|color_distance(p,img.get_pixel(xx as u32,yy as u32).0)<=14);
            if !flat {continue;}
            let key=((p[0] as usize>>4)<<8)|((p[1] as usize>>4)<<4)|(p[2] as usize>>4);
            count[key]+=1;
            for k in 0..3 {sum[key][k]+=p[k] as u64;}
            let mut side=0;
            if x<w/6 {side|=1;}
            if x+w/6>=w {side|=2;}
            if y<h/6 {side|=4;}
            if y+h/6>=h {side|=8;}
            if side!=0 {border[key]+=1;sides[key]|=side;}
        }
    }

    let mean=|i:usize|-> [u8;3] {
        std::array::from_fn(|k|(sum[i][k]/count[i].max(1) as u64) as u8)
    };
    let score=|i:usize|count[i]+2*border[i];
    let mode=(0..count.len()).filter(|&i|count[i]>0).max_by_key(|&i|score(i));
    // For the usual white flatbed lid, even a relatively small exposed area
    // can provide better evidence than a large photo covering the edges.
    // Require a coherent light, nearly neutral sample group near two sides.
    let white=(0..count.len()).filter(|&i|{
        if count[i]<(sampled/45).max(8) || sides[i].count_ones()<2 {return false;}
        let p=mean(i);
        let lo=*p.iter().min().unwrap();
        let hi=*p.iter().max().unwrap();
        lo>=205 && hi-lo<=24
    }).max_by_key(|&i|score(i));
    white.or(mode).map(mean).unwrap_or([255,255,255])
}

// Optical/physical scan edges can form a narrow dark strip that joins an
// otherwise separate photograph to the platen frame. Ignore only short runs
// of almost uniform, contrasting lines across an entire side, never a broad
// photo that simply touches that side.
fn remove_edge_strips(img:&RgbImage, bg:[u8;3], mask:&mut [bool]) {
    let (w,h)=(img.width() as usize,img.height() as usize);
    for side in 0..4 {
        let (normal,tangent)=if side<2{(h,w)}else{(w,h)};
        let margin=(tangent/40).max(1).min((tangent-1)/2);
        let span=tangent-2*margin;
        if span<8 || normal<8 {continue;}
        let step=(span/128).max(1);
        let pixel=|d:usize,t:usize| -> (usize,usize) {
            match side {0=>(t,d),1=>(t,h-1-d),2=>(d,t),_=>(w-1-d,t)}
        };
        let mut values=[Vec::new(),Vec::new(),Vec::new()];
        for t in (margin..tangent-margin).step_by(step) {
            let (x,y)=pixel(0,t);
            let p=img.get_pixel(x as u32,y as u32).0;
            for k in 0..3 {values[k].push(p[k]);}
        }
        let edge:[u8;3]=std::array::from_fn(|k|{
            values[k].sort_unstable();values[k][values[k].len()/2]
        });
        if color_distance(edge,bg)<=27 {continue;}
        let uniform=|d:usize|{
            let (mut n,mut matched)=(0usize,0usize);
            for t in (margin..tangent-margin).step_by(step) {
                let (x,y)=pixel(d,t);n+=1;
                if color_distance(img.get_pixel(x as u32,y as u32).0,edge)<=22 {matched+=1;}
            }
            matched*100>=n*92
        };
        let limit=(normal*3/100).max(1).min(normal-1);
        let mut depth=0;
        while depth<=limit && uniform(depth) {depth+=1;}
        if depth==0 || depth>limit {continue;}
        for d in 0..depth {
            for t in 0..tangent {
                let (x,y)=pixel(d,t);mask[y*w+x]=false;
            }
        }
    }
}

// Measure straight physical edges in original scan coordinates. A candidate
// must separate a background-like exterior from a contrasting interior.
fn sample_distance(img:&RgbImage,bg:[u8;3],x:f32,y:f32)->Option<f32> {
    if x<0.5 || y<0.5 || x>img.width() as f32-0.5 || y>img.height() as f32-0.5 {return None;}
    Some(color_distance(bilinear(img,x,y).0,bg) as f32)
}
fn median(mut values:Vec<f32>)->f32 {
    values.sort_unstable_by(f32::total_cmp);
    values[values.len()/2]
}
#[derive(Clone,Copy,Debug)]
struct EdgeFit {
    side:usize, intercept:f32, slope:f32, delta:f32, weight:f32,
}
fn fit_edge(img:&RgbImage,r:&Region,bg:[u8;3],side:usize,band:f32)->Option<EdgeFit> {
    // Sides: top, bottom, left, right. The tangent always runs in the
    // positive local x (horizontal) or y (vertical) direction.
    let horizontal=side<2;
    let sign=if side%2==0 {-1.} else {1.};
    let (length,half)=if horizontal {(r.width,r.height*0.5)} else {(r.height,r.width*0.5)};
    let n=((length*0.76/4.) as usize).clamp(12,120);
    let mut points=Vec::new();
    let radius=band.ceil() as i32;
    for i in 0..n {
        let t=length*0.76*((i as f32+0.5)/n as f32-0.5);
        let sample=|d:f32| {
            let normal=sign*(half+d);
            let xy=if horizontal {r.transform(t,normal)} else {r.transform(normal,t)};
            sample_distance(img,bg,xy.0,xy.1)
        };
        // At a clipped edge there is no visible background beyond the
        // photograph. Do not fit the scanner border as if it were a photo.
        let mut profile=Vec::with_capacity((2*radius+5) as usize);
        for d in -radius-2..=radius+2 {profile.push(sample(d as f32));}
        let mut best=None::<(f32,i32)>;
        let mut scores=vec![None; (2*radius+1) as usize];
        for d in -radius..=radius {
            let j=(d+radius+2) as usize;
            if let (Some(a),Some(b),Some(c),Some(e))=(profile[j-2],profile[j-1],profile[j+1],profile[j+2]) {
                let inside=(a+b)*0.5;
                let outside=(c+e)*0.5;
                let contrast=inside-outside;
                if outside<=28. && inside>=29. && contrast>=15. {
                    let score=contrast-0.35*(d.abs() as f32);
                    scores[(d+radius) as usize]=Some(score);
                    if best.map_or(true,|(v,_)|score>v) {best=Some((score,d));}
                }
            }
        }
        if let Some((score,d))=best {
            // Fit a parabola to the peak of the edge response for
            // subpixel localization, not a whole-pixel edge coordinate.
            let k=(d+radius) as usize;
            let shift=if k>0 && k+1<scores.len() {
                if let (Some(a),Some(b))=(scores[k-1],scores[k+1]) {
                    let den=a-2.*score+b;
                    if den < -0.001 {(0.5*(a-b)/den).clamp(-0.5,0.5)} else {0.}
                } else {0.}
            } else {0.};
            points.push((t,sign*(half+d as f32+shift)));
        }
    }
    if points.len()<8 || points.len()*3<n {return None;}
    // Robust long-baseline median slope, then least squares on inliers.
    // The median ignores isolated misleading gradients within the image.
    let mut slopes=Vec::new();
    for i in 0..points.len() {
        for j in i+1..points.len() {
            let dt=points[j].0-points[i].0;
            if dt>length*0.25 {slopes.push((points[j].1-points[i].1)/dt);}
        }
    }
    if slopes.is_empty(){return None;}
    let slope=median(slopes);
    let intercept=median(points.iter().map(|&(t,v)|v-slope*t).collect());
    let residual=|t:f32,v:f32|(v-intercept-slope*t).abs();
    let mad=median(points.iter().map(|&(t,v)|residual(t,v)).collect());
    let tol=(mad*3.5).clamp(1.5,3.5);
    let inliers:Vec<_>=points.iter().copied().filter(|&(t,v)|residual(t,v)<=tol).collect();
    if inliers.len()<8 || inliers.len()*5<points.len()*3 || inliers.len()*3<n {return None;}
    let span=inliers.last()?.0-inliers.first()?.0;
    if span<length*0.4 {return None;}
    let count=inliers.len() as f64;
    let mt=inliers.iter().map(|p|p.0 as f64).sum::<f64>()/count;
    let mv=inliers.iter().map(|p|p.1 as f64).sum::<f64>()/count;
    let var=inliers.iter().map(|p|(p.0 as f64-mt).powi(2)).sum::<f64>();
    if var<=0. {return None;}
    let slope=(inliers.iter().map(|p|(p.0 as f64-mt)*(p.1 as f64-mv)).sum::<f64>()/var) as f32;
    let intercept=mv as f32-slope*mt as f32;
    let delta=if horizontal {slope.atan()} else {-slope.atan()};
    if delta.abs()>2.0_f32.to_radians() {return None;}
    Some(EdgeFit{side,intercept,slope,delta,weight:var as f32})
}

fn refine_edges(img:&RgbImage,r:&mut Region,bg:[u8;3],scale:f32) {
    // Include the coarse mask's padding, rounding and downsampling error.
    let band=(scale*4.+r.width.max(r.height)*0.004).clamp(5.,80.);
    let fits:Vec<_>=(0..4).filter_map(|side|fit_edge(img,r,bg,side,band)).collect();
    if !fits.is_empty() {
        // Select the strongest mutually consistent group, favoring long
        // edges. A clipped or visually ambiguous edge cannot outvote them.
        let tolerance=0.15_f32.to_radians();
        let support=|f:&EdgeFit|fits.iter().filter(|g|(f.delta-g.delta).abs()<=tolerance).map(|g|g.weight).sum::<f32>();
        let best=fits.iter().max_by(|a,b|support(a).total_cmp(&support(b))).unwrap();
        let agreed:Vec<_>=fits.iter().filter(|f|(f.delta-best.delta).abs()<=tolerance).collect();
        let weight=agreed.iter().map(|f|f.weight).sum::<f32>();
        let delta=agreed.iter().map(|f|f.delta*f.weight).sum::<f32>()/weight;
        let angle=((r.angle+delta).to_degrees()*100.).round()/100.;
        let actual_delta=angle.to_radians()-r.angle;
        let (s,c)=actual_delta.sin_cos();
        // Keep the coarse boundary when no real edge can be confirmed.
        // Where a consistent edge is measured, set the exact side position.
        let mut bounds=[-r.height/2.,r.height/2.,-r.width/2.,r.width/2.];
        for f in agreed {
            let residual_slope=if f.side<2 {c*f.slope-s} else {c*f.slope+s};
            if residual_slope.abs()<=tolerance {bounds[f.side]=c*f.intercept;}
        }
        if bounds[1]-bounds[0]>1. && bounds[3]-bounds[2]>1. {
            let u=(bounds[2]+bounds[3])*0.5;
            let v=(bounds[0]+bounds[1])*0.5;
            let (cx,cy)=r.transform(c*u-s*v,s*u+c*v);
            r.cx=cx;r.cy=cy;r.width=bounds[3]-bounds[2];r.height=bounds[1]-bounds[0];
            r.angle=angle.to_radians();
        }
    }
    // Normalize to the same hundredth-degree resolution as the editor.
    r.angle=((r.angle.to_degrees()*100.).round()/100.).to_radians();
    if r.angle.abs()<0.00001 {
        let (w,h)=(img.width() as f32,img.height() as f32);
        *r=Region::from_rect((r.cx-r.width/2.).round().clamp(0.,w),
            (r.cy-r.height/2.).round().clamp(0.,h),
            (r.cx+r.width/2.).round().clamp(0.,w),
            (r.cy+r.height/2.).round().clamp(0.,h));
    }
}

// A bright area inside a photo can look like the scanner lid, leaving
// disconnected darker motifs in the segmentation mask. They are not separate
// photos if their fitted rectangles are contained in an outer photo.
// Work in the larger rectangle's *rotated* coordinates, not in its AABB:
// two genuine neighbouring tilted photos can have overlapping AABBs.
fn suppress_nested_regions(regions:&mut Vec<Region>,detection_pixel:f32) {
    regions.sort_by(|a,b|(b.width*b.height).total_cmp(&(a.width*a.height)));
    let mut kept:Vec<Region>=Vec::with_capacity(regions.len());
    for candidate in regions.drain(..) {
        let corners=candidate.corners();
        // Allow only a tiny tolerance for downsampling and edge fitting:
        // at most two detection-image pixels and 2% of the smaller side.
        let tolerance=(2.*detection_pixel).min(0.02*candidate.width.min(candidate.height));
        let nested=kept.iter().any(|outer|{
            let (s,c)=outer.angle.sin_cos();
            corners.iter().all(|&(x,y)|{
                let (dx,dy)=(x-outer.cx,y-outer.cy);
                (c*dx+s*dy).abs()<=outer.width/2.+tolerance &&
                (-s*dx+c*dy).abs()<=outer.height/2.+tolerance
            })
        });
        if !nested {kept.push(candidate);}
    }
    *regions=kept;
}

pub fn detect(full: &RgbImage) -> Vec<Region> {
    let (fw,fh)=full.dimensions();
    if fw<8 || fh<8 { return Vec::new(); }
    let factor=(1400.0/f32::max(fw as f32,fh as f32)).min(1.0);
    let (w,h)=((fw as f32*factor).round().max(1.0) as u32,(fh as f32*factor).round().max(1.0) as u32);
    let small=image::imageops::resize(full,w,h,FilterType::Triangle);
    let (w,h)=(w as usize,h as usize);
    let bg=background(&small);
    let mut mask:Vec<bool>=small.pixels().map(|p| color_distance(p.0,bg)>27).collect();
    remove_edge_strips(&small,bg,&mut mask);
    mask=morphology(&mask,w,h,true);
    mask=morphology(&mask,w,h,true);
    mask=morphology(&mask,w,h,false);
    mask=morphology(&mask,w,h,false);

    let mut seen=vec![false;w*h];
    let mut queue=VecDeque::new();
    let mut result=Vec::new();
    for start in 0..w*h {
        if !mask[start] || seen[start] { continue; }
        seen[start]=true;
        queue.push_back(start);
        let mut count=0usize;
        let mut boundary=Vec::new();
        while let Some(i)=queue.pop_front() {
            count+=1;
            let (x,y)=(i%w,i/w);
            let mut edge=x==0||x+1==w||y==0||y+1==h;
            for (xx,yy) in [(x.saturating_sub(1),y),((x+1).min(w-1),y),(x,y.saturating_sub(1)),(x,(y+1).min(h-1))] {
                let j=yy*w+xx;
                if !mask[j] { edge=true; }
                else if !seen[j] { seen[j]=true;queue.push_back(j); }
            }
            if edge {boundary.push((x as f32+0.5,y as f32+0.5));}
        }
        if count < (w*h/250).max(36) || boundary.len()<8 {continue;}
        let mut r=oriented_bounds(&boundary);
        if r.width < 18. || r.height < 18. || r.width*r.height < (w*h) as f32*0.008 {continue;}
        if count as f32/(r.width*r.height)<0.12 {continue;}
        // Axis-aligned edge photos must not extend past the captured image.
        // Clipping the padded bounds avoids a synthetic white one-pixel rim.
        if r.angle.abs()<0.00001 {
            let (x1,y1)=(r.cx-r.width/2.,r.cy-r.height/2.);
            let (x2,y2)=(r.cx+r.width/2.,r.cy+r.height/2.);
            r=Region::from_rect(x1.clamp(0.,w as f32),y1.clamp(0.,h as f32),
                                x2.clamp(0.,w as f32),y2.clamp(0.,h as f32));
        }
        // Convert from detection image to the original scan at full resolution.
        let sx=fw as f32/w as f32;
        let sy=fh as f32/h as f32;
        r.cx*=sx;r.cy*=sy;
        r.width*=sx;r.height*=sy;
        refine_edges(full,&mut r,bg,sx.max(sy));
        result.push(r);
    }
    suppress_nested_regions(&mut result,(fw as f32/w as f32).max(fh as f32/h as f32));
    result.sort_by(|a,b| {
        // Read photos in rows from top to bottom, then from left to right.
        let ra=(a.cy/((fh as f32/15.).max(1.))).round() as i32;
        let rb=(b.cy/((fh as f32/15.).max(1.))).round() as i32;
        ra.cmp(&rb).then_with(||a.cx.total_cmp(&b.cx))
    });
    result
}

fn top_edge(r:&Region)->f32{
    r.corners().iter().map(|p|p.1).fold(f32::INFINITY,f32::min)
}
pub(crate) fn bottom_edge(r:&Region)->f32{
    r.corners().iter().map(|p|p.1).fold(f32::NEG_INFINITY,f32::max)
}
fn left_edge(r:&Region)->f32{
    r.corners().iter().map(|p|p.0).fold(f32::INFINITY,f32::min)
}
pub(crate) fn topmost(regions:Vec<Region>)->Option<Region>{
    let y=regions.iter().map(top_edge).fold(f32::INFINITY,f32::min);
    // Allow one pixel of edge-fit rounding for the left-hand tiebreaker.
    regions.into_iter().filter(|r|top_edge(r)<=y+1.)
        .min_by(|a,b|left_edge(a).total_cmp(&left_edge(b)))
}
pub(crate) fn detect_topmost(img:&RgbImage)->Option<Region>{topmost(detect(img))}

/// A conservative live candidate. Only use actually acquired rows, never
/// the grey placeholder below them. The trailing edge must have enough
/// visible contrast and the other edges must either be measurable or be
/// at the physical scan boundary. Difficult/white-bordered photos fall
/// back to the full scan rather than risking a premature stop.
pub(crate) fn live_candidate(img:&RgbImage,px_per_mm:f32)->Option<Region>{
    if px_per_mm<=0.||(img.height() as f32)<22.*px_per_mm{return None;}
    let r=detect_topmost(img)?;
    if r.width.min(r.height)<20.*px_per_mm{return None;}
    if img.height() as f32-bottom_edge(&r)<3.*px_per_mm+2.{return None;}
    let bg=background(img);
    let band=(px_per_mm*1.5).clamp(4.,12.);
    if fit_edge(img,&r,bg,1,band).is_none(){return None;}
    let corners=r.corners();
    let on_boundary=|side:usize|{
        let points=match side{0=>[corners[0],corners[1]],2=>[corners[0],corners[3]],_=>[corners[1],corners[2]]};
        points.iter().all(|&(x,y)|y<=2.||x<=2.||x>=img.width() as f32-2.)
    };
    let confirmed=[0,2,3].iter().filter(|&&side|on_boundary(side)||fit_edge(img,&r,bg,side,band).is_some()).count();
    if confirmed<2{return None;}
    Some(r)
}

fn bilinear(img: &RgbImage, x: f32, y: f32) -> Rgb<u8> {
    let (w,h)=img.dimensions();
    // Coordinates use pixel edges (centres at .5).
    let (x,y)=(x-0.5,y-0.5);
    if x < -0.5 || y < -0.5 || x > w as f32-0.5 || y > h as f32-0.5 {
        return Rgb([255,255,255]);
    }
    let (x,y)=(x.clamp(0.,(w-1) as f32),y.clamp(0.,(h-1) as f32));
    let (x0,y0)=(x.floor() as u32,y.floor() as u32);
    let (x1,y1)=((x0+1).min(w-1),(y0+1).min(h-1));
    let (fx,fy)=(x-x0 as f32,y-y0 as f32);
    let (a,b,c,d)=(img.get_pixel(x0,y0),img.get_pixel(x1,y0),img.get_pixel(x0,y1),img.get_pixel(x1,y1));
    Rgb(std::array::from_fn(|k| {
        ((a[k] as f32*(1.-fx)+b[k] as f32*fx)*(1.-fy)+(c[k] as f32*(1.-fx)+d[k] as f32*fx)*fy)
            .round().clamp(0.,255.) as u8
    }))
}
// Separable Lanczos3 filter. A table of fractional phases avoids computing
// trigonometric functions for every output pixel. The wider kernel when
// reducing the resolution also provides the necessary anti-aliasing low-pass.
const PHASES:usize=2048;
// The kernel expands with the actual reduction factor, including
// noninteger ratios. Do not silently clamp high-DPI exports.
pub(crate) struct Lanczos {
    radius:i32,
    weights:Vec<Vec<f32>>,
}
impl Lanczos {
    pub(crate) fn new(reduction:f32)->Self {
        let scale=reduction.max(1.);
        let radius=(3.*scale).ceil() as i32;
        let sinc=|x:f32| {if x.abs()<1e-6 {1.} else {let a=x*std::f32::consts::PI; a.sin()/a}};
        let mut weights=Vec::with_capacity(PHASES);
        for phase in 0..PHASES {
            let frac=phase as f32/PHASES as f32;
            let mut kernel=vec![0.;(2*radius) as usize];
            for j in 0..2*radius {
                let x=(j as f32-radius as f32+1.-frac)/scale;
                kernel[j as usize]=if x.abs()<3. {sinc(x)*sinc(x/3.)} else {0.};
            }
            let sum=kernel.iter().sum::<f32>();
            for v in &mut kernel {*v/=sum;}
            weights.push(kernel);
        }
        Self{radius,weights}
    }
    fn axis(&self,pos:f32)->(i32,&[f32]) {
        let floor=pos.floor();
        let phase=((pos-floor)*PHASES as f32).round() as usize;
        let (base,phase)=if phase==PHASES {(floor as i32+1,0)}else{(floor as i32,phase)};
        (base-self.radius+1,&self.weights[phase])
    }
    pub(crate) fn sample(&self,img:&RgbImage,x:f32,y:f32)->[u8;3] {
        let (w,h)=img.dimensions();
        if x<0. || y<0. || x>w as f32 || y>h as f32 {return [255;3];}
        let (xs,wx)=self.axis(x-0.5);
        let (ys,wy)=self.axis(y-0.5);
        let taps=(self.radius*2) as usize;
        let src=img.as_raw();
        let mut color=[0.;3];
        for j in 0..taps {
            let mut row=[0.;3];
            let base=(ys+j as i32).clamp(0,h as i32-1) as usize*w as usize*3;
            for i in 0..taps {
                let offset=base+(xs+i as i32).clamp(0,w as i32-1) as usize*3;
                let weight=wx[i];
                row[0]+=src[offset] as f32*weight;
                row[1]+=src[offset+1] as f32*weight;
                row[2]+=src[offset+2] as f32*weight;
            }
            for k in 0..3 {color[k]+=row[k]*wy[j];}
        }
        color.map(|v|v.round().clamp(0.,255.) as u8)
    }
}
pub fn crop(img:&RgbImage,r:&Region)->RgbImage {
    crop_scaled(img,r,1.)
}
pub fn crop_scaled(img:&RgbImage,r:&Region,reduction:f32)->RgbImage {
    let reduction=reduction.max(1.);
    let factor=1./reduction;
    let (w,h)=((r.width*factor).round().max(1.) as u32,(r.height*factor).round().max(1.) as u32);
    // Exact integer crops are lossless; tilted crops and scaled crops use
    // the same single-pass inverse mapping with Lanczos3.
    let out=if reduction==1. && r.angle.abs()<0.00001
        && r.cx-r.width/2.>=0. && r.cy-r.height/2.>=0.
        && (r.cx-r.width/2.).round() as u32+w<=img.width()
        && (r.cy-r.height/2.).round() as u32+h<=img.height()
    {
        image::imageops::crop_imm(img,(r.cx-r.width/2.).round() as u32,(r.cy-r.height/2.).round() as u32,w,h).to_image()
    }else{
        let mut out=RgbImage::new(w,h);
        let filter=Lanczos::new(reduction);
        let (s,c)=r.angle.sin_cos();
        // Parallelize only independent output rows, sharing the scan and
        // kernel table read-only. No full-size intermediate rotated image.
        let workers=std::thread::available_parallelism().map(|n|n.get()).unwrap_or(1).min(8);
        let stride=w as usize*3;
        let rows_per_worker=(h as usize).div_ceil(workers);
        let data:&mut [u8]=out.as_mut();
        std::thread::scope(|scope| {
            for (chunk,rows) in data.chunks_mut(rows_per_worker*stride).enumerate() {
                let filter=&filter;
                scope.spawn(move || {
                    for (i,p) in rows.chunks_exact_mut(3).enumerate() {
                        let x=i%w as usize;
                        let y=chunk*rows_per_worker+i/w as usize;
                        let u=(x as f32+0.5)/w as f32*r.width-r.width/2.;
                        let v=(y as f32+0.5)/h as f32*r.height-r.height/2.;
                        p.copy_from_slice(&filter.sample(img,r.cx+c*u-s*v,r.cy+s*u+c*v));
                    }
                });
            }
        });
        out
    };
    match r.turns%4 {1=>image::imageops::rotate90(&out),2=>image::imageops::rotate180(&out),3=>image::imageops::rotate270(&out),_=>out}
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn additional_margin_reverses_the_safety_inset(){
        for dpi in [300,600,1200,4800]{
            let base=margin_trim_pixels(0.,0.,Some(dpi));
            for (margin,actual) in [(0.,0.5),(0.25,0.25),(0.5,0.),(0.75,-0.25),(1.,-0.5),(5.,-4.5)]{
                let pixels=margin_trim_pixels(margin,0.,Some(dpi));
                assert!((pixels as f64-actual*dpi as f64/25.4).abs()<0.0001);
            }
            assert_eq!(margin_trim_pixels(-1.,0.,Some(dpi)),base);
            assert_eq!(margin_trim_pixels(10.,0.,Some(dpi)),margin_trim_pixels(5.,0.,Some(dpi)));
            let r=Region::from_rect(500.,500.,4500.,3500.);
            let cropped=r.with_trim(base,5000,4000);
            assert!((cropped.width-(4000.-2.*base)).abs()<0.0005);
            let unchanged=r.with_trim(margin_trim_pixels(0.5,0.,Some(dpi)),5000,4000);
            assert_eq!(unchanged.corners(),r.corners());
        }
        assert_eq!(margin_trim_pixels(0.,0.,None),0.);
        assert_eq!(margin_trim_pixels(0.,7.,None),-7.);
        assert_eq!(margin_trim_pixels(0.,-7.,None),0.);
    }
    #[test]
    fn millimeter_margin_scales_with_original_scan_density() {
        for dpi in [150,300,600,1200] {
            let px=trim_pixels(0.2,7.,Some(dpi));
            assert!((px as f64-0.2*dpi as f64/25.4).abs()<0.00001);
        }
        assert_eq!(trim_pixels(0.2,-3.,None),-3.);
    }
    #[test]
    fn inset_is_symmetric_in_rotated_photo_coordinates() {
        let r=Region{cx:100.,cy:100.,width:100.,height:60.,angle:0.23,turns:1};
        let inner=r.with_trim(2.5,200,200);
        assert_eq!((inner.cx,inner.cy,inner.angle,inner.turns),(r.cx,r.cy,r.angle,r.turns));
        assert_eq!((inner.width,inner.height),(95.,55.));
        let unchanged=r.with_trim(0.,200,200);
        assert_eq!(unchanged.corners(),r.corners());
        let outer=r.with_trim(-2.5,200,200);
        assert!((outer.width-105.).abs()<0.0001 && (outer.height-65.).abs()<0.0001);
        assert_eq!(r.width,100.);
    }
    #[test]
    fn expansion_near_scan_edge_only_adds_captured_pixels() {
        let r=Region::from_rect(0.,20.,70.,100.);
        let outer=r.with_trim(-5.,100,120);
        let c=outer.corners();
        assert_eq!(c,[(0.,15.),(75.,15.),(75.,105.),(0.,105.)]);
        let small=Region::from_rect(10.,10.,14.,14.).with_trim(20.,100,100);
        assert_eq!((small.width,small.height),(1.,1.));
    }
    #[test]
    fn separate_and_align() {
        let mut img=RgbImage::from_pixel(800,1000,Rgb([248,248,248]));
        let r1=Region{cx:400.,cy:230.,width:500.,height:240.,angle:0.14,turns:0};
        let r2=Region{cx:400.,cy:670.,width:460.,height:260.,angle:-0.23,turns:0};
        for (x,y,p) in img.enumerate_pixels_mut() {
            if r1.contains(x as f32,y as f32)||r2.contains(x as f32,y as f32) {*p=Rgb([42,104,144]);}
        }
        let regs=detect(&img);
        assert_eq!(regs.len(),2);
        assert!((regs[0].angle-r1.angle).abs()<0.06);
        assert!((regs[1].angle-r2.angle).abs()<0.06);
        let cropped=crop(&img,&regs[0]);
        assert!((cropped.width() as i32-500).abs()<12);
        assert!((cropped.height() as i32-240).abs()<12);
    }
    #[test]
    fn isolated_motif_inside_photo_is_not_an_additional_photo() {
        let img=RgbImage::from_fn(800,1000,|x,y|{
            if (70..730).contains(&x) && (55..440).contains(&y) {
                // Dark outer photo boundary, bright interior resembling the lid,
                // and a large contrasting island disconnected from the boundary.
                if x<104 || x>=696 || y<89 || y>=406 {
                    Rgb([56,100,130])
                }else if (300..500).contains(&x) && (175..300).contains(&y) {
                    Rgb([105,52,80])
                }else{Rgb([248,248,248])}
            }else if (140..650).contains(&x) && (570..920).contains(&y) {
                Rgb([70,118,92])
            }else{Rgb([248,248,248])}
        });
        let regs=detect(&img);
        assert_eq!(regs.len(),2,"{regs:?}");
        assert!((regs[0].cx-400.).abs()<4. && (regs[0].cy-247.5).abs()<4.,"{:?}",regs[0]);
        assert!((regs[0].width-660.).abs()<4. && (regs[0].height-385.).abs()<4.,"{:?}",regs[0]);
        assert!((regs[1].cx-395.).abs()<4. && (regs[1].cy-745.).abs()<4.,"{:?}",regs[1]);
    }
    #[test]
    fn nested_filter_respects_rotated_rectangles_and_keeps_neighbors(){
        let outer=Region{cx:100.,cy:100.,width:100.,height:60.,angle:0.56,turns:0};
        let inner=Region{cx:100.,cy:100.,width:50.,height:20.,angle:-0.2,turns:0};
        // This neighbouring photo has overlapping axis-aligned bounds,
        // but is outside the actual rotated rectangle.
        let (cx,cy)=outer.transform(4.,44.);
        let neighbor=Region{cx,cy,width:44.,height:24.,angle:outer.angle,turns:0};
        // A separate photo partially overlapping the larger photo is not
        // completely contained and must not be discarded.
        let (cx,cy)=outer.transform(48.,0.);
        let partial=Region{cx,cy,width:32.,height:20.,angle:outer.angle,turns:0};
        let mut regs=vec![inner,neighbor.clone(),partial.clone(),outer.clone()];
        suppress_nested_regions(&mut regs,1.);
        assert_eq!(regs.len(),3,"{regs:?}");
        assert_eq!(regs[0].corners(),outer.corners());
        assert_eq!(regs[1].corners(),neighbor.corners());
        assert_eq!(regs[2].corners(),partial.corners());
    }
    #[test]
    fn topmost_uses_upper_edge_and_left_tiebreaker(){
        let left=Region::from_rect(10.,10.,110.,210.);
        let right=Region::from_rect(130.,10.,240.,70.);
        let lower=Region::from_rect(0.,15.,100.,65.);
        assert_eq!(topmost(vec![lower,right,left.clone()]).unwrap().corners(),left.corners());
        let img=RgbImage::from_fn(800,1000,|x,y|
            if (100..700).contains(&x)&&((20..360).contains(&y)||(500..900).contains(&y)){Rgb([60,100,150])}else{Rgb([248;3])});
        let r=detect_topmost(&img).unwrap();assert!((r.cy-190.).abs()<4.);
    }
    #[test]
    fn live_candidate_never_treats_the_acquisition_edge_as_photo_bottom(){
        let make=|height|RgbImage::from_fn(400,height,|x,y|
            if (40..360).contains(&x)&&(20..220).contains(&y){Rgb([60,100,150])}else{Rgb([248;3])});
        assert!(live_candidate(&make(160),4.).is_none());
        assert!(live_candidate(&make(224),4.).is_none());
        let r=live_candidate(&make(270),4.).expect("completed rectangle");
        assert!((bottom_edge(&r)-220.).abs()<4.);
    }
    #[test]
    fn large_photo_touching_three_edges_is_recognised() {
        let img=RgbImage::from_fn(800,1000,|x,_y|
            if x<600 {Rgb([65,98,145])}else{Rgb([248,248,248])});
        let regs=detect(&img);
        assert_eq!(regs.len(),1,"{regs:?}");
        let r=&regs[0];
        assert!((r.cx-300.).abs()<4. && (r.cy-500.).abs()<4.,"{r:?}");
        assert!((r.width-600.).abs()<4. && (r.height-1000.).abs()<4.,"{r:?}");
        assert!(r.corners().iter().all(|&(x,y)|x>=0. && y>=0. && x<=800. && y<=1000.));
    }
    #[test]
    fn edge_frame_does_not_connect_two_photos() {
        let img=RgbImage::from_fn(800,1000,|x,y|{
            if x<5||x>=795||y<5||y>=995 {Rgb([10,12,14])}
            else if x<380 && (90..410).contains(&y) {Rgb([52,112,148])}
            else if (200..680).contains(&x) && y>=580 {Rgb([130,52,80])}
            else {Rgb([247,247,247])}
        });
        let regs=detect(&img);
        assert_eq!(regs.len(),2,"{regs:?}");
        assert!((regs[0].cx-192.).abs()<5. && (regs[0].cy-250.).abs()<5.,"{:?}",regs[0]);
        assert!((regs[1].cx-440.).abs()<5. && (regs[1].cy-787.5).abs()<5.,"{:?}",regs[1]);
    }
    #[test]
    fn photo_in_corner() {
        let img=RgbImage::from_fn(800,1000,|x,y|
            if x<420 && y<300 {Rgb([45,90,120])}else{Rgb([249,249,249])});
        let regs=detect(&img);
        assert_eq!(regs.len(),1,"{regs:?}");
        assert!(regs[0].corners()[0].0.abs()<1. && regs[0].corners()[0].1.abs()<1.,"{:?}",regs[0]);
        assert!((regs[0].width-420.).abs()<4. && (regs[0].height-300.).abs()<4.);
    }
    #[test]
    fn original_resolution_recovers_fractional_angles() {
        for deg in [0.37_f32,-2.64,8.19] {
            let r=Region{cx:1100.,cy:850.,width:1500.,height:950.,angle:deg.to_radians(),turns:0};
            let img=RgbImage::from_fn(2200,1700,|x,y|{
                // Simulate antialiased optical edges and patterned interior.
                let (s,c)=r.angle.sin_cos();
                let (dx,dy)=(x as f32+0.5-r.cx,y as f32+0.5-r.cy);
                let u=c*dx+s*dy;let v=-s*dx+c*dy;
                let opacity=(0.5+(r.width*0.5-u.abs()).min(r.height*0.5-v.abs())).clamp(0.,1.);
                let ink=if (x/29+y/37)%2==0 {[64.,108.,136.]}else{[150.,76.,94.]};
                Rgb(ink.map(|p|(248.*(1.-opacity)+p*opacity).round() as u8))
            });
            let regs=detect(&img);
            assert_eq!(regs.len(),1,"{regs:?}");
            let actual=&regs[0];
            assert!((actual.angle.to_degrees()-deg).abs()<=0.03,"target {deg}, {actual:?}");
            assert!((actual.width-r.width).abs()<4. && (actual.height-r.height).abs()<4.,"{actual:?}");
        }
    }
    #[test]
    fn lanczos_preserves_pixel_centres_and_flat_colors() {
        let img=RgbImage::from_fn(40,40,|x,y|Rgb([x as u8*3,y as u8*3,87]));
        let filter=Lanczos::new(1.);
        for (x,y) in [(0,0),(7,5),(21,19),(39,39)] {
            assert_eq!(filter.sample(&img,x as f32+0.5,y as f32+0.5),img.get_pixel(x,y).0);
        }
        let flat=RgbImage::from_pixel(100,100,Rgb([23,111,205]));
        let r=Region{cx:50.,cy:50.,width:60.,height:40.,angle:0.123,turns:0};
        for reduction in [1,2,4,8] {
            let out=crop_scaled(&flat,&r,reduction as f32);
            assert_eq!(out.dimensions(),((60.0_f32/reduction as f32).round() as u32,(40.0_f32/reduction as f32).round() as u32));
            assert!(out.pixels().all(|p|p.0==[23,111,205]));
        }
    }
    #[test]
    fn half_resolution_antialiases_checkerboard() {
        for reduction in [2,4,8] {
            // Avoid edge extension at the large support of the 8:1 filter.
            let img=RgbImage::from_fn(160,160,|x,y|Rgb([if (x+y)%2==0 {0}else{255};3]));
            let r=Region::from_rect(40.,40.,120.,120.);
            let out=crop_scaled(&img,&r,reduction as f32);
            assert_eq!(out.dimensions(),(80/reduction,80/reduction));
            assert!(out.pixels().all(|p|(126..=129).contains(&p[0])));
        }
    }
    #[test]
    fn white_is_empty() {
        assert!(detect(&RgbImage::from_pixel(100,100,Rgb([255,255,255]))).is_empty());
    }
    #[test]
    fn integer_crop_rotation() {
        let img=RgbImage::from_fn(30,40,|x,y|Rgb([x as u8,y as u8,0]));
        let mut r=Region::from_rect(5.,10.,15.,30.);
        let cropped=crop(&img,&r);
        assert_eq!(*cropped.get_pixel(0,0),Rgb([5,10,0]));
        assert_eq!(cropped.dimensions(),(10,20));
        r.turns=1;
        assert_eq!(crop(&img,&r).dimensions(),(20,10));
    }
}
