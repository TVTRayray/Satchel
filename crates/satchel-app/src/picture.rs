//! 图片：按 2048 像素切块上传，并预先备好逐级缩小一半的副本，离开时从显存移除。
//!
//! GPUI 把整张图放进一张纹理，边长超过显卡上限会失败；它也只有双线性采样，大图直接缩到很小会花。
//! 有了逐级副本，任何显示比例都能找到一份只需再缩小不到一半的。

use gpui_kit::{Bounds, Corners, Pixels, Point, RenderImage, Window, point, px, size};
use image::{DynamicImage, Frame, ImageDecoder, ImageError, ImageReader, RgbaImage, metadata::Orientation};
use std::{
    fs::File,
    io::{BufReader, ErrorKind},
    sync::Arc,
};

const TILE: u32 = 2048;
/// 解码后超过这个大小就不打开，免得占满内存（约 2.6 亿像素）。
const MAX_BYTES: u64 = 1 << 30;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Zoom {
    FitWidth,
    Percent(u32),
}

struct Tile {
    /// 在这一级里的像素范围。
    area: Bounds<u32>,
    image: Arc<RenderImage>,
    on_gpu: bool,
}

/// 缩小到 1/2ⁿ 的一份。
struct Level {
    width: u32,
    tiles: Vec<Tile>,
}

pub struct Picture {
    pub width: u32,
    pub height: u32,
    /// 从原尺寸开始，每级减半。
    levels: Vec<Level>,
    pub zoom: Zoom,
    /// 图片左上角相对视口左上角的位置。
    offset: Point<Pixels>,
    viewport: Bounds<Pixels>,
}

impl Picture {
    pub fn decode(file: File) -> Result<Picture, String> {
        let mut reader = ImageReader::new(BufReader::new(file)).with_guessed_format().map_err(|e| e.to_string())?;
        let why = |e: ImageError| match e {
            ImageError::Unsupported(_) => "认不出图片格式".to_owned(),
            ImageError::Limits(_) => "图片太大".to_owned(),
            ImageError::IoError(e) if e.kind() != ErrorKind::UnexpectedEof => e.to_string(),
            _ => "内容不完整或已损坏".to_owned(),
        };
        let mut limits = image::Limits::no_limits();
        limits.max_alloc = Some(MAX_BYTES);
        reader.limits(limits);
        let mut decoder = reader.into_decoder().map_err(why)?;
        if decoder.total_bytes() > MAX_BYTES {
            let (w, h) = decoder.dimensions();
            return Err(format!("有 {w}×{h} 像素，太大了"));
        }
        // 手机照片靠这个标记摆正。
        let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
        let mut image = DynamicImage::from_decoder(decoder).map_err(why)?;
        image.apply_orientation(orientation);
        Ok(Picture::new(image.into_rgba8()))
    }

    fn new(mut image: RgbaImage) -> Picture {
        let (width, height) = image.dimensions();
        // 纹理要 BGRA。
        for pixel in image.chunks_exact_mut(4) {
            pixel.swap(0, 2);
        }
        let mut levels = Vec::new();
        loop {
            let (w, h) = image.dimensions();
            levels.push(Level { width: w, tiles: tiles(&image) });
            if w.max(h) <= 512 {
                break;
            }
            image = half(&image);
        }
        Picture { width, height, levels, zoom: Zoom::FitWidth, offset: Point::default(), viewport: Bounds::default() }
    }

    /// 一个图片像素占多少逻辑像素。100% 是一个图片像素对一个屏幕物理像素。
    fn scale(&self, factor: f32) -> f32 {
        match self.zoom {
            // 小图不放大。
            Zoom::FitWidth => (f32::from(self.viewport.size.width) / self.width as f32).min(1. / factor),
            Zoom::Percent(p) => p as f32 / 100. / factor,
        }
    }

    /// 现在显示的比例，100 表示原始大小。
    pub fn percent(&self, factor: f32) -> u32 {
        (self.scale(factor) * factor * 100.).round() as u32
    }

