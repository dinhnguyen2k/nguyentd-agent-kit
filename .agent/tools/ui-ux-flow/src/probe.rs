//! `probe`: dựng primitive @shared/ui thật trên Vite dev bizdoc, đo qua CDP, chấm ngưỡng invariant và so với kết quả tham chiếu.
use crate::color::{self, from_u8, WHITE};
/// Cặp token (chữ/nền, ngưỡng WCAG). Trùng với cogain-fast `ui_ux_contrast::PAIRS`, giữ đồng bộ tay.
const PAIRS: &[(&str, &str, f64)] = &[
    ("--foreground", "--background", 4.5), ("--muted-foreground", "--background", 4.5), ("--muted-foreground", "--muted", 4.5),
    ("--primary-foreground", "--primary", 4.5), ("--primary", "--background", 3.0), ("--destructive", "--background", 4.5),
    ("--border", "--background", 3.0), ("--input", "--background", 3.0), ("--ring", "--background", 3.0),
    ("--accent-foreground", "--accent", 4.5), ("--secondary-foreground", "--secondary", 4.5), ("--popover-foreground", "--popover", 4.5),
];
use base64::Engine;
use headless_chrome::browser::tab::{point::Point, RequestPausedDecision};
use headless_chrome::protocol::cdp::{Emulation, Fetch};
use headless_chrome::{Browser, LaunchOptions, Tab};
use serde_json::{json, Map, Value};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::thread::sleep;
use std::time::{Duration, Instant};

