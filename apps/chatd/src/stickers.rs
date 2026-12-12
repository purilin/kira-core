//! User-approved pictures only. The index never grants arbitrary path access.
use chat_core::media::{ImageMime, MAX_IMAGE_BYTES};
use sha2::{Digest, Sha256};

pub(crate) const LIMIT: u64 = MAX_IMAGE_BYTES as u64;
pub(crate) fn checksum(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}
pub(crate) async fn validate(bytes: Vec<u8>) -> Result<(Vec<u8>, String, &'static str), ()> {
    if bytes.len() > MAX_IMAGE_BYTES {
        return Err(());
    }
    let mime = match image::guess_format(&bytes) {
        Ok(image::ImageFormat::Png) => ImageMime::Png,
        Ok(image::ImageFormat::Jpeg) => ImageMime::Jpeg,
        Ok(image::ImageFormat::WebP) => ImageMime::Webp,
        _ => return Err(()),
    };
    let bytes = crate::platforms::media::validate_image(bytes, mime)
        .await
        .map_err(|_| ())?;
    let digest = checksum(&bytes);
    Ok((bytes, digest, mime.as_str()))
}
