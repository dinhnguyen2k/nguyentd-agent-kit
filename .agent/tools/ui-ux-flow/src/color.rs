//! Hàm màu tối thiểu cho probe: tỉ lệ tương phản WCAG giữa hai màu sRGB 0..1.

/// Trắng tuyệt đối, nền so sánh của `text-white`.
pub const WHITE: [f64; 3] = [1.0, 1.0, 1.0];

/// Độ sáng tương đối theo WCAG 2.x.
pub fn luminance(c: [f64; 3]) -> f64 {
    let f = |x: f64| if x <= 0.04045 { x / 12.92 } else { ((x + 0.055) / 1.055).powf(2.4) };
    0.2126 * f(c[0]) + 0.7152 * f(c[1]) + 0.0722 * f(c[2])
}

/// Tỉ lệ tương phản WCAG, luôn >= 1.
pub fn ratio(a: [f64; 3], b: [f64; 3]) -> f64 {
    let (la, lb) = (luminance(a), luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

/// Đổi RGB 8-bit sang 0..1.
pub fn from_u8(rgb: &[u8; 3]) -> [f64; 3] {
    rgb.map(|v| v as f64 / 255.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn black_on_white_is_twenty_one_to_one() {
        let r = ratio(from_u8(&[0, 0, 0]), WHITE);
        assert!((r - 21.0).abs() < 1e-9, "đen trên trắng phải 21:1, được {r}");
    }
}