    pub fn set_zoom(&mut self, zoom: Zoom, factor: f32) {
        // 视口中心对着的图片位置不动。
        let center = point(self.viewport.size.width / 2., self.viewport.size.height / 2.);
        let old = self.scale(factor);
        let at = (center - self.offset).map(|v| f32::from(v) / old);
        self.zoom = zoom;
        let new = self.scale(factor);
        self.offset = if zoom == Zoom::FitWidth {
            Point::default()
        } else {
            point(center.x - px(at.x * new), center.y - px(at.y * new))
        };
        self.clamp(factor);
    }

    /// 文件内容更新后，沿用原来的缩放和位置。
    pub fn adopt(&mut self, old: &Picture) {
        (self.zoom, self.offset, self.viewport) = (old.zoom, old.offset, old.viewport);
    }

    pub fn pan(&mut self, delta: Point<Pixels>, factor: f32) {
        self.offset += delta;
        self.clamp(factor);
    }

    /// 键盘翻页用。
    pub fn page(&self) -> Pixels {
        self.viewport.size.height * 0.9
    }

    fn clamp(&mut self, factor: f32) {
        let s = self.scale(factor);
        // 比视口小就居中（纵向靠上），否则不让边缘离开视口。
        let axis = |offset: Pixels, view: Pixels, content: f32, spare: f32| {
            let slack = f32::from(view) - content;
            if slack >= 0. { px(slack * spare) } else { px(f32::from(offset).clamp(slack, 0.)) }
        };
        self.offset = point(
            axis(self.offset.x, self.viewport.size.width, self.width as f32 * s, 0.5),
            axis(self.offset.y, self.viewport.size.height, self.height as f32 * s, 0.),
        );
    }

    /// 用哪一级：够清楚的里面最小的。
    fn level(&self, shown_width: f32) -> usize {
        self.levels.iter().rposition(|l| l.width as f32 >= shown_width - 0.5).unwrap_or(0)
    }

    /// 返回显示区域的宽度是否变了：变了的话，界面上写的比例要更新。
    pub fn paint(&mut self, bounds: Bounds<Pixels>, window: &mut Window) -> bool {
        let factor = window.scale_factor();
        let resized = self.viewport.size.width != bounds.size.width;
        self.viewport = bounds;
        self.clamp(factor);
        // 换算成物理像素再取整，相邻两块共用同一条边，不会露出缝。
        let s = self.scale(factor) * factor;
        let chosen = self.level(self.width as f32 * s);
        let origin = (bounds.origin + self.offset).map(|v| (f32::from(v) * factor).round());
        for (i, level) in self.levels.iter_mut().enumerate() {
            let s = s * self.width as f32 / level.width as f32;
            for tile in &mut level.tiles {
                let edge = |v: u32| (v as f32 * s).round();
                let from = tile.area.origin;
                let to = tile.area.bottom_right();
                let at = Bounds::from_corners(
                    point(px((origin.x + edge(from.x)) / factor), px((origin.y + edge(from.y)) / factor)),
                    point(px((origin.x + edge(to.x)) / factor), px((origin.y + edge(to.y)) / factor)),
                );
                if i == chosen && at.intersects(&bounds) {
                    let painted =
                        window.paint_image(bounds, at, Corners::default(), tile.image.clone(), 0, false).is_ok();
                    tile.on_gpu |= painted;
                } else if std::mem::take(&mut tile.on_gpu) {
                    _ = window.drop_image(tile.image.clone());
                }
            }
        }
        resized
    }

    /// 离开这个文件时必须调用：只丢掉 `Arc` 不会释放显存。
    pub fn release(&mut self, window: &mut Window) {
        for tile in self.levels.drain(..).flat_map(|l| l.tiles) {
            if tile.on_gpu {
                _ = window.drop_image(tile.image);
            }
        }
    }
}

