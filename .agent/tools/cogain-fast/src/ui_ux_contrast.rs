//! `ui-ux contrast`: tương phản cặp màu tự do hoặc cặp token của `index.css` (scope sáng), không cần trình duyệt.
use crate::ui_ux_color::{self as color, WHITE};
use std::collections::HashMap;

/// (fg, bg, ngưỡng): 4.5 cho chữ (1.4.3), 3.0 cho viền/vòng focus/nền nút (1.4.11). Cùng cặp với `ui-ux-flow probe`.
pub const PAIRS: &[(&str, &str, f64)] = &[
    ("--foreground", "--background", 4.5),
    ("--muted-foreground", "--background", 4.5),
    ("--muted-foreground", "--muted", 4.5),
    ("--primary-foreground", "--primary", 4.5),
    ("--primary", "--background", 3.0),
    ("--destructive", "--background", 4.5),
    ("--border", "--background", 3.0),
    ("--input", "--background", 3.0),
    ("--ring", "--background", 3.0),
    ("--accent-foreground", "--accent", 4.5),
    ("--secondary-foreground", "--secondary", 4.5),
    ("--popover-foreground", "--popover", 4.5),
];

/// Biến CSS custom property ở scope sáng (bỏ khối có `.dark` hoặc `prefers-color-scheme: dark`); khai báo sau ghi đè.
pub fn light_vars(css: &str) -> HashMap<String, String> {
    let css = strip_comments(css);
    let (mut vars, mut dark, mut start) = (HashMap::new(), vec![false], 0);
    let mut take = |decl: &str, dark: bool| {
        if let Some((k, v)) = decl.trim().split_once(':').filter(|(k, _)| !dark && k.starts_with("--")) {
            vars.insert(k.trim().to_string(), v.trim().to_string());
        }
    };
    for (i, ch) in css.char_indices() {
        match ch {
            '{' => {
                let sel = &css[start..i];
                dark.push(*dark.last().unwrap() || sel.contains(".dark") || sel.contains("color-scheme: dark"));
                start = i + 1;
            }
            '}' => {
                take(&css[start..i], *dark.last().unwrap());
                if dark.len() > 1 {
                    dark.pop();
                }
                start = i + 1;
            }
            ';' => {
                take(&css[start..i], *dark.last().unwrap());
                start = i + 1;
            }
            _ => {}
        }
    }
    vars
}

/// Nội tuyến `@import '<đường dẫn tương đối>'` (token brand/primitive nằm ở tệp shared); import gói như `tailwindcss` bỏ qua.
pub fn load_css(path: &std::path::Path) -> std::io::Result<String> {
    let text = std::fs::read_to_string(path)?;
    let mut out = String::with_capacity(text.len());
    for line in text.lines() {
        let target = line
            .trim()
            .strip_prefix("@import")
            .map(|r| r.trim().trim_end_matches(';').trim_matches(['\'', '"']));
        match target.filter(|t| t.starts_with('.')) {
            Some(t) => out.push_str(&load_css(&path.parent().unwrap_or(std::path::Path::new(".")).join(t))?),
            None => out.push_str(line),
        }
        out.push('\n');
    }
    Ok(out)
}

fn strip_comments(s: &str) -> String {
    let (mut out, mut rest) = (String::with_capacity(s.len()), s);
    while let Some(i) = rest.find("/*") {
        out.push_str(&rest[..i]);
        rest = rest[i..].find("*/").map_or("", |j| &rest[i + j + 2..]);
    }
    out + rest
}

/// Giải `var(--x[, fallback])` lồng nhau, tối đa 10 tầng.
pub fn resolve(vars: &HashMap<String, String>, name: &str) -> Option<String> {
    let mut v = vars.get(name)?.clone();
    for _ in 0..10 {
        let Some(inner) = v.strip_prefix("var(").and_then(|x| x.strip_suffix(')')) else { return Some(v) };
        let (n, fb) = inner.split_once(',').map_or((inner.trim(), None), |(n, f)| (n.trim(), Some(f.trim())));
        v = vars.get(n).cloned().or(fb.map(str::to_string))?;
    }
    None
}

