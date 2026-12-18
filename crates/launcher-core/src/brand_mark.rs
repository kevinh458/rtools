// Shared SDF brand mark renderer for RTools (used by both launcher-core runtime and launcher-app build.rs).
// Design: Precision Tri-Ribbon Hexagonal Prism + Luminous Sapphire Spark Core
// - Pure transparent background (no outer plate/box, strictly following app-icon-design)
// - >=90% subject scale for crisp 16px..256px desktop/taskbar/floating-ball legibility
// - 4x4 SSAA with analytical SDF edge smoothing, folded facet lighting & crisp negative-space channels

#[allow(dead_code)]
pub fn render_rtools_rgba(size: u32) -> Vec<u8> {
    let s = size as f32;
    let mut out = vec![0u8; (size * size * 4) as usize];
    let aa_eps = 0.72 / s.max(16.0);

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

/// Signed distance to a convex polygon rounded by `r`.
#[inline]
fn sd_rounded_polygon(px: f32, py: f32, pts: &[(f32, f32)], r: f32) -> f32 {
    let n = pts.len();
    let mut d = f32::MAX;
    let mut s = 1.0f32;
    let mut j = n - 1;
    for i in 0..n {
        let (ax, ay) = pts[i];
        let (bx, by) = pts[j];
        let ex = bx - ax;
        let ey = by - ay;
        let wx = px - ax;
        let wy = py - ay;
        let denom = ex * ex + ey * ey;
        let t = if denom > 1e-8 {
            ((wx * ex + wy * ey) / denom).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let dx = wx - ex * t;
        let dy = wy - ey * t;
        d = d.min(dx * dx + dy * dy);

        let c1 = py >= ay;
        let c2 = py < by;
        let c3 = ex * wy > ey * wx;
        if (c1 && c2 && c3) || (!c1 && !c2 && !c3) {
            s = -s;
        }
        j = i;
    }
    s * d.sqrt() - r
}

/// Signed distance to a crisp 4-pointed diamond spark centered at origin.
#[inline]
fn sd_four_point_spark(px: f32, py: f32, radius: f32) -> f32 {
    let ax = px.abs() / radius;
    let ay = py.abs() / radius;
    let p = 0.80f32;
    let v = ax.powf(p) + ay.powf(p);
    (v - 1.0) * radius * 0.56
}

/// Evaluates one of 3 symmetric interlocking L-ribbons forming a bold upright hexagonal prism.
/// Each ribbon spans one top-right edge + half-bent wing with clean uniform width and zero sharp slivers.
#[inline]
fn eval_ribbon(lx: f32, ly: f32) -> (f32, f32, f32) {
    // Upright hexagon outer vertices (R = 0.425):
    //   V_top   = (0.000, -0.425)
    //   V_tr    = (0.368, -0.2125)
    //   V_br    = (0.368,  0.2125)
    // Ribbon consists of two smooth-joined convex quads (upper facet + descending wing facet)
    // forming a sculptural folded boomerang around the 120° sector:
    const UPPER_FACET: [(f32, f32); 4] = [
        (-0.015, -0.372), // crisp rounded start cleanly separated from previous ribbon
        (0.030, -0.402),  // top apex
        (0.354, -0.214),  // outer top-right peak
        (0.158, -0.130),  // inner fold hinge
    ];
    const WING_FACET: [(f32, f32); 4] = [
        (0.158, -0.130),  // inner fold hinge
        (0.354, -0.214),  // outer top-right peak
        (0.354, 0.048),   // lower-right outer tip (clean uniform gap before next ribbon)
        (0.168, -0.018),  // lower-right inner tip
    ];

    let d1 = sd_rounded_polygon(lx, ly, &UPPER_FACET, 0.042);
    let d2 = sd_rounded_polygon(lx, ly, &WING_FACET, 0.042);
    // Smooth union (k = 0.016) so the two facets join seamlessly with a crisp geometric crease
    let k = 0.016f32;
    let h = (k - (d1 - d2).abs()).max(0.0) / k;
    let d_union = d1.min(d2) - h * h * k * 0.25;

    // Gradient parameter along the ribbon from top-left shoulder (0.0) to lower-right tip (1.0)
    let t_along = (((lx + 0.02) * 0.55 + (ly + 0.40) * 0.85) / 0.56).clamp(0.0, 1.0);
    // Facet discriminator: <0 on upper sun-lit facet, >0 on right wing facet (creates real 3D origami crease!)
    // Crease line runs from hinge (0.158, -0.130) to peak (0.354, -0.214)
    let dx = 0.354 - 0.158;
    let dy = -0.214 - (-0.130);
    let cross = (lx - 0.158) * dy - (ly - (-0.130)) * dx;
    let facet_blend = (-cross / 0.012).clamp(-1.0, 1.0);
    (d_union, t_along, facet_blend)
}

#[inline]
fn rotate_ccw(x: f32, y: f32, cos_a: f32, sin_a: f32) -> (f32, f32) {
    (x * cos_a - y * sin_a, x * sin_a + y * cos_a)
}

fn shade_rtools_mark(nx: f32, ny: f32, aa_eps: f32) -> (f32, f32, f32, f32) {
    let cx = nx - 0.5;
    let cy = ny - 0.5;
    let mut col = (0.0f32, 0.0f32, 0.0f32, 0.0f32);

    // 3 upright symmetric ribbons at 0°, 120°, 240°
    // Exact sin/cos for 0°, -120°, -240°
    const ROT: [(f32, f32); 3] = [
        (1.0, 0.0),               // 0°   (Top-Right: Sapphire -> Sky)
        (-0.5, -0.8660254),       // -120° (Bottom: Cyan -> Emerald)
        (-0.5, 0.8660254),        // -240° (Top-Left: Violet -> Indigo)
    ];

    // Vibrant high-contrast palette that pops on both dark & light desktops/floating balls
    const PALETTE: [((f32, f32, f32), (f32, f32, f32)); 3] = [
        // Ribbon 0 (Top-Right): Electric Cobalt (#2563EB) -> Luminous Sky (#38BDF8)
        ((37.0, 99.0, 235.0), (56.0, 189.0, 248.0)),
        // Ribbon 1 (Bottom): Vivid Cyan (#0891B2) -> Fresh Emerald (#10B981)
        ((8.0, 165.0, 198.0), (16.0, 198.0, 138.0)),
        // Ribbon 2 (Left): Royal Violet (#7C3AED) -> Deep Indigo (#4338CA)
        ((139.0, 92.0, 246.0), (67.0, 56.0, 202.0)),
    ];

    for i in 0..3 {
        let (ca, sa) = ROT[i];
        let (lx, ly) = rotate_ccw(cx, cy, ca, sa);
        let (d, t_along, facet) = eval_ribbon(lx, ly);
        let alpha = smoothstep_edge(d, aa_eps);
        if alpha > 0.001 {
            let (c0, c1) = PALETTE[i];
            let mut r = c0.0 + (c1.0 - c0.0) * t_along;
            let mut g = c0.1 + (c1.1 - c0.1) * t_along;
            let mut b = c0.2 + (c1.2 - c0.2) * t_along;

            // Origami 2-facet 3D shading across the fold line
            if facet < 0.0 {
                // Upper facet catches cool ambient highlight
                let lift = (-facet) * 0.16;
                r += (248.0 - r) * lift;
                g += (252.0 - g) * lift;
                b += (255.0 - b) * lift;
            } else {
                // Descending wing facet has crisp sculpted depth
                let shade = facet * 0.14;
                r *= 1.0 - shade;
                g *= 1.0 - shade;
                b *= 1.0 - shade;
            }

            // Soft specular rim near outer edges
            let rim = (1.0 - ((-d).max(0.0) / 0.026).clamp(0.0, 1.0)) * 0.14;
            r += (255.0 - r) * rim;
            g += (255.0 - g) * rim;
            b += (255.0 - b) * rim;

            col = alpha_over(col, (r, g, b, alpha));
        }
    }

    // Center Precision Launch Spark (bold saturated jewel spark so it pops equally on light AND dark!)
    let d_spark = sd_four_point_spark(cx, cy, 0.142);
    let a_spark = smoothstep_edge(d_spark, aa_eps);
    if a_spark > 0.001 {
        let rad = (cx.hypot(cy) / 0.142).clamp(0.0, 1.0);
        // Core: crisp electric sky-white -> Mid: vivid sapphire (#2563EB) -> Tips: deep indigo (#3730A3)
        let (r, g, b) = if rad < 0.42 {
            let u = rad / 0.42;
            (
                238.0 - 158.0 * u,
                248.0 - 95.0 * u,
                255.0 - 5.0 * u,
            )
        } else {
            let u = (rad - 0.42) / 0.58;
            (
                80.0 - 38.0 * u,
                153.0 - 88.0 * u,
                250.0 - 38.0 * u,
            )
        };
        // Directional top-left highlight facet on the diamond star
        let diag_shine = (((-cx - cy) / 0.22).clamp(0.0, 1.0)) * 0.22;
        let r = r + (255.0 - r) * diag_shine;
        let g = g + (255.0 - g) * diag_shine;
        let b = b + (255.0 - b) * diag_shine;
        col = alpha_over(col, (r, g, b, a_spark));
    }

    col
}