/// 每 2×2 个像素取平均。通用的缩放函数处理大图要慢好几倍。
fn half(image: &RgbaImage) -> RgbaImage {
    let (width, height) = image.dimensions();
    let (w, h) = ((width / 2).max(1), (height / 2).max(1));
    let row = |y: u32| {
        let stride = width as usize * 4;
        &image.as_raw()[y.min(height - 1) as usize * stride..][..stride]
    };
    // 只有 1 像素宽时，左右取同一个。
    let right = if width > 1 { 4 } else { 0 };
    let mut out = vec![0; w as usize * h as usize * 4];
    for (y, line) in out.chunks_exact_mut(w as usize * 4).enumerate() {
        let (above, below) = (row(y as u32 * 2), row(y as u32 * 2 + 1));
        for (x, pixel) in line.chunks_exact_mut(4).enumerate() {
            let (a, b) = (&above[x * 8..][..right + 4], &below[x * 8..][..right + 4]);
            for c in 0..4 {
                let sum = a[c] as u16 + a[right + c] as u16 + b[c] as u16 + b[right + c] as u16;
                pixel[c] = ((sum + 2) / 4) as u8;
            }
        }
    }
    RgbaImage::from_raw(w, h, out).expect("长度就是按宽高算的")
}

fn tiles(image: &RgbaImage) -> Vec<Tile> {
    let (width, height) = image.dimensions();
    let mut tiles = Vec::new();
    for y in (0..height).step_by(TILE as usize) {
        for x in (0..width).step_by(TILE as usize) {
            let area = Bounds::new(point(x, y), size(TILE.min(width - x), TILE.min(height - y)));
            let (w, h) = (area.size.width as usize, area.size.height as usize);
            let mut part = Vec::with_capacity(w * h * 4);
            for line in image.as_raw().chunks_exact(width as usize * 4).skip(y as usize).take(h) {
                part.extend_from_slice(&line[x as usize * 4..][..w * 4]);
            }
            let part = RgbaImage::from_raw(w as u32, h as u32, part).expect("长度就是按宽高算的");
            tiles.push(Tile { area, image: Arc::new(RenderImage::new(vec![Frame::new(part)])), on_gpu: false });
        }
    }
    tiles
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture(width: u32, height: u32, view: (f32, f32)) -> Picture {
        let mut p = Picture::new(RgbaImage::new(width, height));
        p.viewport = Bounds::new(Point::default(), size(px(view.0), px(view.1)));
        p
    }

    #[test]
    fn levels_cover_every_scale_without_large_reductions() {
        let p = picture(5000, 3000, (800., 600.));
        assert_eq!(p.levels.iter().map(|l| l.width).collect::<Vec<_>>(), [5000, 2500, 1250, 625, 312]);
        assert_eq!(p.levels[0].tiles.len(), 6);
        assert_eq!(p.levels[p.level(800.)].width, 1250);
        assert_eq!(p.levels[p.level(5000.)].width, 5000);
        assert_eq!(p.levels[p.level(10000.)].width, 5000);
    }

    #[test]
    fn smaller_copies_are_averages() {
        // 5×3，奇数边舍去最后一列和一行。
        let image = RgbaImage::from_fn(5, 3, |x, y| image::Rgba([(x * 10) as u8, (y * 100) as u8, 7, 255]));
        let small = half(&image);
        assert_eq!(small.dimensions(), (2, 1));
        assert_eq!((small.get_pixel(0, 0).0, small.get_pixel(1, 0).0), ([5, 50, 7, 255], [25, 50, 7, 255]));
        assert_eq!(half(&RgbaImage::new(1, 9)).dimensions(), (1, 4));
        assert_eq!(half(&RgbaImage::new(9, 1)).dimensions(), (4, 1));
    }

    #[test]
    fn hundred_percent_is_one_physical_pixel() {
        let mut p = picture(1000, 500, (400., 300.));
        assert_eq!((p.percent(1.), p.percent(2.)), (40, 80));
        p.set_zoom(Zoom::Percent(100), 2.);
        assert_eq!((p.scale(2.), p.percent(2.)), (0.5, 100));
        // 小图适合宽度时不放大。
        assert_eq!(picture(100, 100, (400., 300.)).percent(1.), 100);
    }

    #[test]
    fn panning_stops_at_the_edges() {
        let mut p = picture(1000, 1000, (400., 300.));
        p.set_zoom(Zoom::Percent(100), 1.);
        p.pan(point(px(9999.), px(9999.)), 1.);
        assert_eq!(p.offset, point(px(0.), px(0.)));
        p.pan(point(px(-9999.), px(-9999.)), 1.);
        assert_eq!(p.offset, point(px(-600.), px(-700.)));
        p.set_zoom(Zoom::FitWidth, 1.);
        assert_eq!(p.offset, point(px(0.), px(0.)));
    }
}
