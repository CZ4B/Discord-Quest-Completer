//! Public Discord quest images, loaded on demand with a bounded worker pool.
use eframe::egui::{self, ColorImage, TextureHandle};
use std::{
    collections::HashMap,
    io::{Cursor, Read},
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, SyncSender},
    },
    time::{Duration, Instant},
};

const MAX_BYTES: u64 = 4 * 1024 * 1024;
const MAX_TEXTURES: usize = 96;

pub fn asset_url(path: &str) -> Option<String> {
    let parts: Vec<_> = path.split('/').collect();
    if parts.len() != 3
        || parts[0] != "quests"
        || parts[1].is_empty()
        || !parts[1].bytes().all(|byte| byte.is_ascii_digit())
        || parts[2].is_empty()
        || !parts[2]
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte))
        || ![".png", ".jpg", ".jpeg"]
            .iter()
            .any(|extension| parts[2].to_ascii_lowercase().ends_with(extension))
    {
        return None;
    }
    Some(format!("https://cdn.discordapp.com/{path}"))
}

enum Entry {
    Loading,
    Ready(TextureHandle, u64),
    Failed(Instant),
}

pub struct QuestArtwork {
    requests: SyncSender<String>,
    results: Receiver<(String, Option<ColorImage>)>,
    entries: HashMap<String, Entry>,
    clock: u64,
}

impl QuestArtwork {
    pub fn new(ctx: &egui::Context, offline: bool) -> Self {
        let (requests, receiver) = mpsc::sync_channel::<String>(32);
        let (sender, results) = mpsc::channel();
        let receiver = Arc::new(Mutex::new(receiver));
        for _ in 0..4 {
            let (receiver, sender, ctx) = (receiver.clone(), sender.clone(), ctx.clone());
            std::thread::spawn(move || {
                let client = if offline {
                    None
                } else {
                    reqwest::blocking::Client::builder()
                        .redirect(reqwest::redirect::Policy::none())
                        .connect_timeout(Duration::from_secs(4))
                        .timeout(Duration::from_secs(12))
                        .build()
                        .ok()
                };
                loop {
                    let Ok(Ok(path)) = receiver.lock().map(|receiver| receiver.recv()) else {
                        break;
                    };
                    let image = client.as_ref().and_then(|client| download(client, &path));
                    if sender.send((path, image)).is_err() {
                        break;
                    }
                    ctx.request_repaint();
                }
            });
        }
        Self {
            requests,
            results,
            entries: HashMap::new(),
            clock: 0,
        }
    }

    pub fn receive(&mut self, ctx: &egui::Context) {
        while let Ok((path, image)) = self.results.try_recv() {
            let entry = image.map_or_else(
                || Entry::Failed(Instant::now()),
                |image| {
                    Entry::Ready(
                        ctx.load_texture(
                            format!("quest-{path}"),
                            image,
                            egui::TextureOptions::LINEAR,
                        ),
                        self.clock,
                    )
                },
            );
            self.entries.insert(path, entry);
        }
        while self
            .entries
            .values()
            .filter(|entry| matches!(entry, Entry::Ready(..)))
            .count()
            > MAX_TEXTURES
        {
            let oldest = self
                .entries
                .iter()
                .filter_map(|(path, entry)| match entry {
                    Entry::Ready(_, used) => Some((path.clone(), *used)),
                    _ => None,
                })
                .min_by_key(|(_, used)| *used)
                .map(|(path, _)| path);
            if let Some(path) = oldest {
                self.entries.remove(&path);
            } else {
                break;
            }
        }
    }

    pub fn texture(&mut self, path: Option<&str>) -> Option<TextureHandle> {
        let path = path?;
        asset_url(path)?;
        self.clock = self.clock.wrapping_add(1);
        match self.entries.get_mut(path) {
            Some(Entry::Ready(texture, used)) => {
                *used = self.clock;
                return Some(texture.clone());
            }
            Some(Entry::Loading) => return None,
            Some(Entry::Failed(at)) if at.elapsed() < Duration::from_secs(300) => return None,
            _ => {}
        }
        if self.requests.try_send(path.to_owned()).is_ok() {
            self.entries.insert(path.to_owned(), Entry::Loading);
        }
        None
    }

    pub fn retry_failed(&mut self) {
        self.entries
            .retain(|_, entry| !matches!(entry, Entry::Failed(_)));
    }
}

fn download(client: &reqwest::blocking::Client, path: &str) -> Option<ColorImage> {
    let response = client
        .get(asset_url(path)?)
        .send()
        .ok()?
        .error_for_status()
        .ok()?;
    let mut bytes = Vec::new();
    response.take(MAX_BYTES + 1).read_to_end(&mut bytes).ok()?;
    decode(&bytes)
}

fn decode(bytes: &[u8]) -> Option<ColorImage> {
    if bytes.len() as u64 > MAX_BYTES {
        return None;
    }
    let mut reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    limits.max_alloc = Some(64 * 1024 * 1024);
    reader.limits(limits);
    let mut image = reader.decode().ok()?.thumbnail(800, 450).into_rgba8();
    if image.get_pixel(0, 0)[3] == 0 {
        let (mut left, mut top, mut right, mut bottom) = (image.width(), image.height(), 0, 0);
        for (x, y, pixel) in image.enumerate_pixels() {
            if pixel[3] > 8 {
                left = left.min(x);
                top = top.min(y);
                right = right.max(x);
                bottom = bottom.max(y);
            }
        }
        if left <= right && top <= bottom {
            image =
                image::imageops::crop_imm(&image, left, top, right - left + 1, bottom - top + 1)
                    .to_image();
        }
    }
    Some(ColorImage::from_rgba_unmultiplied(
        [image.width() as usize, image.height() as usize],
        &image,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn artwork_paths_cannot_send_tokens_or_request_other_hosts() {
        assert_eq!(
            asset_url("quests/123/banner_720.jpg").unwrap(),
            "https://cdn.discordapp.com/quests/123/banner_720.jpg"
        );
        for path in [
            "PLACEHOLDER",
            "https://example.com/x.png",
            "quests/123/../x.png",
            "quests/123/x.png?token=secret",
            "quests/123/x.mp4",
            "quests/abc/x.png",
        ] {
            assert!(asset_url(path).is_none());
        }
    }

    #[test]
    fn corrupt_or_oversized_images_have_a_fallback() {
        assert!(decode(b"not an image").is_none());
        assert!(decode(&vec![0; MAX_BYTES as usize + 1]).is_none());
        assert!(decode(include_bytes!("../assets/app-icon.png")).is_some());
    }
}
