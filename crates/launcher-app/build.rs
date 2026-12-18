use std::fs::File;
use std::io::Write;
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../launcher-core/src/brand_mark.rs");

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

include!("../launcher-core/src/brand_mark.rs");
