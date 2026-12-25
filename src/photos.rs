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

pub fn detect(full: &RgbImage) -> Vec<Region> {
    let (fw,fh)=full.dimensions();
    if fw<8 || fh<8 { return Vec::new(); }
    let factor=(1400.0/f32::max(fw as f32,fh as f32)).min(1.0);
    let (w,h)=((fw as f32*factor).round().max(1.0) as u32,(fh as f32*factor).round().max(1.0) as u32);
    let small=image::imageops::resize(full,w,h,FilterType::Triangle);
    let (w,h)=(w as usize,h as usize);
    // Estimate the flatbed lid colour from many samples along all four edges.
    // The median ignores small photos touching single edges.
    let mut channels=[Vec::new(),Vec::new(),Vec::new()];
    let step=((w+h)/600).max(1);
    for x in (0..w).step_by(step) {
        for y in [0,h-1] {
            for c in 0..3 { channels[c].push(small.get_pixel(x as u32,y as u32)[c]); }
        }
    }
    for y in (0..h).step_by(step) {
        for x in [0,w-1] {
            for c in 0..3 { channels[c].push(small.get_pixel(x as u32,y as u32)[c]); }
        }
    }
    let bg:[u8;3]=std::array::from_fn(|c| {
        channels[c].sort_unstable(); channels[c][channels[c].len()/2]
    });
    let mut mask:Vec<bool>=small.pixels().map(|p| {
        (0..3).map(|c|p[c].abs_diff(bg[c])).max().unwrap_or(0)>27
    }).collect();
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
