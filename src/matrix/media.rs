//! Media download through matrix-sdk (authenticated media endpoints when the
//! server supports them; encrypted attachments are decrypted by the SDK).

use std::path::PathBuf;

use anyhow::{Context as _, Result, anyhow};
use matrix_sdk::{
    media::{MediaFormat, MediaRequestParameters, MediaThumbnailSettings},
    ruma::{
        OwnedMxcUri, UInt,
        api::client::media::get_content_thumbnail::v3::Method,
        events::room::MediaSource,
    },
};

use super::{MatrixService, types::*};

impl MatrixService {
    /// Full media content.
    pub async fn media_bytes(&self, source: MediaRef) -> Result<Vec<u8>> {
        let request = MediaRequestParameters { source: (*source.0).clone(), format: MediaFormat::File };
        Ok(self.client.media().get_media_content(&request, true).await?)
    }

    /// Thumbnail suitable for inline display. Encrypted media has no server
    /// thumbnails, so the full file is fetched and decrypted instead.
    pub async fn media_thumbnail(&self, source: MediaRef, size: u32) -> Result<Vec<u8>> {
        let format = match &*source.0 {
            MediaSource::Plain(_) => MediaFormat::Thumbnail(MediaThumbnailSettings::with_method(
                Method::Scale,
                UInt::from(size),
                UInt::from(size),
            )),
            MediaSource::Encrypted(_) => MediaFormat::File,
        };
        let request = MediaRequestParameters { source: (*source.0).clone(), format };
        match self.client.media().get_media_content(&request, true).await {
            Ok(bytes) => Ok(bytes),
            Err(_) => self.media_bytes(source).await,
        }
    }

    /// Avatar thumbnail (crop) for an mxc:// URI.
    pub async fn avatar_bytes(&self, mxc: OwnedMxcUri, size: u32) -> Result<Vec<u8>> {
        let request = MediaRequestParameters {
            source: MediaSource::Plain(mxc),
            format: MediaFormat::Thumbnail(MediaThumbnailSettings::with_method(
                Method::Crop,
                UInt::from(size),
                UInt::from(size),
            )),
        };
        Ok(self.client.media().get_media_content(&request, true).await?)
    }

    pub async fn save_media(&self, source: MediaRef, path: PathBuf) -> Result<()> {
        let bytes = self.media_bytes(source).await?;
        tokio::fs::write(&path, bytes).await.context("ファイルを保存できません")?;
        Ok(())
    }

    /// URL preview through the homeserver (the client never fetches the page
    /// itself). Uses the authenticated endpoint when available.
    pub async fn link_preview(&self, url: String) -> Result<LinkPreview> {
        let preview = self
            .client
            .media()
            .get_media_preview(&url, None)
            .await
            .map_err(|e| anyhow!("{e}"))?;
        let data: serde_json::Map<String, serde_json::Value> =
            preview.and_then(|raw| serde_json::from_str(raw.get()).ok()).unwrap_or_default();
        let get = |key: &str| -> Option<String> { data.get(key).and_then(|v| v.as_str()).map(|s| s.to_owned()) };
        Ok(LinkPreview {
            url,
            title: get("og:title"),
            description: get("og:description"),
            site_name: get("og:site_name"),
        })
    }
}
