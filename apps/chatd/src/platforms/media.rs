//! State and limits for one authenticated platform upload.

use chat_core::{
    catalog::Scope,
    media::{
        AttachmentSource, ImageMime, ImageRequest, ImageStatus, MAX_IMAGE_BYTES, MAX_IMAGE_PIXELS,
    },
    permissions::ActionAuthorization,
};
use image::{ImageDecoder, ImageError, ImageFormat, ImageReader, Limits};
use serde_json::{Value, json};
use std::io::Cursor;
use tokio::sync::{Semaphore, oneshot};
use tokio::time::Instant;
use uuid::Uuid;
use zune_core::{bytestream::ZCursor, options::DecoderOptions};
use zune_jpeg::{JpegDecoder, errors::DecodeErrors};

pub(crate) const MAX_CHUNK_BYTES: usize = 256 * 1024;
pub(crate) const MAX_ATTACHMENT_BYTES: usize = 32 * 1024 * 1024;

#[derive(Clone, Copy, Default, serde::Deserialize)]
#[serde(default)]
pub(crate) struct MediaCapabilities {
    pub(crate) fetch: bool,
    pub(crate) attachments: bool,
}

impl MediaCapabilities {
    pub(crate) fn enabled(self) -> bool {
        self.fetch || self.attachments
    }
}

pub(crate) struct MediaRequest {
    pub(crate) scope: Scope,
    external_event_id: String,
    part_index: usize,
    media_ref: String,
    // Some for a validated model image, None for an opaque attachment transfer.
    pub(super) image_mime: Option<ImageMime>,
}

impl From<&ImageRequest> for MediaRequest {
    fn from(image: &ImageRequest) -> Self {
        Self {
            scope: image.scope.clone(),
            external_event_id: image.external_event_id.clone(),
            part_index: image.part_index,
            media_ref: image.media_ref.clone(),
            image_mime: Some(image.mime),
        }
    }
}

impl MediaRequest {
    pub(super) fn attachment(
        source: &AttachmentSource,
        capabilities: MediaCapabilities,
    ) -> Result<Self, ImageStatus> {
        let image_mime = if capabilities.attachments {
            None
        } else if capabilities.fetch && source.kind == "image" {
            Some(
                source
                    .mime
                    .as_deref()
                    .and_then(ImageMime::from_mime)
                    .ok_or(ImageStatus::Unsupported)?,
            )
        } else {
            return Err(ImageStatus::Unsupported);
        };
        if source
            .size_bytes
            .is_some_and(|bytes| bytes > byte_limit(image_mime) as u64)
        {
            return Err(ImageStatus::TooLarge);
        }
        Ok(Self {
            scope: source.scope.clone(),
            external_event_id: source.external_event_id.clone(),
            part_index: source.part_index,
            media_ref: source.media_ref.clone(),
            image_mime,
        })
    }
}

fn byte_limit(image_mime: Option<ImageMime>) -> usize {
    if image_mime.is_some() {
        MAX_IMAGE_BYTES
    } else {
        MAX_ATTACHMENT_BYTES
    }
}

// A timed-out worker cannot immediately abort a decoder already running on the
// blocking pool. Hold the permit in the decoding job so retries stay bounded.
static DECODERS: Semaphore = Semaphore::const_new(2);

pub(crate) struct MediaDispatch {
    pub(crate) request: MediaRequest,
    pub(crate) authority: Option<ActionAuthorization>,
    pub(crate) completion: oneshot::Sender<Result<Vec<u8>, ImageStatus>>,
    pub(crate) deadline: Instant,
}

