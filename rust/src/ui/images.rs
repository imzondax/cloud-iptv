//! Posters and logos from the network, shrunk on worker threads and kept in a
//! bounded cache. egui's own loader keeps every image at full size forever,
//! which a library of thousands of posters cannot afford.

use std::collections::{HashMap, VecDeque};
use std::io::Read;
use std::sync::{Arc, Condvar, Mutex};

use eframe::egui::{self, ColorImage, TextureHandle, TextureOptions};

const WORKERS: usize = 6;
/// Up to 300 x 450 x 4 bytes, plus a third for mipmaps: about 720 KB each, so
/// at most around 180 MB. Still far more than one screen of posters.
const KEEP: usize = 250;
const MAX_BYTES: u64 = 8 * 1024 * 1024;
/// Shrunk to fit, which is enough for a 200 point wide poster on a 1.5x screen.
const MAX_SIZE: (u32, u32) = (300, 450);
/// Mipmapped, so a 300 px image drawn at 50 px stays crisp rather than grainy.
const SMOOTH: TextureOptions = TextureOptions { mipmap_mode: Some(egui::TextureFilter::Linear), ..TextureOptions::LINEAR };

enum Entry {
    Loading,
    Ready(TextureHandle),
    Failed,
}

struct Queue {
    /// Newest first, so what is on screen now loads before what scrolled past.
    jobs: Mutex<Vec<String>>,
    ready: Condvar,
    done: Mutex<Vec<(String, Option<ColorImage>)>>,
}

pub struct Images {
    entries: HashMap<String, Entry>,
    /// Least recently used first.
    order: VecDeque<String>,
    queue: Arc<Queue>,
}

impl Images {
    pub fn new(ctx: &egui::Context) -> Self {
        let queue = Arc::new(Queue { jobs: Mutex::new(Vec::new()), ready: Condvar::new(), done: Mutex::new(Vec::new()) });
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(std::time::Duration::from_secs(20)))
            .build()
            .into();
        for _ in 0..WORKERS {
            let (queue, ctx, agent) = (queue.clone(), ctx.clone(), agent.clone());
            std::thread::spawn(move || {
                loop {
                    let url = {
                        let mut jobs = queue.jobs.lock().unwrap();
                        while jobs.is_empty() {
                            jobs = queue.ready.wait(jobs).unwrap();
                        }
                        jobs.pop().unwrap()
                    };
                    let image = fetch(&agent, &url);
                    queue.done.lock().unwrap().push((url, image));
                    ctx.request_repaint();
                }
            });
        }
        Self { entries: HashMap::new(), order: VecDeque::new(), queue }
    }

    /// The image, once loaded. `None` while loading or when it failed.
    pub fn get(&mut self, ctx: &egui::Context, url: &str) -> Option<TextureHandle> {
        self.collect(ctx);
        match self.entries.get(url) {
            Some(Entry::Ready(texture)) => {
                let texture = texture.clone();
                if let Some(i) = self.order.iter().rposition(|u| u == url) {
                    let u = self.order.remove(i).unwrap();
                    self.order.push_back(u);
                }
                Some(texture)
            }
            Some(Entry::Loading | Entry::Failed) => None,
            None => {
                if !(url.starts_with("http://") || url.starts_with("https://")) {
                    self.entries.insert(url.to_string(), Entry::Failed);
                    return None;
                }
                self.entries.insert(url.to_string(), Entry::Loading);
                self.queue.jobs.lock().unwrap().push(url.to_string());
                self.queue.ready.notify_one();
                None
            }
        }
    }

    /// Requests that scrolled out of view before a worker took them are
    /// dropped, so a fast scroll does not leave a long queue behind.
    pub fn forget_queued(&mut self) {
        let dropped: Vec<String> = std::mem::take(&mut *self.queue.jobs.lock().unwrap());
        for url in dropped {
            self.entries.remove(&url);
        }
    }

    fn collect(&mut self, ctx: &egui::Context) {
        let done: Vec<_> = std::mem::take(&mut *self.queue.done.lock().unwrap());
        for (url, image) in done {
            let entry = match image {
                Some(image) => Entry::Ready(ctx.load_texture(&url, image, SMOOTH)),
                None => Entry::Failed,
            };
            self.entries.insert(url.clone(), entry);
            self.order.push_back(url);
        }
        while self.order.len() > KEEP {
            if let Some(old) = self.order.pop_front() {
                self.entries.remove(&old);
            }
        }
    }
}

fn fetch(agent: &ureq::Agent, url: &str) -> Option<ColorImage> {
    let response = agent.get(url).call().ok()?;
    if response.status() != 200 {
        return None;
    }
    let mut bytes = Vec::new();
    response.into_body().into_reader().take(MAX_BYTES).read_to_end(&mut bytes).ok()?;
    decode(&bytes)
}

/// Bounded, since the bytes come from whatever a playlist points at.
fn decode(bytes: &[u8]) -> Option<ColorImage> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(256 * 1024 * 1024);
    reader.limits(limits);
    let image = reader.decode().ok()?;
    // A proper filter rather than `thumbnail`'s fast one, and never enlarged.
    let image = if image.width() > MAX_SIZE.0 || image.height() > MAX_SIZE.1 {
        image.resize(MAX_SIZE.0, MAX_SIZE.1, image::imageops::FilterType::CatmullRom)
    } else {
        image
    }
    .to_rgba8();
    let size = [image.width() as usize, image.height() as usize];
    Some(ColorImage::from_rgba_unmultiplied(size, image.as_raw()))
}

/// The part of a texture that fills `target` without distortion (cover).
pub fn cover_uv(texture: &TextureHandle, target: egui::Vec2) -> egui::Rect {
    let size = texture.resolution_vec2();
    let (scale_x, scale_y) = (target.x / size.x, target.y / size.y);
    let scale = scale_x.max(scale_y);
    let visible = egui::vec2(target.x / scale / size.x, target.y / scale / size.y);
    egui::Rect::from_center_size(egui::pos2(0.5, 0.5), visible)
}

/// The size `texture` takes when fitted inside `target` (contain).
pub fn contain_size(texture: &TextureHandle, target: egui::Vec2) -> egui::Vec2 {
    let size = texture.resolution_vec2();
    size * (target.x / size.x).min(target.y / size.y)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_and_shrinks_a_png() {
        let mut png = Vec::new();
        let big = image::RgbaImage::from_pixel(1200, 1800, image::Rgba([255, 0, 0, 255]));
        big.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
        let shrunk = decode(&png).unwrap();
        assert_eq!(shrunk.size(), [300, 450]);
        let mut small = Vec::new();
        image::RgbaImage::new(64, 32).write_to(&mut std::io::Cursor::new(&mut small), image::ImageFormat::Png).unwrap();
        assert_eq!(decode(&small).unwrap().size(), [64, 32], "small logos keep their size");
    }

    #[test]
    fn rejects_garbage() {
        assert!(decode(b"<html>not an image</html>").is_none());
    }
}
