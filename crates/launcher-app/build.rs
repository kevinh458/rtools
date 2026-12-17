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

/// Writes a valid multi-size Windows `.ico` file (16, 24, 32, 48, 64, 128, 256) using uncompressed 32-bit BMP DIB entries.
fn write_rtools_ico(path: &PathBuf) -> std::io::Result<()> {
    let sizes: &[u32] = &[16, 24, 32, 48, 64, 128, 256];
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
    let aa_eps = 0.75 / s.max(16.0);

    for y in 0..size {
        for x in 0..size {
            let mut r_acc = 0.0f32;
            let mut g_acc = 0.0f32;
            let mut b_acc = 0.0f32;
            let mut a_acc = 0.0f32;

            for sy in 0..4 {
                for sx in 0..4 {
                    let nx = (x as f32 + (sx as f32 + 0.5) * 0.25) / s;
                    let ny = (y as f32 + (sy as f32 + 0.5) * 0.25) / s;
                    let (cr, cg, cb, ca) = shade_rtools_mark(nx, ny, aa_eps);
                    if ca > 0.0 {
                        r_acc += cr * ca;
                        g_acc += cg * ca;
                        b_acc += cb * ca;
                        a_acc += ca;
                    }
                }
            }

            let idx = ((y * size + x) * 4) as usize;
            if a_acc > 0.001 {
                out[idx] = (r_acc / a_acc).round().clamp(0.0, 255.0) as u8;
                out[idx + 1] = (g_acc / a_acc).round().clamp(0.0, 255.0) as u8;
                out[idx + 2] = (b_acc / a_acc).round().clamp(0.0, 255.0) as u8;
                out[idx + 3] = ((a_acc / 16.0) * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    out
}

#[inline]
fn sd_rbox_asym(px: f32, py: f32, cx: f32, cy: f32, hx: f32, hy: f32, r_left: f32, r_right: f32) -> f32 {
    let r = if px >= cx { r_right } else { r_left };
    let qx = (px - cx).abs() - hx + r;
    let qy = (py - cy).abs() - hy + r;
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r
}

#[inline]
fn sd_kick_leg(px: f32, py: f32) -> f32 {
    let slope = 0.78;
    let cx = 0.455 + (py - 0.50) * slope;
    let norm = (1.0 + slope * slope).sqrt();
    let d_side = ((px - cx).abs() / norm) - 0.102;
    let d_top = 0.495 - py;
    let d_bot = py - 0.935;
    let d_vert = d_top.max(d_bot);
    let r = 0.038;
    let ox = d_side + r;
    let oy = d_vert + r;
    ox.max(0.0).hypot(oy.max(0.0)) + ox.max(oy).min(0.0) - r
}

#[inline]
fn smoothstep_edge(dist: f32, eps: f32) -> f32 {
    let t = ((eps - dist) / (2.0 * eps)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[inline]
fn alpha_over(dst: (f32, f32, f32, f32), src: (f32, f32, f32, f32)) -> (f32, f32, f32, f32) {
    let sa = src.3;
    if sa <= 0.0001 {
        return dst;
    }
    let out_a = sa + dst.3 * (1.0 - sa);
    if out_a <= 0.0001 {
        return (0.0, 0.0, 0.0, 0.0);
    }
    let out_r = (src.0 * sa + dst.0 * dst.3 * (1.0 - sa)) / out_a;
    let out_g = (src.1 * sa + dst.1 * dst.3 * (1.0 - sa)) / out_a;
    let out_b = (src.2 * sa + dst.2 * dst.3 * (1.0 - sa)) / out_a;
    (out_r, out_g, out_b, out_a)
}

fn shade_rtools_mark(nx: f32, ny: f32, aa_eps: f32) -> (f32, f32, f32, f32) {
    let mut col = (0.0f32, 0.0f32, 0.0f32, 0.0f32);

    let d_leg = sd_kick_leg(nx, ny);
    let a_leg = smoothstep_edge(d_leg, aa_eps);
    if a_leg > 0.001 {
        let t = ((ny - 0.50) / 0.44).clamp(0.0, 1.0);
        let mut r = 14.0 + 38.0 * t;
        let mut g = 165.0 + 58.0 * t;
        let mut b = 233.0 - 28.0 * t;
        let shadow = (1.0 - ((ny - 0.54) / 0.13).clamp(0.0, 1.0)) * 0.34;
        r *= 1.0 - shadow;
        g *= 1.0 - shadow;
        b *= 1.0 - shadow;
        let edge_glow = ((-d_leg) / 0.035).clamp(0.0, 1.0);
        let rim = (1.0 - edge_glow) * 0.18 * (1.0 - shadow);
        r += (255.0 - r) * rim;
        g += (255.0 - g) * rim;
        b += (255.0 - b) * rim;
        col = alpha_over(col, (r, g, b, a_leg));
    }

    let d_spine = sd_rbox_asym(nx, ny, 0.225, 0.50, 0.115, 0.435, 0.068, 0.048);
    let a_spine = smoothstep_edge(d_spine, aa_eps);
    if a_spine > 0.001 {
        let t = ((ny - 0.065) / 0.87).clamp(0.0, 1.0);
        let mut r = 79.0 - 46.0 * t;
        let mut g = 70.0 + 22.0 * t;
        let mut b = 229.0 - 10.0 * t;
        let ridge = (1.0 - ((nx - 0.145).abs() / 0.065).clamp(0.0, 1.0)).powi(2) * 0.22;
        r += (180.0 - r) * ridge;
        g += (210.0 - g) * ridge;
        b += (255.0 - b) * ridge;
        col = alpha_over(col, (r, g, b, a_spine));
    }

    let d_outer = sd_rbox_asym(nx, ny, 0.535, 0.325, 0.345, 0.260, 0.068, 0.260);
    let d_inner = sd_rbox_asym(nx, ny, 0.515, 0.325, 0.175, 0.090, 0.032, 0.090);
    let d_loop = d_outer.max(-d_inner).max(0.11 - nx);
    let a_loop = smoothstep_edge(d_loop, aa_eps);
    if a_loop > 0.001 {
        let tx = ((nx - 0.11) / 0.77).clamp(0.0, 1.0);
        let ty = ((ny - 0.065) / 0.52).clamp(0.0, 1.0);
        let mut r = 59.0 - 10.0 * tx + 18.0 * (1.0 - ty);
        let mut g = 115.0 + 78.0 * tx - 18.0 * ty;
        let mut b = 246.0 + 6.0 * tx;
        if ny > 0.40 && nx < 0.38 {
            let fold = ((0.38 - nx) / 0.22).clamp(0.0, 1.0) * ((ny - 0.40) / 0.18).clamp(0.0, 1.0);
            let dim = fold * 0.24;
            r *= 1.0 - dim;
            g *= 1.0 - dim;
            b *= 1.0 - dim;
        }
        let top_sheen = (1.0 - (ty / 0.28).clamp(0.0, 1.0)) * (0.20 + 0.16 * tx);
        r += (235.0 - r) * top_sheen;
        g += (248.0 - g) * top_sheen;
        b += (255.0 - b) * top_sheen;
        col = alpha_over(col, (r, g, b, a_loop));
    }

    col
}