impl MediaDispatch {
    pub(crate) fn frame(&self, request_id: Uuid) -> Value {
        let mut frame = json!({
            "type": "media.request",
            "request_id": request_id,
            "account": self.request.scope.account,
            "conversation": self.request.scope.conversation,
            "external_event_id": self.request.external_event_id,
            "part_index": self.request.part_index,
            "media_ref": self.request.media_ref,
            "max_bytes": byte_limit(self.request.image_mime)
        });
        if let Some(mime) = self.request.image_mime {
            frame["mime"] = json!(mime.as_str());
        } else {
            frame["kind"] = json!("attachment");
        }
        if let Some(authority) = &self.authority {
            frame["authorization"] = json!(authority);
        }
        frame
    }
}

pub(crate) struct Upload {
    pub(crate) completion: oneshot::Sender<Result<Vec<u8>, ImageStatus>>,
    pub(crate) deadline: Instant,
    image_mime: Option<ImageMime>,
    body: Option<Body>,
}

struct Body {
    expected_size: usize,
    next_chunk: u32,
    bytes: Vec<u8>,
}

impl Upload {
    pub(crate) fn new(dispatch: MediaDispatch) -> Self {
        Self {
            completion: dispatch.completion,
            deadline: dispatch.deadline,
            image_mime: dispatch.request.image_mime,
            body: None,
        }
    }

    pub(crate) fn begin(&mut self, mime: Option<&str>, size: u64) -> Result<(), ImageStatus> {
        if self.body.is_some()
            || self
                .image_mime
                .is_some_and(|image| mime != Some(image.as_str()) || size == 0)
        {
            return Err(ImageStatus::Invalid);
        }
        if size > byte_limit(self.image_mime) as u64 {
            return Err(ImageStatus::TooLarge);
        }
        let size = size as usize;
        self.body = Some(Body {
            expected_size: size,
            next_chunk: 0,
            bytes: Vec::with_capacity(size),
        });
        Ok(())
    }

    pub(crate) fn push(&mut self, number: u32, bytes: &[u8]) -> Result<(), ImageStatus> {
        let body = self.body.as_mut().ok_or(ImageStatus::Invalid)?;
        if bytes.len() > MAX_CHUNK_BYTES {
            return Err(ImageStatus::TooLarge);
        }
        if number != body.next_chunk
            || bytes.is_empty()
            || bytes.len() > body.expected_size - body.bytes.len()
        {
            return Err(ImageStatus::Invalid);
        }
        body.bytes.extend_from_slice(bytes);
        body.next_chunk += 1;
        Ok(())
    }

    fn finish(&mut self) -> Result<Vec<u8>, ImageStatus> {
        let body = self.body.take().ok_or(ImageStatus::Invalid)?;
        if body.bytes.len() != body.expected_size {
            return Err(ImageStatus::Invalid);
        }
        Ok(body.bytes)
    }

    pub(crate) fn end(mut self) {
        let result = self.finish();
        let _ = self.completion.send(result);
    }

    pub(crate) fn fail(self, reason: ImageStatus) {
        let _ = self.completion.send(Err(reason));
    }
}

/// Decode only the requested format in a bounded pool and keep the original
/// encoded image for the provider.
pub(crate) async fn validate_image(
    bytes: Vec<u8>,
    mime: ImageMime,
) -> Result<Vec<u8>, ImageStatus> {
    let permit = DECODERS
        .acquire()
        .await
        .map_err(|_| ImageStatus::Unavailable)?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let format = match mime {
            ImageMime::Jpeg => {
                validate_jpeg(&bytes)?;
                return Ok(bytes);
            }
            ImageMime::Png => ImageFormat::Png,
            ImageMime::Webp => ImageFormat::WebP,
        };
        let mut reader = ImageReader::with_format(Cursor::new(&bytes), format);
        let mut limits = Limits::default();
        limits.max_alloc = Some(128 * 1024 * 1024);
        limits.max_image_width = Some(MAX_IMAGE_PIXELS as u32);
        limits.max_image_height = Some(MAX_IMAGE_PIXELS as u32);
        reader.limits(limits.clone());
        let mut decoder = reader.into_decoder().map_err(decode_error)?;
        let (width, height) = decoder.dimensions();
        if u64::from(width) * u64::from(height) > MAX_IMAGE_PIXELS {
            return Err(ImageStatus::TooLarge);
        }
        limits
            .reserve(decoder.total_bytes())
            .map_err(decode_error)?;
        decoder.set_limits(limits).map_err(decode_error)?;
        image::DynamicImage::from_decoder(decoder).map_err(decode_error)?;
        Ok(bytes)
    })
    .await
    .map_err(|_| ImageStatus::Invalid)?
}

