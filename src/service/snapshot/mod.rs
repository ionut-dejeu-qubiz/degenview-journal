pub mod export;
pub mod job;
pub mod providers;
pub mod raster;
pub mod trade_journal;
pub mod upload;

/// Rasterizes one frozen chart scene and returns a fully decoded, bounded PNG.
pub(crate) fn rasterize_png(scene: &raster::Scene) -> Result<(u32, u32, Vec<u8>), String> {
    let image = raster::rasterize(scene)
        .map_err(|error| format!("Snapshot rasterization failed: {error:?}"))?;
    let (width, height) = (
        u32::try_from(image.size[0]).map_err(|error| error.to_string())?,
        u32::try_from(image.size[1]).map_err(|error| error.to_string())?,
    );
    let png = export::encode_png(&image).map_err(|error| error.message())?;
    if png.len() > 8 * 1024 * 1024
        || image::guess_format(&png).ok() != Some(image::ImageFormat::Png)
    {
        return Err("The screenshot exceeds its size limit or is not a PNG.".to_owned());
    }
    if width == 0
        || height == 0
        || width > 8_192
        || height > 8_192
        || u64::from(width) * u64::from(height) > 32 * 1024 * 1024
    {
        return Err("The screenshot dimensions exceed their limit.".to_owned());
    }
    let dimensions =
        image::ImageReader::with_format(std::io::Cursor::new(&png), image::ImageFormat::Png)
            .into_dimensions()
            .map_err(|error| format!("The PNG dimensions could not be read: {error}"))?;
    if dimensions != (width, height) {
        return Err("The PNG dimensions do not match the rasterized image.".to_owned());
    }
    image::ImageReader::with_format(std::io::Cursor::new(&png), image::ImageFormat::Png)
        .decode()
        .map_err(|error| format!("The PNG could not be decoded: {error}"))?;
    Ok((width, height, png))
}
