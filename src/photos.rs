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
    pub fn contains(&self, x: f32, y: f32) -> bool {
        let (s,c) = self.angle.sin_cos();
        let (dx,dy) = (x-self.cx, y-self.cy);
        (c*dx+s*dy).abs() <= self.width/2.0 && (-s*dx+c*dy).abs() <= self.height/2.0
    }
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
    // The true photograph edges are approximately straight. Search the orientation
    // of the smallest enclosing rectangle rather than rotating the whole scan.
    let mut best = (f32::INFINITY, Region::from_rect(0.,0.,0.,0.));
    for deg in -45..45 {
        let a = (deg as f32).to_radians();
        let (s,c) = a.sin_cos();
        let (mut l,mut r,mut t,mut b) = (f32::INFINITY, f32::NEG_INFINITY, f32::INFINITY,f32::NEG_INFINITY);
        for &(x,y) in points {
            let (u,v) = (c*x+s*y,-s*x+c*y);
            l=l.min(u);r=r.max(u);t=t.min(v);b=b.max(v);
        }
        let area=(r-l)*(b-t);
        if area < best.0 {
            let (u,v)=((l+r)/2.,(t+b)/2.);
            best=(area,Region{cx:c*u-s*v,cy:s*u+c*v,width:r-l+2.,height:b-t+2.,angle:a,turns:0});
        }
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
        result.push(r);
    }
    result.sort_by(|a,b| {
        // Read photos in rows from top to bottom, then from left to right.
        let ra=(a.cy/((fh as f32/15.).max(1.))).round() as i32;
        let rb=(b.cy/((fh as f32/15.).max(1.))).round() as i32;
        ra.cmp(&rb).then_with(||a.cx.total_cmp(&b.cx))
    });
    result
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
pub fn crop(img: &RgbImage,r:&Region) -> RgbImage {
    let (w,h)=(r.width.round().max(1.) as u32,r.height.round().max(1.) as u32);
    // Exact integer crops are lossless; tilted crops need one interpolation.
    let out=if r.angle.abs()<0.00001
        && r.cx-r.width/2.>=0. && r.cy-r.height/2.>=0.
        && (r.cx-r.width/2.).round() as u32+w<=img.width()
        && (r.cy-r.height/2.).round() as u32+h<=img.height()
    {
        image::imageops::crop_imm(img,(r.cx-r.width/2.).round() as u32,(r.cy-r.height/2.).round() as u32,w,h).to_image()
    }else{
        let mut out=RgbImage::new(w,h);
        let (s,c)=r.angle.sin_cos();
        for (x,y,p) in out.enumerate_pixels_mut() {
            let u=(x as f32+0.5)/w as f32*r.width-r.width/2.;
            let v=(y as f32+0.5)/h as f32*r.height-r.height/2.;
            *p=bilinear(img,r.cx+c*u-s*v,r.cy+s*u+c*v);
        }
        out
    };
    match r.turns%4 {1=>image::imageops::rotate90(&out),2=>image::imageops::rotate180(&out),3=>image::imageops::rotate270(&out),_=>out}
}

#[cfg(test)]
mod tests {
    use super::*;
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
