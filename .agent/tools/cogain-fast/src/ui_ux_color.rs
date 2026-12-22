//! Màu CSS -> sRGB và tỉ lệ tương phản WCAG 2.x (1.4.3, 1.4.11). Dùng cho `ui-ux contrast`.

/// sRGB 0..1 kèm alpha.
pub type Rgba = [f64; 4];
pub const WHITE: [f64; 3] = [1.0, 1.0, 1.0];

pub fn parse(s: &str) -> Option<Rgba> {
    let s = s.trim().to_ascii_lowercase();
    match s.as_str() {
        "white" => return Some([1.0, 1.0, 1.0, 1.0]),
        "black" => return Some([0.0, 0.0, 0.0, 1.0]),
        "transparent" => return Some([0.0, 0.0, 0.0, 0.0]),
        _ => {}
    }
    if let Some(hex) = s.strip_prefix('#') {
        return parse_hex(hex);
    }
    let (name, body) = s.split_once('(')?;
    let parts: Vec<&str> = body
        .trim_end_matches(')')
        .split(|c: char| c == ',' || c == '/' || c.is_whitespace())
        .filter(|p| !p.is_empty())
        .collect();
    let alpha = parts.get(3).map_or(Some(1.0), |a| num(a, 1.0))?;
    match name {
        "rgb" | "rgba" => Some([
            num(parts.first()?, 255.0)? / 255.0,
            num(parts.get(1)?, 255.0)? / 255.0,
            num(parts.get(2)?, 255.0)? / 255.0,
            alpha,
        ]),
        "oklch" => {
            let [r, g, b] = oklch_to_srgb(num(parts.first()?, 1.0)?, num(parts.get(1)?, 0.4)?, num(parts.get(2)?, 1.0)?);
            Some([r, g, b, alpha])
        }
        _ => None,
    }
}

/// Số CSS; `pct_scale` là giá trị tương ứng 100%.
fn num(p: &str, pct_scale: f64) -> Option<f64> {
    match p.strip_suffix('%') {
        Some(v) => v.parse::<f64>().ok().map(|v| v / 100.0 * pct_scale),
        None => p.trim_end_matches("deg").parse().ok(),
    }
}

fn parse_hex(h: &str) -> Option<Rgba> {
    let full: String = match h.len() {
        3 | 4 => h.chars().flat_map(|c| [c, c]).collect(),
        6 | 8 => h.to_string(),
        _ => return None,
    };
    let byte = |i: usize| u8::from_str_radix(&full[i..i + 2], 16).ok().map(|v| v as f64 / 255.0);
    Some([byte(0)?, byte(2)?, byte(4)?, if full.len() == 8 { byte(6)? } else { 1.0 }])
}

/// OKLCH -> sRGB (Björn Ottosson), cắt về gamut 0..1.
fn oklch_to_srgb(l: f64, c: f64, h_deg: f64) -> [f64; 3] {
    let (a, b) = (c * h_deg.to_radians().cos(), c * h_deg.to_radians().sin());
    let l_ = (l + 0.3963377774 * a + 0.2158037573 * b).powi(3);
    let m_ = (l - 0.1055613458 * a - 0.0638541728 * b).powi(3);
    let s_ = (l - 0.0894841775 * a - 1.2914855480 * b).powi(3);
    let lin = [
        4.0767416621 * l_ - 3.3077115913 * m_ + 0.2309699292 * s_,
        -1.2684380046 * l_ + 2.6097574011 * m_ - 0.3413193965 * s_,
        -0.0041960863 * l_ - 0.7034186147 * m_ + 1.7076147010 * s_,
    ];
    lin.map(|x| {
        let x = x.clamp(0.0, 1.0);
        if x <= 0.0031308 { 12.92 * x } else { 1.055 * x.powf(1.0 / 2.4) - 0.055 }
    })
}

/// Trộn màu có alpha lên nền đặc.
pub fn over(fg: Rgba, bg: [f64; 3]) -> [f64; 3] {
    [0, 1, 2].map(|i| fg[i] * fg[3] + bg[i] * (1.0 - fg[3]))
}

pub fn luminance(c: [f64; 3]) -> f64 {
    let f = |x: f64| if x <= 0.04045 { x / 12.92 } else { ((x + 0.055) / 1.055).powf(2.4) };
    0.2126 * f(c[0]) + 0.7152 * f(c[1]) + 0.0722 * f(c[2])
}

pub fn ratio(a: [f64; 3], b: [f64; 3]) -> f64 {
    let (la, lb) = (luminance(a), luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

/// Lượng tử 8-bit như pixel trình duyệt vẽ ra.
pub fn q8(c: [f64; 3]) -> [f64; 3] {
    c.map(|x| (x * 255.0).round() / 255.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(fg: &str, bg: &str) -> f64 {
        let b = over(parse(bg).unwrap(), WHITE);
        ratio(over(parse(fg).unwrap(), b), b)
    }

    fn hex8(c: [f64; 3]) -> [u8; 3] {
        c.map(|x| (x * 255.0).round() as u8)
    }

    #[test]
    fn wcag_known_pairs() {
        assert!((r("#000", "#fff") - 21.0).abs() < 1e-9);
        assert!((r("#fff", "#fff") - 1.0).abs() < 1e-9);
        assert!((r("#767676", "#ffffff") - 4.54).abs() < 0.01, "ngưỡng AA nhỏ nhất của xám trên trắng");
        assert!(r("#777777", "#ffffff") < 4.5, "#777 trượt AA (4.48)");
        assert!((r("rgb(0 0 255)", "white") - 8.59).abs() < 0.01);
    }

    #[test]
    fn oklch_matches_tailwind_neutrals() {
        // Tailwind v4 neutral: 950 #0a0a0a, 500 #737373, 200 #e5e5e5.
        for (css, want) in [
            ("oklch(0.145 0 0)", [10, 10, 10]),
            ("oklch(0.556 0 0)", [115, 115, 115]),
            ("oklch(92.2% 0 0)", [229, 229, 229]),
            ("oklch(1 0 0)", [255, 255, 255]),
        ] {
            let got = hex8(over(parse(css).unwrap(), WHITE));
            assert!(got.iter().zip(want).all(|(g, w)| (*g as i32 - w).abs() <= 1), "{css}: {got:?} != {want:?}");
        }
    }

    #[test]
    fn alpha_composites_over_background() {
        // Trắng 10% trên đen: gần như đen, tương phản thấp.
        let c = over(parse("oklch(1 0 0 / 10%)").unwrap(), [0.0; 3]);
        assert!((c[0] - 0.1).abs() < 1e-9 && ratio(c, [0.0; 3]) < 1.3);
        assert_eq!(parse("#d92d20").map(|c| hex8([c[0], c[1], c[2]])), Some([0xd9, 0x2d, 0x20]));
    }
}
