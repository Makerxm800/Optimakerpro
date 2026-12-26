//! Real exe icons for My Games and Performance top-memory users.
//!
//! On Windows the icon is extracted from the actual .exe on disk with
//! SHGetFileInfoW (the same source Explorer uses), converted to a PNG
//! data URI, and cached by path + mtime + size. Nothing is downloaded
//! and no brand logo is faked: when extraction fails (or off Windows)
//! the UI keeps its letter tile. Requests are batched and bounded so
//! icon work can never block the dashboard.

use std::collections::HashMap;

const MAX_PATHS: usize = 64;

fn cache_key(path: &str) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let ext_ok = std::path::Path::new(path)
        .extension()
        .map(|e| {
            let e = e.to_string_lossy().to_lowercase();
            matches!(e.as_str(), "exe" | "dll" | "ico" | "lnk")
        })
        .unwrap_or(false);
    if !ext_ok {
        return None;
    }
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    Some(format!("{path}|{mtime}|{}", meta.len()))
}

fn cache() -> &'static std::sync::Mutex<HashMap<String, Option<String>>> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<HashMap<String, Option<String>>>> =
        std::sync::OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

fn icons_for(paths: Vec<String>) -> HashMap<String, Option<String>> {
    let mut out: HashMap<String, Option<String>> = HashMap::new();
    for path in paths.into_iter().take(MAX_PATHS) {
        if out.contains_key(&path) {
            continue;
        }
        let Some(key) = cache_key(&path) else {
            out.insert(path, None);
            continue;
        };
        if let Ok(map) = cache().lock() {
            if let Some(hit) = map.get(&key) {
                out.insert(path, hit.clone());
                continue;
            }
        }
        let icon = extract_icon_png(&path).map(|png| {
            format!("data:image/png;base64,{}", base64_encode(&png))
        });
        if let Ok(mut map) = cache().lock() {
            if map.len() > 512 {
                map.clear();
            }
            map.insert(key, icon.clone());
        }
        out.insert(path, icon);
    }
    out
}

/// Batch icon lookup: exe path -> PNG data URI (or null = use letter).
#[tauri::command]
pub async fn get_icons(paths: Vec<String>) -> Result<HashMap<String, Option<String>>, String> {
    tauri::async_runtime::spawn_blocking(move || icons_for(paths))
        .await
        .map_err(|e| e.to_string())
}