fn decode_error(error: ImageError) -> ImageStatus {
    match error {
        ImageError::Limits(_) => ImageStatus::TooLarge,
        _ => ImageStatus::Invalid,
    }
}

fn validate_jpeg(bytes: &[u8]) -> Result<(), ImageStatus> {
    if !bytes.ends_with(&[0xff, 0xd9]) {
        return Err(ImageStatus::Invalid);
    }
    let options = DecoderOptions::default()
        .set_max_width(u16::MAX.into())
        .set_max_height(u16::MAX.into())
        .set_strict_mode(true);
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(bytes), options);
    decoder.decode_headers().map_err(jpeg_error)?;
    let info = decoder.info().ok_or(ImageStatus::Invalid)?;
    if u64::from(info.width) * u64::from(info.height) > MAX_IMAGE_PIXELS {
        return Err(ImageStatus::TooLarge);
    }
    decoder.decode().map_err(jpeg_error)?;
    Ok(())
}

fn jpeg_error(error: DecodeErrors) -> ImageStatus {
    match error {
        DecodeErrors::LargeDimensions(_) => ImageStatus::TooLarge,
        DecodeErrors::Unsupported(_) => ImageStatus::Unsupported,
        _ => ImageStatus::Invalid,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chat_core::catalog::Scope;
    use chat_core::media::IMAGE_TIMEOUT;

    fn upload() -> (Upload, oneshot::Receiver<Result<Vec<u8>, ImageStatus>>) {
        let (completion, receiver) = oneshot::channel();
        let request = ImageRequest {
            scope: Scope {
                client_id: "client".into(),
                account: "bot".into(),
                conversation: "room".into(),
            },
            external_event_id: "original-message".into(),
            part_index: 0,
            media_ref: "adapter-ref".into(),
            mime: ImageMime::Png,
        };
        (
            Upload::new(MediaDispatch {
                request: (&request).into(),
                authority: None,
                completion,
                deadline: Instant::now() + IMAGE_TIMEOUT,
            }),
            receiver,
        )
    }

    #[tokio::test]
    async fn upload_accepts_only_contiguous_chunks_with_the_declared_length() {
        let (mut upload, _) = upload();
        assert!(upload.push(0, b"a").is_err());
        upload.begin(Some("image/png"), 4).unwrap();
        upload.push(0, b"ab").unwrap();
        assert!(upload.push(0, b"cd").is_err());
        assert!(upload.push(2, b"cd").is_err());
        assert!(upload.push(1, b"cde").is_err());
        upload.push(1, b"cd").unwrap();
        assert_eq!(upload.finish().unwrap(), b"abcd");
    }

    #[tokio::test]
    async fn upload_rejects_oversized_bodies_before_allocation() {
        let (mut upload, _) = upload();
        assert!(matches!(
            upload.begin(Some("image/png"), MAX_IMAGE_BYTES as u64 + 1),
            Err(ImageStatus::TooLarge)
        ));
        assert!(matches!(
            upload.begin(Some("image/jpeg"), 4),
            Err(ImageStatus::Invalid)
        ));
    }

    #[test]
    fn attachment_negotiation_preserves_scoped_identity_and_binary_contents() {
        let mut source = AttachmentSource {
            sticker: false,
            scope: Scope {
                client_id: "adapter".into(),
                account: "a".into(),
                conversation: "room".into(),
            },
            seq: 42,
            part_index: 3,
            external_event_id: "event".into(),
            media_ref: "opaque".into(),
            kind: "file".into(),
            name: None,
            mime: Some("image/png".into()),
            size_bytes: None,
        };
        let images_only = MediaCapabilities {
            fetch: true,
            attachments: false,
        };
        assert!(matches!(
            MediaRequest::attachment(&source, images_only),
            Err(ImageStatus::Unsupported)
        ));
        let attachments_only = MediaCapabilities {
            fetch: false,
            attachments: true,
        };
        source.size_bytes = Some(MAX_ATTACHMENT_BYTES as u64 + 1);
        assert!(matches!(
            MediaRequest::attachment(&source, attachments_only),
            Err(ImageStatus::TooLarge)
        ));
        source.size_bytes = None;
        let request = MediaRequest::attachment(&source, attachments_only).unwrap();
        let (completion, _) = oneshot::channel();
        let dispatch = MediaDispatch {
            request,
            authority: None,
            deadline: Instant::now(),
            completion,
        };
        let id = Uuid::new_v4();
        assert_eq!(
            dispatch.frame(id),
            json!({
                "type":"media.request","kind":"attachment","account":"a","conversation":"room",
                "part_index":3,"external_event_id":"event","media_ref":"opaque","request_id":id,
                "max_bytes":MAX_ATTACHMENT_BYTES,
            })
        );
        let mut upload = Upload::new(dispatch);
        assert_eq!(
            upload.begin(None, MAX_ATTACHMENT_BYTES as u64 + 1),
            Err(ImageStatus::TooLarge)
        );
        upload.begin(None, 0).unwrap();
        assert_eq!(upload.finish().unwrap(), Vec::<u8>::new());
        let binary = b"\xff\x00\x01\x90";
        upload
            .begin(Some("application/pdf"), binary.len() as u64)
            .unwrap();
        upload.push(0, binary).unwrap();
        assert_eq!(upload.finish().unwrap(), binary);
        source.kind = "image".into();
        assert_eq!(
            MediaRequest::attachment(&source, images_only)
                .unwrap()
                .image_mime,
            Some(ImageMime::Png)
        );
    }

    #[tokio::test]
    async fn validation_keeps_original_verified_image_bytes() {
        let mut encoded = Cursor::new(Vec::new());
        image::DynamicImage::new_rgba8(3, 2)
            .write_to(&mut encoded, ImageFormat::Png)
            .unwrap();
        let encoded = encoded.into_inner();
        assert_eq!(
            validate_image(encoded.clone(), ImageMime::Png)
                .await
                .unwrap(),
            encoded
        );
        assert!(matches!(
            validate_image(encoded.clone(), ImageMime::Jpeg).await,
            Err(ImageStatus::Invalid)
        ));
        assert!(matches!(
            validate_image(encoded[..encoded.len() - 20].to_vec(), ImageMime::Png).await,
            Err(ImageStatus::Invalid)
        ));
    }

    #[tokio::test]
    async fn incomplete_images_are_rejected_before_forwarding() {
        for (format, mime, trailer_len) in [
            (image::ImageFormat::Png, ImageMime::Png, 12),
            (image::ImageFormat::Jpeg, ImageMime::Jpeg, 2),
            (image::ImageFormat::WebP, ImageMime::Webp, 4),
        ] {
            let mut encoded = Cursor::new(Vec::new());
            image::DynamicImage::new_rgb8(8, 8)
                .write_to(&mut encoded, format)
                .unwrap();
            let mut encoded = encoded.into_inner();
            assert_eq!(
                validate_image(encoded.clone(), mime).await.unwrap(),
                encoded
            );
            encoded.truncate(encoded.len() - trailer_len);
            assert!(matches!(
                validate_image(encoded, mime).await,
                Err(ImageStatus::Invalid)
            ));
        }
    }
}
