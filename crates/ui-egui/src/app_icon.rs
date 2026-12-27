//! The app icon, drawn in code: a rounded blue square with a database cylinder (the sister
//! of FTPCraft's icon, and the mark in DBCraft's title bar).
//! Used for the window icon and exported for packages: PNG (`dbcraft --write-icon x.png`) or
//! Windows `.ico` (`--write-icon x.ico`, checked in as `apps/dbcraft/assets/dbcraft.ico`).

/// RGBA pixels, `size`×`size`.
pub fn rgba(size: u32) -> Vec<u8> {
    let n = size as f32;
    let mut px = vec![0u8; (size * size * 4) as usize];
    let radius = n * 0.22;
    let accent = [0x25u8, 0x63, 0xeb];
    // Signed-distance helpers with 1px anti-aliasing.
    let rounded = |x: f32, y: f32| -> f32 {
        let (cx, cy) = (
            (x - n / 2.0).abs() - (n / 2.0 - radius),
            (y - n / 2.0).abs() - (n / 2.0 - radius),
        );
        let outside = (cx.max(0.0).powi(2) + cy.max(0.0).powi(2)).sqrt();
        outside + cx.max(cy).min(0.0) - radius
    };
    let segment = |x: f32, y: f32, ax: f32, ay: f32, bx: f32, by: f32| -> f32 {
        let (px, py, vx, vy) = (x - ax, y - ay, bx - ax, by - ay);
        let t = ((px * vx + py * vy) / (vx * vx + vy * vy)).clamp(0.0, 1.0);
        ((px - vx * t).powi(2) + (py - vy * t).powi(2)).sqrt()
    };
    let w = n * 0.042; // stroke half width
    let lines = cylinder();
    for y in 0..size {
        for x in 0..size {
            let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
            let bg = (0.5 - rounded(fx, fy)).clamp(0.0, 1.0);
            let d = lines
                .iter()
                .map(|[a, b]| segment(fx, fy, a.0 * n, a.1 * n, b.0 * n, b.1 * n))
                .fold(f32::MAX, f32::min);
            let fg = (w - d + 0.5).clamp(0.0, 1.0);
            let i = ((y * size + x) * 4) as usize;
            for c in 0..3 {
                let v = f32::from(accent[c]) * (1.0 - fg) + 255.0 * fg;
                px[i + c] = v.round() as u8;
            }
            px[i + 3] = (bg * 255.0).round() as u8;
        }
    }
    px
}

/// A line segment in units of the icon size.
type Line = [(f32, f32); 2];

/// The cylinder: the full top ellipse, the front halves of the middle and bottom one, two sides.
fn cylinder() -> Vec<Line> {
    const RX: f32 = 0.25;
    const RY: f32 = 0.095;
    const TOP: f32 = 0.27;
    const BOTTOM: f32 = 0.73;
    const STEPS: u16 = 32; // per half ellipse
    let point = |cy: f32, step: u16| {
        let a = std::f32::consts::PI * f32::from(step) / f32::from(STEPS);
        (0.5 + RX * a.cos(), cy + RY * a.sin())
    };
    let mut lines = vec![
        [(0.5 - RX, TOP), (0.5 - RX, BOTTOM)],
        [(0.5 + RX, TOP), (0.5 + RX, BOTTOM)],
    ];
    for (cy, halves) in [(TOP, 2), ((TOP + BOTTOM) / 2.0, 1), (BOTTOM, 1)] {
        lines.extend((0..STEPS * halves).map(|i| [point(cy, i), point(cy, i + 1)]));
    }
    lines
}

/// The icon in a `size`×`size` picture with a transparent border of `margin` pixels.
fn padded(size: u32, margin: u32) -> Vec<u8> {
    let inner = size.saturating_sub(2 * margin);
    let mut px = vec![0u8; (size * size * 4) as usize];
    let row = (inner * 4) as usize;
    if row == 0 {
        return px;
    }
    for (y, line) in rgba(inner).chunks_exact(row).enumerate() {
        let at = ((y + margin as usize) * size as usize + margin as usize) * 4;
        if let Some(target) = px.get_mut(at..at + row) {
            target.copy_from_slice(line);
        }
    }
    px
}

/// Window icon for eframe. In the macOS Dock a picture filled to its edges looks larger than
/// the icons around it, so there it gets a narrow border.
pub fn icon_data() -> egui::IconData {
    let margin = if cfg!(target_os = "macos") { 20 } else { 0 };
    egui::IconData {
        rgba: padded(256, margin),
        width: 256,
        height: 256,
    }
}