fn base64_encode(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        out.push(TABLE[(b[0] >> 2) as usize] as char);
        out.push(TABLE[(((b[0] & 3) << 4) | (b[1] >> 4)) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[(((b[1] & 15) << 2) | (b[2] >> 6)) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(b[2] & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

/// Minimal PNG encoder (RGBA8, stored-deflate zlib). Icons are tiny;
/// compression ratio doesn't matter, correctness does.
#[cfg(any(windows, test))]
fn encode_png_rgba(width: u32, height: u32, rgba: &[u8]) -> Option<Vec<u8>> {
    if width == 0 || height == 0 || rgba.len() != (width * height * 4) as usize {
        return None;
    }
    fn crc32(data: &[u8]) -> u32 {
        let mut crc = 0xffff_ffffu32;
        for &b in data {
            crc ^= b as u32;
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xedb8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }
    fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        let mut crc_data = Vec::with_capacity(4 + data.len());
        crc_data.extend_from_slice(kind);
        crc_data.extend_from_slice(data);
        out.extend_from_slice(&crc32(&crc_data).to_be_bytes());
    }
    // Raw scanlines, filter 0 per row.
    let mut raw = Vec::with_capacity((width * 4 + 1) as usize * height as usize);
    for y in 0..height as usize {
        raw.push(0);
        raw.extend_from_slice(&rgba[y * width as usize * 4..(y + 1) * width as usize * 4]);
    }
    // zlib stream of stored blocks + Adler-32.
    let mut idat = vec![0x78, 0x01];
    let mut chunks = raw.chunks(65535).peekable();
    while let Some(block) = chunks.next() {
        idat.push(if chunks.peek().is_none() { 1 } else { 0 });
        idat.extend_from_slice(&(block.len() as u16).to_le_bytes());
        idat.extend_from_slice(&(!(block.len() as u16)).to_le_bytes());
        idat.extend_from_slice(block);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &byte in &raw {
        a = (a + byte as u32) % 65521;
        b = (b + a) % 65521;
    }
    idat.extend_from_slice(&((b << 16) | a).to_be_bytes());

    let mut png = vec![137, 80, 78, 71, 13, 10, 26, 10];
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8-bit RGBA
    chunk(&mut png, b"IHDR", &ihdr);
    chunk(&mut png, b"IDAT", &idat);
    chunk(&mut png, b"IEND", &[]);
    Some(png)
}

#[cfg(not(windows))]
fn extract_icon_png(_path: &str) -> Option<Vec<u8>> {
    None
}

#[cfg(windows)]
fn extract_icon_png(path: &str) -> Option<Vec<u8>> {
    use std::os::raw::c_void;

    #[repr(C)]
    struct ShFileInfoW {
        h_icon: *mut c_void,
        i_icon: i32,
        dw_attributes: u32,
        sz_display_name: [u16; 260],
        sz_type_name: [u16; 80],
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct IconInfo {
        f_icon: i32,
        x_hotspot: u32,
        y_hotspot: u32,
        hbm_mask: *mut c_void,
        hbm_color: *mut c_void,
    }
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Bitmap {
        bm_type: i32,
        bm_width: i32,
        bm_height: i32,
        bm_width_bytes: i32,
        bm_planes: u16,
        bm_bits_pixel: u16,
        bm_bits: *mut c_void,
    }
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct BitmapInfoHeader {
        bi_size: u32,
        bi_width: i32,
        bi_height: i32,
        bi_planes: u16,
        bi_bit_count: u16,
        bi_compression: u32,
        bi_size_image: u32,
        bi_x_pels: i32,
        bi_y_pels: i32,
        bi_clr_used: u32,
        bi_clr_important: u32,
    }

    #[link(name = "shell32")]
    extern "system" {
        fn SHGetFileInfoW(
            path: *const u16,
            attrs: u32,
            info: *mut ShFileInfoW,
            size: u32,
            flags: u32,
        ) -> usize;
    }
    #[link(name = "user32")]
    extern "system" {
        fn GetIconInfo(icon: *mut c_void, info: *mut IconInfo) -> i32;
        fn DestroyIcon(icon: *mut c_void) -> i32;
    }
    #[link(name = "gdi32")]
    extern "system" {
        fn GetObjectW(obj: *mut c_void, size: i32, out: *mut c_void) -> i32;
        fn CreateCompatibleDC(dc: *mut c_void) -> *mut c_void;
        fn DeleteDC(dc: *mut c_void) -> i32;
        fn DeleteObject(obj: *mut c_void) -> i32;
        fn GetDIBits(
            dc: *mut c_void,
            bitmap: *mut c_void,
            start: u32,
            lines: u32,
            bits: *mut u8,
            info: *mut BitmapInfoHeader,
            usage: u32,
        ) -> i32;
    }

    const SHGFI_ICON: u32 = 0x100;
    const SHGFI_LARGEICON: u32 = 0x0;
    const DIB_RGB_COLORS: u32 = 0;

    unsafe {
        let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
        let mut file_info = ShFileInfoW {
            h_icon: std::ptr::null_mut(),
            i_icon: 0,
            dw_attributes: 0,
            sz_display_name: [0; 260],
            sz_type_name: [0; 80],
        };
        let ok = SHGetFileInfoW(
            wide.as_ptr(),
            0,
            &mut file_info,
            std::mem::size_of::<ShFileInfoW>() as u32,
            SHGFI_ICON | SHGFI_LARGEICON,
        );
        if ok == 0 || file_info.h_icon.is_null() {
            return None;
        }
        let mut icon_info = IconInfo {
            f_icon: 0,
            x_hotspot: 0,
            y_hotspot: 0,
            hbm_mask: std::ptr::null_mut(),
            hbm_color: std::ptr::null_mut(),
        };
        let got = GetIconInfo(file_info.h_icon, &mut icon_info);
        DestroyIcon(file_info.h_icon);
        if got == 0 || icon_info.hbm_color.is_null() {
            if !icon_info.hbm_mask.is_null() {
                DeleteObject(icon_info.hbm_mask);
            }
            return None;
        }
        let mut bmp = Bitmap::default();
        GetObjectW(
            icon_info.hbm_color,
            std::mem::size_of::<Bitmap>() as i32,
            &mut bmp as *mut Bitmap as *mut c_void,
        );
        let (w, h) = (bmp.bm_width, bmp.bm_height);
        let result = (|| {
            if w <= 0 || h <= 0 || w > 256 || h > 256 {
                return None;
            }
            let dc = CreateCompatibleDC(std::ptr::null_mut());
            if dc.is_null() {
                return None;
            }
            let read_bgra = |bitmap: *mut c_void| -> Option<Vec<u8>> {
                let mut header = BitmapInfoHeader {
                    bi_size: std::mem::size_of::<BitmapInfoHeader>() as u32,
                    bi_width: w,
                    bi_height: -h, // top-down
                    bi_planes: 1,
                    bi_bit_count: 32,
                    ..BitmapInfoHeader::default()
                };
                let mut buf = vec![0u8; (w * h * 4) as usize];
                let lines = GetDIBits(
                    dc,
                    bitmap,
                    0,
                    h as u32,
                    buf.as_mut_ptr(),
                    &mut header,
                    DIB_RGB_COLORS,
                );
                if lines == 0 {
                    None
                } else {
                    Some(buf)
                }
            };
            let color = read_bgra(icon_info.hbm_color);
            let mask = if icon_info.hbm_mask.is_null() {
                None
            } else {
                read_bgra(icon_info.hbm_mask)
            };
            DeleteDC(dc);
            let color = color?;
            // BGRA -> RGBA. Old icons carry no alpha channel: derive it
            // from the mask (black = opaque, white = transparent).
            let alpha_missing = color.iter().skip(3).step_by(4).all(|a| *a == 0);
            let mut rgba = vec![0u8; color.len()];
            for i in (0..color.len()).step_by(4) {
                rgba[i] = color[i + 2];
                rgba[i + 1] = color[i + 1];
                rgba[i + 2] = color[i];
                rgba[i + 3] = if alpha_missing {
                    match &mask {
                        Some(m) if m[i] > 127 => 0,
                        _ => 255,
                    }
                } else {
                    color[i + 3]
                };
            }
            encode_png_rgba(w as u32, h as u32, &rgba)
        })();
        DeleteObject(icon_info.hbm_color);
        if !icon_info.hbm_mask.is_null() {
            DeleteObject(icon_info.hbm_mask);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_encoder_produces_valid_signature_and_chunks() {
        let rgba = vec![255, 0, 0, 255, 0, 255, 0, 128];
        let png = encode_png_rgba(2, 1, &rgba).unwrap();
        assert_eq!(&png[..8], &[137, 80, 78, 71, 13, 10, 26, 10]);
        assert!(png.windows(4).any(|w| w == b"IHDR"));
        assert!(png.windows(4).any(|w| w == b"IDAT"));
        assert!(png.windows(4).any(|w| w == b"IEND"));
        assert!(encode_png_rgba(0, 1, &[]).is_none());
        assert!(encode_png_rgba(2, 2, &rgba).is_none());
    }

    #[test]
    fn base64_matches_known_vectors() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(&[0xff, 0x00, 0x7f]), "/wB/");
    }

    #[test]
    fn non_exe_and_missing_paths_get_no_icon() {
        let out = icons_for(vec![
            "/definitely/not/here.exe".to_string(),
            "/etc/hosts".to_string(),
        ]);
        assert_eq!(out.len(), 2);
        assert!(out.values().all(|v| v.is_none()));
    }
}