type Res<T> = Result<T, Box<dyn std::error::Error>>;
const HARNESS: &str = include_str!("../assets/harness.js");
const PAGE: &str = include_str!("../assets/page.js");
const OVERLAYS: [(&str, &str, &str); 6] = [
    ("dropdown", r#"[data-t="menu-trigger"]"#, r#"[data-slot="dropdown-menu-content"]"#),
    ("dialog", r#"[data-t="dialog-trigger"]"#, r#"[data-slot="dialog-content"]"#),
    ("alert-dialog", r#"[data-t="alert-trigger"]"#, r#"[role="alertdialog"]"#),
    ("popover", r#"[data-t="popover-trigger"]"#, r#"[data-slot="popover-content"]"#),
    ("select", r#"[data-t="select-trigger"]"#, r#"[role="listbox"]"#),
    ("combobox", r#"[data-t="combobox-wrap"] button"#, r#"[cmdk-list], [role="listbox"]"#),
];
const TOOLTIP_OPEN: &str = r#"[data-slot="tooltip-content"][data-state$="open"]"#;
/// Dung sai đo hover: đồng hồ trong trang, lệch giữa các lần chạy chủ yếu do một khung hình 16ms và lịch React dev [INFERENCE].
const TIMING_TOLERANCE_MS: f64 = 50.0;

pub fn run(args: &[String]) -> Res<i32> {
    let opt = |k: &str| args.iter().position(|a| a == k).and_then(|i| args.get(i + 1)).cloned();
    let origin = opt("--origin").unwrap_or("http://localhost:3003".into());
    let out = PathBuf::from(opt("--out").unwrap_or("/tmp/ui-ux-flow/probe.json".into()));
    let started = Instant::now();
    let root = std::env::current_dir()?.canonicalize()?;
    let shared = format!("/@fs{}/frontend/shared/", root.display());
    let index = http_get(&origin, "/")?;
    let script = format!("<script type=\"module\">{}</script>", HARNESS.replace("__SHARED__", &shared));
    // Vite có thể gắn `?t=<timestamp>` sau HMR nên tìm theo tiền tố.
    let start = index.find(r#"<script type="module" src="/src/main.tsx"#).ok_or("không thấy script /src/main.tsx trong index.html (Vite bizdoc đang chạy?)")?;
    let end = start + index[start..].find("</script>").ok_or("thẻ script main.tsx không đóng")? + "</script>".len();
    let html = format!("{}{script}{}", &index[..start], &index[end..]);

    let chrome = opt("--chrome").map(PathBuf::from).or_else(find_chrome).ok_or("không tìm thấy Chromium; truyền --chrome <path>")?;
    let browser = Browser::new(LaunchOptions { headless: true, sandbox: false, path: Some(chrome), window_size: Some((1440, 900)), idle_browser_timeout: Duration::from_secs(600), ..Default::default() })?;
    let mut result = json!({ "origin": origin, "build": "vite dev (React development)", "engine": "rust headless_chrome CDP" });
    for motion in ["no-preference", "reduce"] {
        let tab = browser.new_tab()?;
        result[motion] = measure(&tab, &origin, &html, motion)?;
        let _ = tab.close(true);
    }
    result["elapsedMs"] = json!(started.elapsed().as_millis() as u64);
    if let Some(dir) = out.parent() { std::fs::create_dir_all(dir)?; }
    std::fs::write(&out, serde_json::to_string_pretty(&result)?)?;

    let verdicts = verdicts(&result);
    for (ok, id, text) in &verdicts { println!("{:<5} {id:<10} {text}", if *ok { "ĐẠT" } else { "TRƯỢT" }); }
    let failed = verdicts.iter().filter(|v| !v.0).count();
    let mismatched = match opt("--compare") {
        Some(p) => compare(&serde_json::from_str(&std::fs::read_to_string(&p)?)?, &result),
        None => 0,
    };
    println!("kết quả: {} | trượt {failed}/{} | lệch tham chiếu {mismatched} | {} ms", out.display(), verdicts.len(), started.elapsed().as_millis());
    Ok(i32::from(failed + mismatched > 0))
}

fn http_get(origin: &str, path: &str) -> Res<String> {
    let host = origin.strip_prefix("http://").ok_or("--origin phải là http://host:port")?;
    let mut s = std::net::TcpStream::connect(host)?;
    write!(s, "GET {path} HTTP/1.0\r\nHost: {host}\r\nAccept: text/html\r\n\r\n")?;
    let mut raw = String::new();
    s.read_to_string(&mut raw)?;
    let (head, body) = raw.split_once("\r\n\r\n").ok_or("phản hồi HTTP hỏng")?;
    if !head.lines().next().is_some_and(|l| l.contains(" 200")) { return Err(format!("GET {origin}{path}: {}", head.lines().next().unwrap_or("")).into()) }
    Ok(body.to_string())
}

/// Bản chrome-headless-shell mới nhất Playwright đã tải (cùng engine `chromium.launch({headless:true})`), sau đó tới Chromium đầy đủ.
fn find_chrome() -> Option<PathBuf> {
    let base = PathBuf::from(std::env::var("HOME").ok()?).join(".cache/ms-playwright");
    let mut dirs: Vec<_> = std::fs::read_dir(&base).ok()?.flatten().map(|e| e.path()).collect();
    let rev = |p: &PathBuf| p.file_name().and_then(|n| n.to_string_lossy().rsplit('-').next()?.parse::<u32>().ok());
    dirs.sort_by_key(|p| std::cmp::Reverse(rev(p)));
    [("chromium_headless_shell-", "chrome-headless-shell-linux64/chrome-headless-shell"), ("chromium-", "chrome-linux64/chrome")].iter()
        .find_map(|(prefix, bin)| dirs.iter().filter(|d| d.file_name().is_some_and(|n| n.to_string_lossy().starts_with(prefix))).map(|d| d.join(bin)).find(|p| p.exists()))
}

/// Biểu thức có thể trả Promise; kết quả đi qua JSON để giữ nguyên cấu trúc.
fn js(tab: &Tab, expr: &str) -> Res<Value> {
    let v = tab.evaluate(&format!("Promise.resolve({expr}).then((v) => JSON.stringify(v))"), true)?.value;
    Ok(match v.as_ref().and_then(Value::as_str) { Some(s) => serde_json::from_str(s)?, None => Value::Null })
}

fn lit(s: &str) -> String { Value::from(s).to_string() }

fn point(tab: &Tab, sel: &str) -> Res<Point> {
    let b = js(tab, &format!("__p.box({})", lit(sel)))?;
    Ok(Point { x: b["x"].as_f64().ok_or(format!("không thấy {sel}"))?, y: b["y"].as_f64().unwrap_or_default() })
}

/// Thời gian (ms) tới khi biểu thức JS đúng, None nếu quá hạn.
fn wait_true(tab: &Tab, expr: &str, timeout_ms: u64) -> Res<Option<u64>> {
    let t0 = Instant::now();
    loop {
        if js(tab, expr)? == Value::Bool(true) { return Ok(Some(t0.elapsed().as_millis() as u64)) }
        if t0.elapsed() > Duration::from_millis(timeout_ms) { return Ok(None) }
        sleep(Duration::from_millis(5));
    }
}

fn ms(n: u64) { sleep(Duration::from_millis(n)) }

fn measure(tab: &Tab, origin: &str, html: &str, motion: &str) -> Res<Value> {
    tab.call_method(Emulation::SetEmulatedMedia { media: None, features: Some(vec![Emulation::MediaFeature { name: "prefers-reduced-motion".into(), value: motion.into() }]) })?;
    let body = base64::engine::general_purpose::STANDARD.encode(html);
    tab.enable_fetch(Some(&[Fetch::RequestPattern { url_pattern: Some(format!("{origin}/__harness")), resource_Type: None, request_stage: Some(Fetch::RequestStage::Request) }]), None)?;
    tab.enable_request_interception(Arc::new(move |_, _, ev: Fetch::events::RequestPausedEvent| RequestPausedDecision::Fulfill(Fetch::FulfillRequest {
        request_id: ev.params.request_id, response_code: 200, response_headers: Some(vec![Fetch::HeaderEntry { name: "Content-Type".into(), value: "text/html; charset=utf-8".into() }]),
        binary_response_headers: None, body: Some(body.clone()), response_phrase: None,
    })))?;
    tab.navigate_to(&format!("{origin}/__harness"))?;
    wait_true(tab, r#"!!(window.__ready && document.querySelector('[data-t="btn-default"]'))"#, 90_000)?.ok_or("harness không sẵn sàng sau 90s")?;
    ms(800);
    tab.evaluate(PAGE, false)?;
    let away = Point { x: 1400.0, y: 880.0 };
    let mut r = Map::new();
    r.insert("viewport".into(), js(tab, "__p.viewport()")?);
    if motion == "no-preference" {
        r.insert("lang".into(), js(tab, "__p.lang()")?);
        let mut sizes = js(tab, "__p.sizes()")?;
        sizes.as_object_mut().into_iter().flat_map(|m| m.values_mut()).filter_map(Value::as_object_mut).for_each(|b| { b.remove("x"); b.remove("y"); });
        r.insert("sizes".into(), sizes);
        let mut label_click = Map::new();
        for (k, label) in [("checkbox", "checkbox-label"), ("switch", "switch-label")] {
            let state = |t: &Tab| js(t, &format!("__p.state({})", lit(&format!("[data-t=\"{k}\"]"))));
            let before = state(tab)?;
            tab.click_point(point(tab, &format!("[data-t=\"{label}\"]"))?)?;
            label_click.insert(k.into(), json!(format!("{}->{}", before.as_str().unwrap_or("?"), state(tab)?.as_str().unwrap_or("?"))));
        }
        r.insert("labelClick".into(), label_click.into());
        for label in ["checkbox-label", "switch-label"] { tab.click_point(point(tab, &format!("[data-t=\"{label}\"]"))?)?; }
        tab.click_point(away)?;
        let mut order = Vec::new();
        for _ in 0..20 {
            tab.press_key("Tab")?;
            ms(400); // chờ hết transition box-shadow 150ms để đo trạng thái focus cuối
            let mut f = js(tab, "__p.focus()")?;
            if let Some(o) = f.as_object_mut() { o.insert("indicatorMax".into(), json!(round2(indicator_max(o)))); }
            order.push(f);
        }
        r.insert("tabOrder".into(), order.into());
        tab.click_point(away)?;
    }
    let mut overlays = Map::new();
    for (k, trig, content) in OVERLAYS {
        js(tab, "__p.armAnims()")?;
        tab.click_point(point(tab, trig)?)?;
        let open = js(tab, &format!("__p.waitOpen({}, 5000)", lit(content)))?;
        let mut o = json!({ "appeared": !open.is_null(), "openMs": open["ms"], "animsOnOpen": open["anims"] });
        ms(700);
        o["contentBox"] = js(tab, &format!("__p.contentBox({})", lit(content)))?;
        if k == "dialog" && motion == "no-preference" { o["closeXButton"] = js(tab, "__p.closeX()")?; }
        tab.press_key("Escape")?;
        ms(630);
        o["focusReturned"] = js(tab, &format!("__p.isActive({})", lit(trig)))?;
        o["activeAfterClose"] = js(tab, "__p.active()")?;
        o["stillOpen"] = js(tab, &format!("__p.exists({})", lit(content)))?;
        overlays.insert(k.into(), o);
    }
    r.insert("overlays".into(), overlays.into());
    let (tip, arm) = (r#"[data-t="btn-tooltip"]"#, format!("__p.armHover({}, {})", lit(r#"[data-t="btn-tooltip"]"#), lit(TOOLTIP_OPEN)));
    js(tab, &arm)?;
    tab.move_mouse_to_point(point(tab, tip)?)?;
    r.insert("tooltipAppearMs".into(), js(tab, "__p.hoverMs(3000)")?);
    tab.move_mouse_to_point(away)?;
    ms(400);
    if motion == "no-preference" {
        r.insert("comboboxSemantics".into(), js(tab, "__p.combobox()")?);
        let names: Vec<&str> = PAIRS.iter().flat_map(|(f, b, _)| [*f, *b]).collect();
        let c = js(tab, &format!("__p.colors({})", json!(names)))?;
        let rgb = |v: &Value| -> [f64; 3] { from_u8(&[0, 1, 2].map(|i| v[i].as_u64().unwrap_or(0) as u8)) };
        let var = |n: &str| rgb(&c["vars"][n]);
        let mut rows: Vec<Value> = PAIRS.iter().map(|(f, b, min)| json!({ "fg": f, "bg": b, "ratio": round2(color::ratio(var(f), var(b))), "min": min })).collect();
        rows.push(json!({ "fg": "white(text-white)", "bg": "--destructive", "ratio": round2(color::ratio(WHITE, var("--destructive"))), "min": 4.5 }));
        for (fg, key, min) in [("input::placeholder", "placeholder", 4.5), ("checkbox border (unchecked)", "checkboxBorder", 3.0), ("switch track (unchecked)", "switchTrack", 3.0)] {
            rows.push(json!({ "fg": fg, "bg": "white", "ratio": round2(color::ratio(rgb(&c[key]), WHITE)), "min": min }));
        }
        r.insert("contrast".into(), rows.into());
    }
    Ok(r.into())
}

fn round2(x: f64) -> f64 { (x * 100.0).round() / 100.0 }

/// Tương phản lớn nhất của chỉ báo focus (lớp ring spread > 0 hoặc outline) so với nền trắng.
fn indicator_max(f: &Map<String, Value>) -> f64 {
    let rgb = |v: &Value| from_u8(&[0, 1, 2].map(|i| v[i].as_u64().unwrap_or(255) as u8));
    let ring = f["ringLayers"].as_array().into_iter().flatten().map(|l| color::ratio(rgb(&l["rgb"]), WHITE));
    let o = &f["outline"];
    let outline = (o["style"] != "none" && o["width"].as_f64().unwrap_or(0.0) > 0.0).then(|| color::ratio(rgb(&o["rgb"]), WHITE));
    ring.chain(outline).fold(1.0, f64::max)
}

/// Ngưỡng của invariant đo được ở mức primitive; mỗi dòng nêu số đo để người đọc tự kiểm.
pub fn verdicts(r: &Value) -> Vec<(bool, &'static str, String)> {
    let np = &r["no-preference"];
    let mut v = Vec::new();
    let appear = np["tooltipAppearMs"].as_f64().unwrap_or(f64::MAX);
    // "Hover sang nút kề <= 100ms" chưa đo được: di chuột CDP nhảy cóc không mở được tooltip thứ hai (đã thử 3 cách), xem workflow.
    v.push((appear <= 300.0 + TIMING_TOLERANCE_MS, "UX-OVL-07", format!("hover icon button tới tooltip {} (ngưỡng 300 + dung sai {TIMING_TOLERANCE_MS})", np["tooltipAppearMs"])));
    let content_anims = |mode: &str| -> Vec<Value> {
        r[mode]["overlays"].as_object().into_iter().flat_map(|m| m.values()).flat_map(|o| o["animsOnOpen"].as_array().cloned().unwrap_or_default())
            .filter(|a| a["el"].as_str().is_some_and(|e| !e.ends_with("-trigger") && e != "BUTTON")).collect()
    };
    let max_dur = content_anims("no-preference").iter().filter_map(|a| a["dur"].as_f64()).fold(0.0, f64::max);
    v.push((max_dur <= 400.0, "UX-MOT-01", format!("animation lớn nhất khi mở overlay {max_dur}ms (ngưỡng 400)")));
    let moving = |a: &Value| a["props"].as_array().into_iter().flatten().any(|p| p.as_str().is_some_and(|p| ["transform", "translate", "scale", "rotate"].contains(&p)));
    let reduce = content_anims("reduce");
    let mut bad: Vec<String> = reduce.iter().filter(|a| { let d = a["dur"].as_f64().unwrap_or(0.0); if moving(a) { d > 1.0 } else { d > 200.0 } })
        .map(|a| format!("{}:{}:{}ms", a["el"].as_str().unwrap_or("?"), a["name"].as_str().unwrap_or("?"), a["dur"])).collect();
    bad.sort();
    bad.dedup();
    v.push((bad.is_empty(), "UX-MOT-02", format!("reduce: {} animation còn chuyển động {bad:?}", bad.len())));
    let small: Vec<String> = np["sizes"].as_object().into_iter().flatten()
        .filter(|(k, b)| !k.ends_with("-label") && !["combobox-wrap", "radiogroup", "dialog-input"].contains(&k.as_str()) && (b["w"].as_f64().unwrap_or(0.0) < 24.0 || b["h"].as_f64().unwrap_or(0.0) < 24.0))
        .map(|(k, b)| format!("{k} {}x{}", b["w"], b["h"])).collect();
    v.push((small.is_empty(), "UX-A11Y-01", format!("vùng bấm < 24px (chưa tính ngoại lệ khoảng cách, nhãn bấm được {}): {small:?}", np["labelClick"])));
    let stops: Vec<&Value> = np["tabOrder"].as_array().into_iter().flatten().filter(|f| !f.is_null()).collect();
    let invisible: Vec<&str> = stops.iter().filter(|f| f["focusVisible"] != true || f["indicatorMax"].as_f64().unwrap_or(1.0) <= 1.0).filter_map(|f| f["t"].as_str()).collect();
    v.push((invisible.is_empty() && !stops.is_empty(), "UX-A11Y-04", format!("{} điểm dừng Tab, không thấy chỉ báo focus: {invisible:?}", stops.len())));
    let weak: Vec<String> = stops.iter().filter(|f| f["indicatorMax"].as_f64().unwrap_or(0.0) < 3.0).map(|f| format!("{} {}", f["t"].as_str().unwrap_or("?"), f["indicatorMax"])).collect();
    v.push((weak.is_empty(), "UX-A11Y-08", format!("vòng focus < 3:1 trên nền trắng: {}/{} {weak:?}", weak.len(), stops.len())));
    let rows = np["contrast"].as_array().cloned().unwrap_or_default();
    for (id, text) in [("UX-A11Y-03", true), ("UX-A11Y-08", false)] {
        let fails: Vec<String> = rows.iter().filter(|c| (c["min"].as_f64() == Some(4.5)) == text && c["ratio"].as_f64() < c["min"].as_f64())
            .map(|c| format!("{} trên {} {}:1", c["fg"].as_str().unwrap_or("?"), c["bg"].as_str().unwrap_or("?"), c["ratio"])).collect();
        v.push((fails.is_empty(), id, format!("cặp {} trượt: {fails:?}", if text { "chữ 4.5:1" } else { "viền/UI 3:1" })));
    }
    let lang = np["lang"].as_str().unwrap_or("");
    v.push((lang.starts_with("vi"), "UX-A11Y-09", format!("html lang=\"{lang}\"")));
    let focus_lost: Vec<String> = ["no-preference", "reduce"].iter().flat_map(|m| r[*m]["overlays"].as_object().into_iter().flatten().filter(|(_, o)| o["focusReturned"] != true || o["stillOpen"] != false).map(move |(k, _)| format!("{m}/{k}"))).collect();
    v.push((focus_lost.is_empty(), "UX-A11Y-04", format!("Escape đóng overlay và trả focus về trigger, lỗi: {focus_lost:?}")));
    v
}

/// So từng số đo với kết quả tham chiếu; in dòng lệch và trả số lệch.
pub fn compare(reference: &Value, cur: &Value) -> usize {
    let mut checked = 0;
    let mut bad = Vec::new();
    let mut eq = |name: String, a: &Value, b: &Value, tol: f64| {
        checked += 1;
        let ok = match (a.as_f64(), b.as_f64()) { (Some(x), Some(y)) => (x - y).abs() <= tol, _ => a == b };
        if !ok { bad.push(format!("{name}: tham chiếu {a} / rust {b}")) }
    };
    let (rn, cn) = (&reference["no-preference"], &cur["no-preference"]);
    for (k, b) in rn["sizes"].as_object().into_iter().flatten() {
        for d in ["w", "h"] { eq(format!("sizes.{k}.{d}"), &b[d], &cn["sizes"][k][d], 0.5) }
    }
    eq("labelClick".into(), &rn["labelClick"], &cn["labelClick"], 0.0);
    for (i, f) in rn["tabOrder"].as_array().into_iter().flatten().enumerate() {
        let g = &cn["tabOrder"][i];
        if f.is_null() { eq(format!("tabOrder[{i}]"), f, g, 0.0); continue }
        for k in ["t", "focusVisible"] { eq(format!("tabOrder[{i}].{k}"), &f[k], &g[k], 0.0) }
        for k in ["w", "h"] { eq(format!("tabOrder[{i}].{k}"), &f[k], &g[k], 1.0) }
        // Tham chiếu chỉ tính lớp box-shadow; indicatorMax của Rust còn tính outline nên so riêng phần ring.
        let ring = |x: &Value| x["ringLayers"].as_array().into_iter().flatten()
            .map(|l| l["vsWhite"].as_f64().unwrap_or_else(|| round2(color::ratio(from_u8(&[0, 1, 2].map(|i| l["rgb"][i].as_u64().unwrap_or(255) as u8)), WHITE))))
            .fold(1.0, f64::max);
        eq(format!("tabOrder[{i}].ringVsWhite"), &json!(ring(f)), &json!(ring(g)), 0.05);
    }
    for m in ["no-preference", "reduce"] {
        for (k, o) in reference[m]["overlays"].as_object().into_iter().flatten() {
            let g = &cur[m]["overlays"][k];
            for f in ["appeared", "focusReturned", "stillOpen", "contentBox"] { eq(format!("{m}.{k}.{f}"), &o[f], &g[f], 0.0) }
            // Tham chiếu chụp getAnimations() một lần sau 40ms nên chỉ là tập con; Rust ghi mọi animation bắt đầu khi mở.
            let durs = |x: &Value| -> Vec<String> { x["animsOnOpen"].as_array().into_iter().flatten().filter(|a| !a["el"].as_str().unwrap_or("").ends_with("-trigger")).map(|a| format!("{}:{}:{}", a["el"].as_str().unwrap_or("?"), a["name"].as_str().unwrap_or("?"), a["dur"])).collect() };
            let (want, got) = (durs(o), durs(g));
            let missing: Vec<&String> = want.iter().filter(|a| !got.contains(a)).collect();
            eq(format!("{m}.{k}.animsOnOpen(content) thiếu"), &json!(missing), &json!([]), 0.0);
        }
        // Tham chiếu đo bằng Playwright waitForSelector (poll thưa) nên là cận trên; Rust đo bằng đồng hồ trong trang.
        let (want, got) = (reference[m]["tooltipAppearMs"].as_f64(), cur[m]["tooltipAppearMs"].as_f64());
        eq(format!("{m}.tooltipAppearMs <= tham chiếu"), &json!(want.map(|w| w >= got.unwrap_or(f64::MAX))), &json!(Some(true)), 0.0);
    }
    for k in ["role", "ariaExpanded", "ariaHaspopup"] { eq(format!("comboboxSemantics.{k}"), &rn["comboboxSemantics"][k], &cn["comboboxSemantics"][k], 0.0) }
    for c in rn["contrast"].as_array().into_iter().flatten() {
        let g = cn["contrast"].as_array().into_iter().flatten().find(|x| x["fg"] == c["fg"] && x["bg"] == c["bg"]).map_or(Value::Null, |x| x["ratio"].clone());
        eq(format!("contrast {} / {}", c["fg"].as_str().unwrap_or("?"), c["bg"].as_str().unwrap_or("?")), &c["ratio"], &g, 0.02);
    }
    for b in &bad { println!("LỆCH  {b}") }
    println!("so tham chiếu: {checked} số đo, khớp {}, lệch {}", checked - bad.len(), bad.len());
    bad.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reference_result_passes_compare_with_itself_and_flags_known_failures() {
        let p = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../.planning/design/ui-ux/lab/primitive-probe.result.json");
        let Ok(text) = std::fs::read_to_string(p) else { return };
        let mut r: Value = serde_json::from_str(&text).unwrap();
        for f in r["no-preference"]["tabOrder"].as_array_mut().unwrap().iter_mut().filter(|f| !f.is_null()) {
            let max = f["ringLayers"].as_array().unwrap().iter().filter_map(|l| l["vsWhite"].as_f64()).fold(1.0, f64::max);
            f["indicatorMax"] = json!(max);
        }
        assert_eq!(compare(&r, &r), 0);
        let fails: Vec<_> = verdicts(&r).into_iter().filter(|v| !v.0).map(|v| v.1).collect();
        assert!(fails.contains(&"UX-OVL-07"), "tham chiếu đo tooltip 821ms > 300ms");
        assert!(fails.contains(&"UX-A11Y-08"), "ring Tailwind 50% alpha < 3:1");
    }
}
