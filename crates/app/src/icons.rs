//! The pictures of charts from the internet. They are made small at once, because some have thousands of pixels.

use std::collections::HashMap;
use std::io::Cursor;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::*;
use image::{Frame, ImageReader, Limits};
use rens_core::actions::ask;
use rens_core::http;
use tokio::sync::Semaphore;

use crate::store::store;

/// A larger file is not an icon.
const LIMIT: usize = 5 << 20;

pub struct Icons {
    /// The longest side in pixels of the screen.
    size: u32,
    /// `None` while a picture loads, and when it cannot be shown.
    images: HashMap<String, Option<Arc<RenderImage>>>,
    /// A quick scroll must not open hundreds of connections.
    places: Arc<Semaphore>,
    work: Vec<Task<()>>,
}

impl Icons {
    pub fn new(size: u32, cx: &mut Context<Self>) -> Self {
        // The window keeps a picture until it is told that nobody shows it.
        cx.on_release(|this, cx| this.images.drain().filter_map(|(_, image)| image).for_each(|image| cx.drop_image(image, None))).detach();
        Self { size, images: HashMap::new(), places: Arc::new(Semaphore::new(8)), work: Vec::new() }
    }

    /// The picture, when it is here. The first call loads it, and a notification tells its arrival.
    pub fn get(&mut self, url: &str, cx: &mut Context<Self>) -> Option<Arc<RenderImage>> {
        if let Some(image) = self.images.get(url) {
            return image.clone();
        }
        self.images.insert(url.to_owned(), None);
        // Freelens also shows the icon of Helm in place of a drawing.
        if !(url.starts_with("https://") || url.starts_with("http://")) || url.to_ascii_lowercase().ends_with(".svg") {
            return None;
        }
        let (net, places, size, url) = (store(cx).read(cx).net(cx), self.places.clone(), self.size, url.to_owned());
        self.work.push(cx.spawn(async move |this, cx| {
            let Ok(net) = net.await else { return };
            let asked = url.clone();
            let bytes = ask(async move {
                // It fails only for a closed semaphore, and this one stays open.
                let _place = places.acquire().await;
                http::get(&asked, &net, LIMIT, Duration::from_secs(20)).await
            });
            // The default icon stays in place of a picture that cannot be loaded or read.
            let Ok(bytes) = bytes.await else { return };
            let Some(image) = cx.background_spawn(async move { small(&bytes, size) }).await else { return };
            _ = this.update(cx, |this, cx| {
                this.images.insert(url, Some(Arc::new(image)));
                cx.notify();
            });
        }));
        None
    }
}

pub fn small(bytes: &[u8], size: u32) -> Option<RenderImage> {
    let mut reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format().ok()?;
    let mut limits = Limits::default();
    (limits.max_image_width, limits.max_image_height, limits.max_alloc) = (Some(8192), Some(8192), Some(256 << 20));
    reader.limits(limits);
    let image = reader.decode().ok()?;
    let mut pixels = if image.width().max(image.height()) > size { image.thumbnail(size, size) } else { image }.into_rgba8();
    // The window wants blue first.
    pixels.pixels_mut().for_each(|p| p.0.swap(0, 2));
    Some(RenderImage::new(vec![Frame::new(pixels)]))
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    #[test]
    fn a_picture_becomes_small() {
        let mut png = Vec::new();
        image::RgbaImage::from_pixel(400, 100, image::Rgba([255, 0, 9, 255])).write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
        let small = super::small(&png, 48).unwrap();
        assert_eq!((small.size(0).width.0, small.size(0).height.0), (48, 12));
        assert_eq!(small.as_bytes(0).unwrap()[..4], [9, 0, 255, 255]);
        assert!(super::small(b"<svg/>", 48).is_none() && super::small(&png[..60], 48).is_none());
    }
}
