//! Local terminal image snapshots. Only a basename is retained by the harness.
//! The desktop protocol shares the limits but keeps its declared-MIME contract.
mod capture;
#[cfg(test)]
mod tests;
use crate::references::{self, Selection};
use baiji_ai::ImagePart;
pub use capture::{Source, capture};
use image::{ImageFormat, ImageReader, Limits};
use serde::Serialize;
use std::{
    io::{Cursor, Read},
    path::Path,
};

pub const MAX_IMAGE_BYTES: u64 = 20 * 1024 * 1024;
pub const MAX_IMAGES: usize = 8;
pub const MAX_TOTAL_IMAGE_BYTES: u64 = 40 * 1024 * 1024;
pub const IMAGE_TYPES: &[&str] = &["image/png", "image/jpeg", "image/gif", "image/webp"];
const MAX_PIXELS: u64 = 24_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Path,
    Format,
    Decode,
    Dimensions,
    Count,
    Size,
    Total,
    Unavailable,
    Cancelled,
    Model,
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Path => {
                "Use a readable, included image file in this workspace. Links are excluded."
            }
            Self::Format => "Expected a PNG, JPEG, GIF or WebP file matching its extension.",
            Self::Decode => "Cannot decode this image.",
            Self::Dimensions => "Image exceeds 24 megapixels or 16384 pixels on one side.",
            Self::Count => "At most 8 images per request.",
            Self::Size => "An image exceeds 20 MiB.",
            Self::Total => "Images exceed 40 MiB in total.",
            Self::Unavailable => "Image clipboard or interactive screenshot is unavailable.",
            Self::Cancelled => "Capture cancelled or no clipboard image.",
            Self::Model => "Set vision_model or select a vision model for this request.",
        })
    }
}
impl std::error::Error for Error {}
type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, Serialize)]
pub struct Metadata {
    pub name: String,
    pub mime_type: &'static str,
    pub bytes: u64,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone)]
pub struct Snapshot {
    pub info: Metadata,
    thumbnail: std::sync::Arc<image::RgbImage>,
    part: ImagePart,
}
impl Snapshot {
    pub fn dimensions(&self) -> (u32, u32) {
        self.thumbnail.dimensions()
    }
    pub fn rgb(&self, x: u32, y: u32) -> [u8; 3] {
        self.thumbnail
            .get_pixel_checked(x, y)
            .map_or([0; 3], |p| p.0)
    }
}

