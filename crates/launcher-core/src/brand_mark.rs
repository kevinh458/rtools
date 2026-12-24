// Shared SDF brand mark renderer for RTools (used by both launcher-core runtime and launcher-app build.rs).
// Design: Deep-Space Graphite Apple Squircle + Minimalist Rounded Pure-White "R"
// - Continuous-curvature squircle with pure transparent corners (compatible with taskbar/tray & corner tests)
// - Subtle top glass sheen, precision hairline rim highlight, soft glyph drop shadow & layered 78% white leg
// - 4x4 SSAA with analytical Euclidean SDF edge smoothing for razor-sharp 16px..256px rendering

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

/// First-order Euclidean signed distance to a superellipse (Apple squircle) centered at origin.
#[inline]
fn sd_squircle(cx: f32, cy: f32, radius: f32, p: f32) -> f32 {
    let ax = cx.abs() / radius;
    let ay = cy.abs() / radius;
    let v = ax.powf(p) + ay.powf(p);
    if v < 1e-12 {
        return -radius;
    }
    let grad_mag = (ax.powf(2.0 * p - 2.0) + ay.powf(2.0 * p - 2.0)).sqrt().max(1e-6);
    radius * (v - v.powf(1.0 - 1.0 / p)) / grad_mag
}

/// Exact signed distance to an axis-aligned rounded box centered at `(cx, cy)` with half-extents `(hx, hy)`.
#[inline]
fn sd_rounded_box(px: f32, py: f32, cx: f32, cy: f32, hx: f32, hy: f32, r: f32) -> f32 {
    let qx = (px - cx).abs() - (hx - r);
    let qy = (py - cy).abs() - (hy - r);
    let out_d = qx.max(0.0).hypot(qy.max(0.0));
    let in_d = qx.max(qy).min(0.0);
    out_d + in_d - r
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

/// Pure-white minimalist rounded "R" stem + upper bowl with clean D counter cutout (256px normalized).
#[inline]
fn sd_r_body(nx: f32, ny: f32) -> f32 {
    const INV: f32 = 1.0 / 256.0;
    // Left vertical stem: x in [70..106], y in [64..198], rounded corners r=12
    let d_stem = sd_rounded_box(
        nx,
        ny,
        88.0 * INV,
        131.0 * INV,
        18.0 * INV,
        67.0 * INV,
        12.0 * INV,
    );
    // Upper arch connecting bar: x in [82..145], y in [64..158] (overlaps stem cleanly)
    let d_bar = sd_rounded_box(
        nx,
        ny,
        113.5 * INV,
        111.0 * INV,
        31.5 * INV,
        47.0 * INV,
        0.0,
    );
    // Upper bowl semicircular right end: center (145, 111), radius 47 -> reaches x=192, y in [64..158]
    let d_bowl_cap = (nx - 145.0 * INV).hypot(ny - 111.0 * INV) - 47.0 * INV;
    let d_outer = d_stem.min(d_bar).min(d_bowl_cap);

    // Inner counter D-hole: x in [106..136], y in [96..128] + right semicircle (136, 112, r=16)
    let d_hole_rect = sd_rounded_box(
        nx,
        ny,
        121.0 * INV,
        112.0 * INV,
        15.0 * INV,
        16.0 * INV,
        0.0,
    );
    let d_hole_cap = (nx - 136.0 * INV).hypot(ny - 112.0 * INV) - 16.0 * INV;
    let d_hole = d_hole_rect.min(d_hole_cap);

    d_outer.max(-d_hole)
}

/// Layered soft-white diagonal rounded leg of "R" (256px normalized).
#[inline]
fn sd_r_leg(nx: f32, ny: f32) -> f32 {
    const INV: f32 = 1.0 / 256.0;
    const LEG_PTS: [(f32, f32); 4] = [
        (130.0 * INV, 151.0 * INV),
        (158.0 * INV, 151.0 * INV),
        (185.0 * INV, 190.0 * INV),
        (157.0 * INV, 190.0 * INV),
    ];
    sd_rounded_polygon(nx, ny, &LEG_PTS, 8.0 * INV)
}

fn shade_rtools_mark(nx: f32, ny: f32, aa_eps: f32) -> (f32, f32, f32, f32) {
    let cx = nx - 0.5;
    let cy = ny - 0.5;

    // 1. Continuous-curvature Apple Squircle base (radius 118/256, pure transparent corners)
    let d_base = sd_squircle(cx, cy, 118.0 / 256.0, 3.65);
    let base_alpha = smoothstep_edge(d_base, aa_eps);
    if base_alpha <= 0.001 {
        return (0.0, 0.0, 0.0, 0.0);
    }

    // Deep-Space Graphite diagonal gradient: (15%, 0%) -> (85%, 100%)
    // #475569 (71, 85, 105) -> #1E293B (30, 41, 59) at 52% -> #0B1120 (11, 17, 32)
    let t_grad = (((nx - 0.15) * 0.70 + ny * 1.00) / (0.70 * 0.70 + 1.0)).clamp(0.0, 1.0);
    let (mut r, mut g, mut b) = if t_grad < 0.52 {
        let u = t_grad / 0.52;
        (
            71.0 + (30.0 - 71.0) * u,
            85.0 + (41.0 - 85.0) * u,
            105.0 + (59.0 - 105.0) * u,
        )
    } else {
        let u = (t_grad - 0.52) / 0.48;
        (
            30.0 + (11.0 - 30.0) * u,
            41.0 + (17.0 - 41.0) * u,
            59.0 + (32.0 - 59.0) * u,
        )
    };

    // 2. Subtle top glass sheen ellipse clipped to squircle
    let ex = (nx - 0.5) / (122.0 / 256.0);
    let ey = (ny - (38.0 / 256.0)) / (74.0 / 256.0);
    let e_dist = ex * ex + ey * ey;
    if e_dist < 1.0 {
        let sheen_fade = (1.0 - (ny / 0.62)).clamp(0.0, 1.0);
        let soft_edge = (1.0 - e_dist).sqrt();
        let sheen_a = 0.22 * sheen_fade * soft_edge;
        r += (255.0 - r) * sheen_a;
        g += (255.0 - g) * sheen_a;
        b += (255.0 - b) * sheen_a;
    }

    // 3. Precision hairline inner rim highlight (smooth continuous top-light to bottom-shade)
    let rim_w = 3.0 / 256.0;
    if d_base > -rim_w - aa_eps {
        let rim_inner = 1.0 - smoothstep_edge(d_base + rim_w, aa_eps);
        if rim_inner > 0.001 {
            if ny < 0.58 {
                let u = (1.0 - ny / 0.58).clamp(0.0, 1.0);
                let rim_a = 0.36 * u * u * rim_inner;
                r += (255.0 - r) * rim_a;
                g += (255.0 - g) * rim_a;
                b += (255.0 - b) * rim_a;
            } else {
                let u = ((ny - 0.58) / 0.42).clamp(0.0, 1.0);
                let rim_a = 0.18 * u * u * rim_inner;
                r *= 1.0 - rim_a;
                g *= 1.0 - rim_a;
                b *= 1.0 - rim_a;
            }
        }
    }

    let mut col = (r, g, b, base_alpha);

    // 4. Soft drop shadow beneath the white "R" glyph (offset +6px downward)
    let sy = ny - (6.0 / 256.0);
    let d_shadow = sd_r_body(nx, sy).min(sd_r_leg(nx, sy));
    let shadow_a = if d_shadow < 0.055 {
        let falloff = (-d_shadow.max(0.0) / 0.022).exp();
        0.22 * falloff * base_alpha
    } else {
        0.0
    };
    if shadow_a > 0.001 {
        col = alpha_over(col, (0.0, 0.0, 0.0, shadow_a));
    }

    // 5. Layered soft-white diagonal leg (78% opacity, rendered behind/joined cleanly with pure-white body)
    let d_leg = sd_r_leg(nx, ny);
    let a_leg = smoothstep_edge(d_leg, aa_eps) * 0.78 * base_alpha;
    if a_leg > 0.001 {
        col = alpha_over(col, (255.0, 255.0, 255.0, a_leg));
    }

    // 6. Crisp pure-white rounded "R" stem + upper bowl on top
    let d_body = sd_r_body(nx, ny);
    let a_body = smoothstep_edge(d_body, aa_eps) * base_alpha;
    if a_body > 0.001 {
        col = alpha_over(col, (255.0, 255.0, 255.0, a_body));
    }

    col
}