pub struct Row {
    pub fg: String,
    pub bg: String,
    pub ratio: Option<f64>,
    pub min: f64,
}

pub fn css_rows(css: &str) -> Vec<Row> {
    let vars = light_vars(css);
    let rgb = |n: &str| resolve(&vars, n).and_then(|v| color::parse(&v));
    let mut rows: Vec<Row> = PAIRS
        .iter()
        .map(|(f, b, min)| {
            // Lượng tử 8-bit như pixel trình duyệt vẽ ra, để khớp số đo probe.
            let ratio = rgb(b).zip(rgb(f)).map(|(bg, fg)| {
                let bg = color::q8(color::over(bg, WHITE));
                color::ratio(color::q8(color::over(fg, bg)), bg)
            });
            Row { fg: f.to_string(), bg: b.to_string(), ratio, min: *min }
        })
        .collect();
    let white_on_destructive = rgb("--destructive").map(|d| color::ratio(WHITE, color::q8(color::over(d, WHITE))));
    rows.push(Row { fg: "white(text-white)".into(), bg: "--destructive".into(), ratio: white_on_destructive, min: 4.5 });
    rows
}

/// Trả mã thoát: 0 khi mọi cặp đạt, 1 khi có cặp trượt hoặc không giải được.
pub fn run(args: &[String]) -> Result<i32, Box<dyn std::error::Error>> {
    if args.first().map(String::as_str) != Some("--css") {
        let [fg, bg] = [args.first(), args.get(1)].map(|a| a.and_then(|a| color::parse(a)));
        let (Some(fg), Some(bg)) = (fg, bg) else {
            return Err("cú pháp: ui-ux contrast <fg> <bg> | ui-ux contrast --css <index.css>...".into());
        };
        let bg = color::over(bg, WHITE);
        let r = color::ratio(color::over(fg, bg), bg);
        println!("{r:.2}:1 chữ(4.5)={} viền/UI(3.0)={}", pass(r >= 4.5), pass(r >= 3.0));
        return Ok(i32::from(r < 4.5));
    }
    let mut failed = 0;
    for path in &args[1..] {
        println!("## {path}");
        for row in css_rows(&load_css(std::path::Path::new(path))?) {
            let ok = row.ratio.is_some_and(|r| r >= row.min);
            failed += usize::from(!ok);
            let shown = row.ratio.map_or("không giải được".into(), |r| format!("{r:.2}:1"));
            println!("{:<5} {:<22} trên {:<14} {shown} (ngưỡng {})", pass(ok), row.fg, row.bg, row.min);
        }
    }
    println!("trượt: {failed}");
    Ok(i32::from(failed > 0))
}

fn pass(ok: bool) -> &'static str {
    if ok { "ĐẠT" } else { "TRƯỢT" }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CSS: &str = "@theme { --brand-500: #2563eb; }\n:root { /* sáng */ --background: oklch(1 0 0); --primary: var(--brand-500); --ring: var(--missing, #999) }\n.dark { --background: oklch(0.145 0 0); }";

    #[test]
    fn light_scope_and_var_resolution() {
        let v = light_vars(CSS);
        assert_eq!(resolve(&v, "--background").as_deref(), Some("oklch(1 0 0)"), "khối .dark không ghi đè scope sáng");
        assert_eq!(resolve(&v, "--primary").as_deref(), Some("#2563eb"));
        assert_eq!(resolve(&v, "--ring").as_deref(), Some("#999"), "dùng fallback khi biến thiếu");
    }

    #[test]
    fn rows_flag_low_contrast_ring() {
        let rows = css_rows(CSS);
        let ring = rows.iter().find(|r| r.fg == "--ring").unwrap();
        assert!(ring.ratio.unwrap() < ring.min, "#999 trên trắng 2.85:1 trượt 3:1");
        assert!(rows.iter().find(|r| r.fg == "--foreground").unwrap().ratio.is_none());
    }
}
