//! Turns a frozen Paper chart into a local journal image and its exact preview.

use crate::model::paper::trade_journal::{MAX_IMAGE_BYTES, MAX_IMAGE_DIMENSION, MAX_IMAGE_PIXELS};
use crate::service::notify::Notify;
use crate::service::snapshot::{export, raster};
use crate::service::work_queue::{self, Pending};

pub struct Capture {
    pub png: Vec<u8>,
    pub preview: image::RgbaImage,
    pub captured_at: i64,
}

#[derive(Debug)]
pub enum CaptureError {
    Raster(raster::RasterError),
    Encode(export::ExportError),
    TooLarge,
}

impl CaptureError {
    pub fn message(&self) -> String {
        use crate::i18n::tr;
        match self {
            Self::Raster(raster::RasterError::Empty) => tr!("Could not draw the image.").to_owned(),
            Self::Raster(raster::RasterError::TooLarge) => {
                tr!("This image is too large to draw. Try a different size or background.")
                    .to_owned()
            }
            Self::Encode(error) => error.message(),
            Self::TooLarge => {
                tr!("This image is too large to draw. Try a different size or background.")
                    .to_owned()
            }
        }
    }
}

/// Rasterization and encoding run after the scene has been frozen on the UI thread.
pub fn start(
    scene: raster::Scene,
    captured_at: i64,
    notify: Option<Notify>,
) -> Pending<Result<Capture, CaptureError>> {
    work_queue::SNAPSHOTS.start(notify, move || render(&scene, captured_at))
}

fn render(scene: &raster::Scene, captured_at: i64) -> Result<Capture, CaptureError> {
    let preview = raster::rasterize(scene).map_err(CaptureError::Raster)?;
    let [width, height] = preview.size;
    if width == 0
        || height == 0
        || width > MAX_IMAGE_DIMENSION as usize
        || height > MAX_IMAGE_DIMENSION as usize
        || (width as u64) * (height as u64) > MAX_IMAGE_PIXELS
    {
        return Err(CaptureError::TooLarge);
    }
    let png = export::encode_png(&preview).map_err(CaptureError::Encode)?;
    if png.len() > MAX_IMAGE_BYTES {
        return Err(CaptureError::TooLarge);
    }
    let pixels = preview
        .pixels
        .iter()
        .flat_map(|pixel| pixel.to_srgba_unmultiplied())
        .collect();
    let preview = image::RgbaImage::from_raw(width as u32, height as u32, pixels)
        .ok_or(CaptureError::TooLarge)?;
    Ok(Capture {
        png,
        preview,
        captured_at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{Color32, TexturesDelta};

    #[test]
    fn preview_matches_the_saved_png_and_capture_time() {
        let scene = raster::Scene::new(
            Vec::new(),
            TexturesDelta::default(),
            1.0,
            (12, 8),
            Color32::from_rgb(12, 34, 56),
        );
        let capture = render(&scene, 1234).unwrap();
        let decoded = image::load_from_memory(&capture.png).unwrap().to_rgba8();
        assert_eq!((decoded.width(), decoded.height()), (12, 8));
        assert_eq!(decoded.as_raw(), capture.preview.as_raw());
        assert_eq!(capture.captured_at, 1234);
    }
}
