//! Downloads avatars and inline images through matrix-sdk and keeps decoded
//! `gpui::Image`s in memory. Views observe the cache entity and re-render
//! when something arrives.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use gpui::{Context, Image, ImageFormat};
use matrix_sdk::ruma::OwnedMxcUri;

use crate::matrix::types::MediaRef;
use crate::runtime;

#[derive(Default)]
pub struct MediaCache {
    images: HashMap<String, Arc<Image>>,
    pending: HashSet<String>,
    failed: HashSet<String>,
}

fn format_of(bytes: &[u8]) -> Option<ImageFormat> {
    match image::guess_format(bytes).ok()? {
        image::ImageFormat::Png => Some(ImageFormat::Png),
        image::ImageFormat::Jpeg => Some(ImageFormat::Jpeg),
        image::ImageFormat::Gif => Some(ImageFormat::Gif),
        image::ImageFormat::WebP => Some(ImageFormat::Webp),
        image::ImageFormat::Bmp => Some(ImageFormat::Bmp),
        image::ImageFormat::Tiff => Some(ImageFormat::Tiff),
        _ => None,
    }
}

impl MediaCache {
    pub fn get(&self, key: &str) -> Option<Arc<Image>> {
        self.images.get(key).cloned()
    }

    pub fn clear(&mut self) {
        self.images.clear();
        self.pending.clear();
        self.failed.clear();
    }

    fn start(&mut self, key: &str) -> bool {
        if self.images.contains_key(key) || self.pending.contains(key) || self.failed.contains(key) {
            return false;
        }
        self.pending.insert(key.to_owned());
        true
    }

    fn finish(&mut self, key: String, bytes: anyhow::Result<Vec<u8>>, cx: &mut Context<Self>) {
        self.pending.remove(&key);
        match bytes.ok().and_then(|b| format_of(&b).map(|f| (f, b))) {
            Some((format, bytes)) => {
                self.images.insert(key, Arc::new(Image::from_bytes(format, bytes)));
            }
            None => {
                self.failed.insert(key);
            }
        }
        cx.notify();
    }

    pub fn avatar(&mut self, mxc: &OwnedMxcUri, cx: &mut Context<Self>) -> Option<Arc<Image>> {
        let key = format!("avatar:{mxc}");
        if let Some(img) = self.images.get(&key) {
            return Some(img.clone());
        }
        if self.start(&key) {
            let Some(service) = super::service(cx) else { return None };
            let mxc = mxc.clone();
            cx.spawn(async move |this, cx| {
                let result = runtime::run(async move { service.avatar_bytes(mxc, 96).await }).await;
                let _ = this.update(cx, |this, cx| this.finish(key, result, cx));
            })
            .detach();
        }
        None
    }

    pub fn thumbnail(&mut self, id: &str, source: &MediaRef, cx: &mut Context<Self>) -> Option<Arc<Image>> {
        let key = format!("thumb:{id}");
        if let Some(img) = self.images.get(&key) {
            return Some(img.clone());
        }
        if self.start(&key) {
            let Some(service) = super::service(cx) else { return None };
            let source = source.clone();
            cx.spawn(async move |this, cx| {
                let result = runtime::run(async move { service.media_thumbnail(source, 800).await }).await;
                let _ = this.update(cx, |this, cx| this.finish(key, result, cx));
            })
            .detach();
        }
        None
    }

    /// Load arbitrary local image bytes (e.g. avatar preview).
    pub fn insert_bytes(&mut self, key: String, bytes: Vec<u8>, cx: &mut Context<Self>) {
        self.finish(key, Ok(bytes), cx);
    }
}