/// Save a PNG of the icon.
pub fn write_png(path: &std::path::Path, size: u32) -> Result<(), String> {
    let img = image::RgbaImage::from_raw(size, size, rgba(size)).ok_or("invalid icon buffer")?;
    img.save(path).map_err(|e| e.to_string())
}

/// Sizes in the Windows `.ico` (Explorer, taskbar, Alt+Tab at 100–200 % scaling).
pub const ICO_SIZES: [u32; 7] = [16, 24, 32, 48, 64, 128, 256];

/// The icon as a Windows `.ico` file: one PNG-compressed image per size in [`ICO_SIZES`]
/// (supported since Windows Vista).
pub fn ico_bytes() -> Result<Vec<u8>, String> {
    let mut pngs = Vec::with_capacity(ICO_SIZES.len());
    for size in ICO_SIZES {
        let img = image::RgbaImage::from_raw(size, size, rgba(size)).ok_or("invalid icon buffer")?;
        let mut png = std::io::Cursor::new(Vec::new());
        img.write_to(&mut png, image::ImageFormat::Png)
            .map_err(|e| e.to_string())?;
        pngs.push((size, png.into_inner()));
    }
    let count = u16::try_from(pngs.len()).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    // ICONDIR: reserved, type 1 = icon, image count.
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    let mut offset = 6 + 16 * pngs.len();
    for (size, png) in &pngs {
        // ICONDIRENTRY: width and height (0 means 256), no palette, 1 plane, 32 bits per pixel.
        let side = u8::try_from(*size).unwrap_or(0);
        out.extend_from_slice(&[side, side, 0, 0]);
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&32u16.to_le_bytes());
        let len = u32::try_from(png.len()).map_err(|e| e.to_string())?;
        let at = u32::try_from(offset).map_err(|e| e.to_string())?;
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&at.to_le_bytes());
        offset += png.len();
    }
    for (_, png) in pngs {
        out.extend_from_slice(&png);
    }
    Ok(out)
}

/// Save the icon as PNG (`size`×`size`), or as a Windows `.ico` with all sizes if the path
/// ends in `.ico`.
pub fn write_icon(path: &std::path::Path, size: u32) -> Result<(), String> {
    if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("ico")) {
        std::fs::write(path, ico_bytes()?).map_err(|e| e.to_string())
    } else {
        write_png(path, size)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u16_at(b: &[u8], i: usize) -> Option<u16> {
        Some(u16::from_le_bytes([*b.get(i)?, *b.get(i + 1)?]))
    }

    fn u32_at(b: &[u8], i: usize) -> Option<u32> {
        Some(u32::from_le_bytes([
            *b.get(i)?,
            *b.get(i + 1)?,
            *b.get(i + 2)?,
            *b.get(i + 3)?,
        ]))
    }

    #[test]
    fn the_border_is_transparent_and_the_middle_is_not() {
        let px = padded(64, 5);
        let alpha = |x: usize, y: usize| px.get((y * 64 + x) * 4 + 3).copied();
        assert_eq!(px.len(), 64 * 64 * 4);
        assert_eq!(alpha(4, 32), Some(0));
        assert_eq!(alpha(5, 32), Some(255));
        assert_eq!(alpha(58, 32), Some(255));
        assert_eq!(alpha(59, 32), Some(0));
    }

    #[test]
    fn ico_has_every_size_as_png() {
        let b = ico_bytes().unwrap_or_default();
        assert_eq!(u16_at(&b, 2), Some(1));
        assert_eq!(u16_at(&b, 4), Some(ICO_SIZES.len() as u16));
        for (i, size) in ICO_SIZES.iter().enumerate() {
            let e = 6 + 16 * i;
            let side = if *size == 256 { 0 } else { *size as u8 };
            assert_eq!(b.get(e), Some(&side));
            let len = u32_at(&b, e + 8).unwrap_or(0) as usize;
            let at = u32_at(&b, e + 12).unwrap_or(0) as usize;
            let png = b.get(at..at + len).unwrap_or_default();
            assert!(png.starts_with(b"\x89PNG"), "entry {i} is not a PNG");
        }
    }

    #[test]
    fn checked_in_windows_icon_is_current() {
        // apps/dbcraft/assets/dbcraft.ico is embedded into dbcraft.exe. After changing the
        // drawing, regenerate it: cargo run -p dbcraft -- --write-icon apps/dbcraft/assets/dbcraft.ico
        let file = include_bytes!("../../../apps/dbcraft/assets/dbcraft.ico");
        assert!(ico_bytes().is_ok_and(|b| b == file), "dbcraft.ico is outdated");
    }
}
