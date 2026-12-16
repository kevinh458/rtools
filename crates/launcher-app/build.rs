use std::fs::File;
use std::io::Write;
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");

    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
    let ico_path = out_dir.join("RTools.ico");
    write_rtools_ico(&ico_path).expect("write RTools.ico");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon(ico_path.to_str().unwrap());
        res.set("ProductName", "RTools");
        res.set("FileDescription", "RTools - 轻量极速桌面启动器");
        res.set("OriginalFilename", "RTools.exe");
        res.compile().expect("compile Windows resource icon");
    }
}

/// Writes a valid multi-size Windows `.ico` file (16, 32, 48, 64) using uncompressed 32-bit BMP DIB entries.
fn write_rtools_ico(path: &PathBuf) -> std::io::Result<()> {
    let sizes: &[u32] = &[16, 32, 48, 64];
    let images: Vec<(u32, Vec<u8>)> = sizes
        .iter()
        .map(|&sz| (sz, make_bmp_dib_entry(sz)))
        .collect();

    let mut file = File::create(path)?;
    // ICONDIR header: reserved(0), type(1=ICO), count
    file.write_all(&0u16.to_le_bytes())?;
    file.write_all(&1u16.to_le_bytes())?;
    file.write_all(&(images.len() as u16).to_le_bytes())?;

    let mut offset: u32 = 6 + (images.len() as u32) * 16;
    for (sz, data) in &images {
        let dim = if *sz >= 256 { 0u8 } else { *sz as u8 };
        file.write_all(&[dim, dim, 0, 0])?; // width, height, colors, reserved
        file.write_all(&1u16.to_le_bytes())?; // planes
        file.write_all(&32u16.to_le_bytes())?; // bit count
        file.write_all(&(data.len() as u32).to_le_bytes())?;
        file.write_all(&offset.to_le_bytes())?;
        offset += data.len() as u32;
    }

    for (_, data) in &images {
        file.write_all(data)?;
    }
    Ok(())
}

fn make_bmp_dib_entry(size: u32) -> Vec<u8> {
    let rgba = render_rtools_rgba(size);
    let xor_len = (size * size * 4) as usize;
    let mask_row_bytes = (((size + 31) / 32) * 4) as usize;
    let and_len = mask_row_bytes * size as usize;

    let mut buf = Vec::with_capacity(40 + xor_len + and_len);
    // BITMAPINFOHEADER (40 bytes)
    buf.extend_from_slice(&40u32.to_le_bytes()); // biSize
    buf.extend_from_slice(&(size as i32).to_le_bytes()); // biWidth
    buf.extend_from_slice(&((size * 2) as i32).to_le_bytes()); // biHeight (XOR + AND)
    buf.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
    buf.extend_from_slice(&32u16.to_le_bytes()); // biBitCount
    buf.extend_from_slice(&0u32.to_le_bytes()); // biCompression (BI_RGB)
    buf.extend_from_slice(&(xor_len as u32).to_le_bytes()); // biSizeImage
    buf.extend_from_slice(&0i32.to_le_bytes());
    buf.extend_from_slice(&0i32.to_le_bytes());
    buf.extend_from_slice(&0u32.to_le_bytes());
    buf.extend_from_slice(&0u32.to_le_bytes());

    // Bottom-up BGRA pixels
    for y in (0..size).rev() {
        for x in 0..size {
            let idx = ((y * size + x) * 4) as usize;
            buf.push(rgba[idx + 2]); // B
            buf.push(rgba[idx + 1]); // G
            buf.push(rgba[idx]);     // R
            buf.push(rgba[idx + 3]); // A
        }
    }

    // AND mask (all 0s; alpha channel drives transparency)
    buf.resize(buf.len() + and_len, 0);
    buf
}

fn render_rtools_rgba(size: u32) -> Vec<u8> {
    let s = size as f32;
    let mut out = vec![0u8; (size * size * 4) as usize];

    for y in 0..size {
        for x in 0..size {
            let mut r_acc = 0.0f32;
            let mut g_acc = 0.0f32;
            let mut b_acc = 0.0f32;
            let mut a_acc = 0.0f32;

            for sy in 0..2 {
                for sx in 0..2 {
                    let nx = (x as f32 + (sx as f32 + 0.5) * 0.5) / s;
                    let ny = (y as f32 + (sy as f32 + 0.5) * 0.5) / s;

                    let in_stem = in_rounded_rect(nx, ny, 0.12, 0.07, 0.22, 0.86, 0.06);
                    let in_top_bar = in_rounded_rect(nx, ny, 0.12, 0.07, 0.48, 0.19, 0.06);
                    let in_mid_bar = in_rounded_rect(nx, ny, 0.12, 0.43, 0.46, 0.17, 0.05);
                    let bdx = nx - 0.55;
                    let bdy = ny - 0.335;
                    let bdist = (bdx * bdx + bdy * bdy).sqrt();
                    let in_bowl = nx >= 0.52 && (0.095..=0.265).contains(&bdist);
                    let leg_cx = 0.48 + (ny - 0.52) * 0.90;
                    let in_leg = (0.52..=0.93).contains(&ny) && (nx - leg_cx).abs() <= 0.115;
                    let accent_cx = 0.80 - (ny - 0.09) * 0.35;
                    let in_accent = (0.07..=0.21).contains(&ny) && (nx - accent_cx).abs() <= 0.065;

                    let px_col = if in_leg && ny > 0.57 {
                        let t = ((ny - 0.57) / 0.36).clamp(0.0, 1.0);
                        Some((14.0 + 42.0 * t, 165.0 + 55.0 * t, 233.0 + 20.0 * t))
                    } else if in_stem || in_top_bar || in_mid_bar || in_bowl || in_leg {
                        let t = ny.clamp(0.0, 1.0);
                        Some((59.0 - 22.0 * t, 130.0 - 31.0 * t, 246.0 - 11.0 * t))
                    } else if in_accent {
                        Some((56.0, 189.0, 248.0))
                    } else {
                        None
                    };

                    if let Some((r, g, b)) = px_col {
                        r_acc += r;
                        g_acc += g;
                        b_acc += b;
                        a_acc += 255.0;
                    }
                }
            }

            let idx = ((y * size + x) * 4) as usize;
            if a_acc > 0.0 {
                let cov = a_acc / 4.0;
                let samples = a_acc / 255.0;
                out[idx] = (r_acc / samples).round().clamp(0.0, 255.0) as u8;
                out[idx + 1] = (g_acc / samples).round().clamp(0.0, 255.0) as u8;
                out[idx + 2] = (b_acc / samples).round().clamp(0.0, 255.0) as u8;
                out[idx + 3] = cov.round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    out
}

fn in_rounded_rect(px: f32, py: f32, x: f32, y: f32, w: f32, h: f32, r: f32) -> bool {
    if px < x || px > x + w || py < y || py > y + h {
        return false;
    }
    let rx = if px < x + r {
        (x + r) - px
    } else if px > x + w - r {
        px - (x + w - r)
    } else {
        0.0
    };
    let ry = if py < y + r {
        (y + r) - py
    } else if py > y + h - r {
        py - (y + h - r)
    } else {
        0.0
    };
    rx * rx + ry * ry <= r * r
}