#[derive(Clone, Default)]
pub struct Batch(Vec<Snapshot>);
impl Batch {
    pub fn items(&self) -> &[Snapshot] {
        &self.0
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    pub fn bytes(&self) -> u64 {
        self.0.iter().map(|v| v.info.bytes).sum()
    }
    pub fn remove(&mut self, i: usize) {
        if i < self.0.len() {
            self.0.remove(i);
        }
    }
    pub fn metadata(&self) -> Vec<&Metadata> {
        self.0.iter().map(|s| &s.info).collect()
    }
    pub fn attach(self, mut input: String) -> (String, Vec<ImagePart>) {
        let mut parts = Vec::with_capacity(self.0.len());
        for s in self.0 {
            input.push_str("\n[图片：");
            input.push_str(&s.info.name);
            input.push(']');
            parts.push(s.part);
        }
        (input, parts)
    }
    fn check(&self, size: u64) -> Result<()> {
        if self.0.len() >= MAX_IMAGES {
            return Err(Error::Count);
        }
        if size > MAX_IMAGE_BYTES {
            return Err(Error::Size);
        }
        if size + self.bytes() > MAX_TOTAL_IMAGE_BYTES {
            return Err(Error::Total);
        }
        Ok(())
    }
    fn push(&mut self, name: &str, bytes: &[u8]) -> Result<()> {
        self.check(bytes.len() as u64)?;
        let format = format(name).ok_or(Error::Format)?;
        if image::guess_format(bytes).ok() != Some(format) {
            return Err(Error::Format);
        }
        let reader = || {
            let mut r = ImageReader::with_format(Cursor::new(bytes), format);
            let mut limits = Limits::default();
            limits.max_image_width = Some(16384);
            limits.max_image_height = Some(16384);
            limits.max_alloc = Some(128 * 1024 * 1024);
            r.limits(limits);
            r
        };
        let (width, height) = reader().into_dimensions().map_err(|_| Error::Decode)?;
        if width == 0
            || height == 0
            || width > 16384
            || height > 16384
            || u64::from(width) * u64::from(height) > MAX_PIXELS
        {
            return Err(Error::Dimensions);
        }
        let decoded = reader().decode().map_err(|_| Error::Decode)?;
        let thumbnail = decoded.thumbnail(144, 96).to_rgb8();
        let mime_type = format.to_mime_type();
        self.0.push(Snapshot {
            info: Metadata {
                name: name.into(),
                mime_type,
                bytes: bytes.len() as u64,
                width,
                height,
            },
            part: ImagePart::from_bytes(mime_type, bytes),
            thumbnail: std::sync::Arc::new(thumbnail),
        });
        Ok(())
    }

    /// Append atomically from the caller's perspective. Both the initial stat
    /// and actual bytes read are bounded. Reuse the text reference path policy.
    pub fn with_files(&self, root: &Path, selection: &Selection, paths: &[String]) -> Result<Self> {
        if self.0.len().saturating_add(paths.len()) > MAX_IMAGES {
            return Err(Error::Count);
        }
        let mut batch = self.clone();
        let env = references::workspace(root).map_err(|_| Error::Path)?;
        for value in paths {
            let path = Path::new(value);
            let relative = if path.is_absolute() {
                relative_image(path, root, &env.workdir).ok_or(Error::Path)?
            } else {
                path
            };
            let raw = relative.to_str().ok_or(Error::Path)?;
            let real = references::resolve(&env, raw).map_err(|_| Error::Path)?;
            if selection.excluded(real.strip_prefix(&env.workdir).map_err(|_| Error::Path)?)
                || !real.is_file()
            {
                return Err(Error::Path);
            }
            let name = real
                .file_name()
                .and_then(|p| p.to_str())
                .ok_or(Error::Path)?;
            if name
                .chars()
                .any(|c| matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'))
            {
                return Err(Error::Path);
            }
            if format(name).is_none() {
                return Err(Error::Format);
            }
            let file = std::fs::File::open(&real).map_err(|_| Error::Path)?;
            let size = file.metadata().map_err(|_| Error::Path)?.len();
            batch.check(size)?;
            let mut bytes = Vec::with_capacity(size as usize);
            let remaining = MAX_TOTAL_IMAGE_BYTES - batch.bytes();
            file.take(remaining.min(MAX_IMAGE_BYTES) + 1)
                .read_to_end(&mut bytes)
                .map_err(|_| Error::Path)?;
            batch.push(name, &bytes)?;
        }
        Ok(batch)
    }
}

fn relative_image<'a>(path: &'a Path, root: &Path, canonical: &Path) -> Option<&'a Path> {
    if let Ok(relative) = path
        .strip_prefix(root)
        .or_else(|_| path.strip_prefix(canonical))
    {
        return Some(relative);
    }
    // macOS reports /private/var or /private/tmp as the working directory
    // even when a file picker returned /var or /tmp. Verify the root alias
    // alone so a link below the workspace cannot disappear during resolution.
    #[cfg(target_os = "macos")]
    if let Ok(suffix) = canonical.strip_prefix("/private") {
        let alias = Path::new("/").join(suffix);
        if let Ok(relative) = path.strip_prefix(&alias)
            && alias.canonicalize().ok()?.as_path() == canonical
        {
            return Some(relative);
        }
    }
    None
}

pub(crate) fn format(path: &str) -> Option<ImageFormat> {
    match Path::new(path)
        .extension()?
        .to_str()?
        .to_ascii_lowercase()
        .as_str()
    {
        "png" => Some(ImageFormat::Png),
        "jpg" | "jpeg" => Some(ImageFormat::Jpeg),
        "gif" => Some(ImageFormat::Gif),
        "webp" => Some(ImageFormat::WebP),
        _ => None,
    }
}

/// A run-local provider is built from the selected profile without discovery.
pub struct Route(pub(crate) crate::models::ModelSetup);

impl crate::SessionManager {
    pub fn vision_model(&self, settings: &crate::RuntimeSettings) -> Option<&str> {
        let cfg = self.active_config.as_ref()?;
        (baiji_ai::find_vendor(&cfg.vendor)?.id == settings.vendor)
            .then(|| cfg.vision_model())
            .flatten()
    }

    pub fn vision_route(
        &self,
        settings: &crate::RuntimeSettings,
        model: &str,
    ) -> Result<Option<Route>> {
        if !valid_model(model) || model == settings.api_key {
            return Err(Error::Model);
        }
        if self.router.is_none() && settings.model.as_deref() == Some(model) {
            return Ok(None);
        }
        let mut next = settings.clone();
        next.model = Some(model.into());
        let config = crate::settings::provider_config(&next).map_err(|_| Error::Model)?;
        let vendor = baiji_ai::find_vendor(&next.vendor).ok_or(Error::Model)?;
        let model = crate::models::build_model(vendor, config, None).map_err(|_| Error::Model)?;
        Ok(Some(Route(model)))
    }
}

pub fn valid_model(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 256
        && !name.contains(['$', '\\'])
        && !name.chars().any(|c| c.is_control() || c.is_whitespace())
}
