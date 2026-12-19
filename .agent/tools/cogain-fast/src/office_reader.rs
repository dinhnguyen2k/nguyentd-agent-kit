use crate::common::{EXIT_FAIL, EXIT_INVALID_ARGS, EXIT_OK};
use regex::Regex;
use serde_json::json;
use std::collections::HashMap;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::OnceLock;

fn print_help() {
    println!(
        "cogain-fast run office - Đọc nhanh tệp Office (.xlsx / .docx) bằng Rust (thay thế python3 -c ad-hoc)

Cách dùng:
  cogain-fast run office <file.xlsx|file.docx> [options]

Tùy chọn:
  --sheets              Chỉ liệt kê danh sách sheet (dành cho .xlsx)
  --sheet <tên|số|all>  Chọn sheet theo tên, số thứ tự 1-based hoặc 'all' (mặc định: sheet 1)
  --headings            Chỉ in các tiêu đề Heading (dành cho .docx, tạo mục lục nhanh)
  --offset <n>          Bỏ qua N dòng/đoạn đầu (mặc định: 0)
  --limit <n>           Giới hạn số dòng/đoạn hiển thị (mặc định: 100 với .xlsx, 200 với .docx)
  --json                Xuất kết quả dạng JSON"
    );
}

fn unzip_entry(file_path: &Path, entry: &str) -> Result<Option<String>, String> {
    let out = Command::new("unzip")
        .arg("-p")
        .arg(file_path)
        .arg(entry)
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("Không thể chạy `unzip`: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        if stderr.contains("filename not matched") || out.status.code() == Some(11) {
            return Ok(None);
        }
        return Err(format!("unzip lỗi khi đọc `{entry}`: {}", stderr.trim()));
    }
    Ok(Some(String::from_utf8_lossy(&out.stdout).into_owned()))
}

fn unescape_xml(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'&' {
            if let Some(semi_rel) = s[i..].find(';') {
                let entity = &s[i + 1..i + semi_rel];
                let decoded = match entity {
                    "amp" => Some("&".to_string()),
                    "lt" => Some("<".to_string()),
                    "gt" => Some(">".to_string()),
                    "quot" => Some("\"".to_string()),
                    "apos" => Some("'".to_string()),
                    e if e.starts_with("#x") || e.starts_with("#X") => {
                        u32::from_str_radix(&e[2..], 16)
                            .ok()
                            .and_then(char::from_u32)
                            .map(|c| c.to_string())
                    }
                    e if e.starts_with('#') => e[1..]
                        .parse::<u32>()
                        .ok()
                        .and_then(char::from_u32)
                        .map(|c| c.to_string()),
                    _ => None,
                };
                if let Some(rep) = decoded {
                    out.push_str(&rep);
                    i += semi_rel + 1;
                    continue;
                }
            }
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn extract_attr(attrs: &str, name: &str) -> Option<String> {
    let double_pat = format!(r#"(?:^|\s){name}="([^"]*)""#);
    if let Ok(re) = Regex::new(&double_pat) {
        if let Some(cap) = re.captures(attrs) {
            return Some(unescape_xml(&cap[1]));
        }
    }
    let single_pat = format!(r#"(?:^|\s){name}='([^']*)'"#);
    if let Ok(re) = Regex::new(&single_pat) {
        if let Some(cap) = re.captures(attrs) {
            return Some(unescape_xml(&cap[1]));
        }
    }
    None
}

fn col_letters_to_index(cell_ref: &str) -> Option<usize> {
    let mut idx: usize = 0;
    let mut found = false;
    for b in cell_ref.bytes() {
        if b.is_ascii_alphabetic() {
            found = true;
            let v = (b.to_ascii_uppercase() - b'A') as usize + 1;
            idx = idx.checked_mul(26)?.checked_add(v)?;
        } else {
            break;
        }
    }
    if found && idx > 0 {
        Some(idx - 1)
    } else {
        None
    }
}

pub(crate) fn parse_shared_strings(xml: &str) -> Vec<String> {
    static SI_RE: OnceLock<Regex> = OnceLock::new();
    static T_RE: OnceLock<Regex> = OnceLock::new();
    let si_re = SI_RE.get_or_init(|| Regex::new(r"(?s)<si\b[^>]*>(.*?)</si>").unwrap());
    let t_re = T_RE.get_or_init(|| Regex::new(r"(?s)<t\b[^>]*>(.*?)</t>").unwrap());
    let mut out = Vec::new();
    for cap in si_re.captures_iter(xml) {
        let body = &cap[1];
        let mut combined = String::new();
        for tcap in t_re.captures_iter(body) {
            combined.push_str(&unescape_xml(&tcap[1]));
        }
        out.push(combined);
    }
    out
}

pub(crate) fn parse_workbook_sheets(
    workbook_xml: &str,
    rels_xml: Option<&str>,
) -> Vec<(String, String)> {
    static REL_RE: OnceLock<Regex> = OnceLock::new();
    static SHEET_RE: OnceLock<Regex> = OnceLock::new();
    let rel_re = REL_RE.get_or_init(|| Regex::new(r"<Relationship\b([^>]*)/?>").unwrap());
    let sheet_re = SHEET_RE.get_or_init(|| Regex::new(r"<sheet\b([^>]*)/?>").unwrap());

    let mut rid_map: HashMap<String, String> = HashMap::new();
    if let Some(rxml) = rels_xml {
        for cap in rel_re.captures_iter(rxml) {
            let attrs = &cap[1];
            if let (Some(id), Some(target)) =
                (extract_attr(attrs, "Id"), extract_attr(attrs, "Target"))
            {
                let norm = target.trim_start_matches('/');
                let full = if norm.starts_with("xl/") {
                    norm.to_string()
                } else {
                    format!("xl/{norm}")
                };
                rid_map.insert(id, full);
            }
        }
    }

    let mut sheets = Vec::new();
    for (idx, cap) in sheet_re.captures_iter(workbook_xml).enumerate() {
        let attrs = &cap[1];
        let name = extract_attr(attrs, "name").unwrap_or_else(|| format!("Sheet{}", idx + 1));
        let rid = extract_attr(attrs, "r:id").or_else(|| extract_attr(attrs, "id"));
        let target = rid
            .and_then(|id| rid_map.get(&id).cloned())
            .unwrap_or_else(|| format!("xl/worksheets/sheet{}.xml", idx + 1));
        sheets.push((name, target));
    }
    if sheets.is_empty() {
        sheets.push(("Sheet1".to_string(), "xl/worksheets/sheet1.xml".to_string()));
    }
    sheets
}

pub(crate) fn parse_sheet_rows(xml: &str, shared: &[String]) -> Vec<Vec<String>> {
    static ROW_RE: OnceLock<Regex> = OnceLock::new();
    static CELL_RE: OnceLock<Regex> = OnceLock::new();
    static V_RE: OnceLock<Regex> = OnceLock::new();
    static T_RE: OnceLock<Regex> = OnceLock::new();
    let row_re = ROW_RE.get_or_init(|| Regex::new(r"(?s)<row\b[^>]*>(.*?)</row>").unwrap());
    let cell_re =
        CELL_RE.get_or_init(|| Regex::new(r"(?s)<c\b([^>]*?)(?:/>|>(.*?)</c>)").unwrap());
    let v_re = V_RE.get_or_init(|| Regex::new(r"(?s)<v\b[^>]*>(.*?)</v>").unwrap());
    let t_re = T_RE.get_or_init(|| Regex::new(r"(?s)<t\b[^>]*>(.*?)</t>").unwrap());

    let mut rows = Vec::new();
    for rcap in row_re.captures_iter(xml) {
        let body = &rcap[1];
        let mut cells: Vec<String> = Vec::new();
        for ccap in cell_re.captures_iter(body) {
            let attrs = &ccap[1];
            let inner = ccap.get(2).map(|m| m.as_str()).unwrap_or("");
            let cell_ref = extract_attr(attrs, "r").unwrap_or_default();
            let cell_type = extract_attr(attrs, "t").unwrap_or_default();
            let val = if cell_type == "inlineStr" {
                let mut s = String::new();
                for tcap in t_re.captures_iter(inner) {
                    s.push_str(&unescape_xml(&tcap[1]));
                }
                s
            } else if let Some(vcap) = v_re.captures(inner) {
                let raw = unescape_xml(&vcap[1]);
                if cell_type == "s" {
                    raw.trim()
                        .parse::<usize>()
                        .ok()
                        .and_then(|i| shared.get(i).cloned())
                        .unwrap_or(raw)
                } else if cell_type == "b" {
                    if raw.trim() == "1" {
                        "TRUE".to_string()
                    } else {
                        "FALSE".to_string()
                    }
                } else {
                    raw
                }
            } else {
                String::new()
            };

            if let Some(col_idx) = col_letters_to_index(&cell_ref) {
                if col_idx < 512 {
                    while cells.len() <= col_idx {
                        cells.push(String::new());
                    }
                    cells[col_idx] = val.replace(['\r', '\n'], " ").trim().to_string();
                }
            } else {
                cells.push(val.replace(['\r', '\n'], " ").trim().to_string());
            }
        }
        while cells.last().is_some_and(|c| c.is_empty()) {
            cells.pop();
        }
        if !cells.is_empty() {
            rows.push(cells);
        }
    }
    rows
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DocxLine {
    pub level: Option<u8>,
    pub text: String,
}

pub(crate) fn parse_docx_lines(xml: &str) -> Vec<DocxLine> {
    static BLOCK_RE: OnceLock<Regex> = OnceLock::new();
    static P_RE: OnceLock<Regex> = OnceLock::new();
    static STYLE_RE: OnceLock<Regex> = OnceLock::new();
    static T_RE: OnceLock<Regex> = OnceLock::new();
    static TR_RE: OnceLock<Regex> = OnceLock::new();
    static TC_RE: OnceLock<Regex> = OnceLock::new();

    let block_re = BLOCK_RE
        .get_or_init(|| Regex::new(r"(?s)(<w:tbl\b[^>]*>.*?</w:tbl>|<w:p\b[^>]*>.*?</w:p>)").unwrap());
    let p_re = P_RE.get_or_init(|| Regex::new(r"(?s)<w:p\b[^>]*>(.*?)</w:p>").unwrap());
    let style_re =
        STYLE_RE.get_or_init(|| Regex::new(r#"<w:pStyle\b[^>]*\bw:val="([^"]+)""#).unwrap());
    let t_re = T_RE.get_or_init(|| Regex::new(r"(?s)<w:t\b[^>]*>(.*?)</w:t>").unwrap());
    let tr_re = TR_RE.get_or_init(|| Regex::new(r"(?s)<w:tr\b[^>]*>(.*?)</w:tr>").unwrap());
    let tc_re = TC_RE.get_or_init(|| Regex::new(r"(?s)<w:tc\b[^>]*>(.*?)</w:tc>").unwrap());

    let extract_text = |chunk: &str| -> String {
        let mut s = String::new();
        for tcap in t_re.captures_iter(chunk) {
            s.push_str(&unescape_xml(&tcap[1]));
        }
        s.split_whitespace().collect::<Vec<_>>().join(" ")
    };

    let mut out = Vec::new();
    for cap in block_re.captures_iter(xml) {
        let block = &cap[1];
        if block.starts_with("<w:tbl") {
            for rcap in tr_re.captures_iter(block) {
                let mut cols = Vec::new();
                for ccap in tc_re.captures_iter(&rcap[1]) {
                    let mut cell_parts = Vec::new();
                    for pcap in p_re.captures_iter(&ccap[1]) {
                        let txt = extract_text(&pcap[1]);
                        if !txt.is_empty() {
                            cell_parts.push(txt);
                        }
                    }
                    cols.push(cell_parts.join(" "));
                }
                if cols.iter().any(|c| !c.is_empty()) {
                    out.push(DocxLine {
                        level: None,
                        text: format!("| {} |", cols.join(" | ")),
                    });
                }
            }
        } else {
            let text = extract_text(block);
            if text.is_empty() {
                continue;
            }
            let level = style_re.captures(block).and_then(|sc| {
                let st = sc[1].to_ascii_lowercase();
                if let Some(rest) = st.strip_prefix("heading") {
                    rest.trim().parse::<u8>().ok().filter(|&n| (1..=6).contains(&n))
                } else if st == "title" {
                    Some(1)
                } else {
                    None
                }
            });
            out.push(DocxLine { level, text });
        }
    }
    out
}

fn run_xlsx(
    path: &Path,
    sheets_only: bool,
    sheet_sel: Option<&str>,
    offset: usize,
    limit: usize,
    as_json: bool,
) -> i32 {
    let workbook_xml = match unzip_entry(path, "xl/workbook.xml") {
        Ok(Some(x)) => x,
        Ok(None) => {
            eprintln!("✖ Không tìm thấy `xl/workbook.xml` trong {}.", path.display());
            return EXIT_FAIL;
        }
        Err(e) => {
            eprintln!("✖ {e}");
            return EXIT_FAIL;
        }
    };
    let rels_xml = unzip_entry(path, "xl/_rels/workbook.xml.rels").ok().flatten();
    let sheets = parse_workbook_sheets(&workbook_xml, rels_xml.as_deref());

    if sheets_only {
        if as_json {
            let list: Vec<_> = sheets
                .iter()
                .enumerate()
                .map(|(i, (name, target))| json!({ "index": i + 1, "name": name, "target": target }))
                .collect();
            println!("{}", json!({ "file": path.display().to_string(), "sheets": list }));
        } else {
            println!("File: {} ({} sheet)", path.display(), sheets.len());
            for (i, (name, _)) in sheets.iter().enumerate() {
                println!("  {}. {}", i + 1, name);
            }
        }
        return EXIT_OK;
    }

    let shared = unzip_entry(path, "xl/sharedStrings.xml")
        .ok()
        .flatten()
        .map(|s| parse_shared_strings(&s))
        .unwrap_or_default();

    let selected: Vec<(usize, &(String, String))> = match sheet_sel {
        Some(sel) if sel.eq_ignore_ascii_case("all") => sheets.iter().enumerate().collect(),
        Some(sel) => {
            if let Ok(num) = sel.parse::<usize>() {
                if num >= 1 && num <= sheets.len() {
                    vec![(num - 1, &sheets[num - 1])]
                } else {
                    eprintln!("✖ Sheet số {num} vượt phạm vi 1..={}.", sheets.len());
                    return EXIT_INVALID_ARGS;
                }
            } else {
                let lower = sel.to_ascii_lowercase();
                let found: Vec<_> = sheets
                    .iter()
                    .enumerate()
                    .filter(|(_, (name, _))| name.to_ascii_lowercase() == lower)
                    .collect();
                if found.is_empty() {
                    let avail: Vec<&str> = sheets.iter().map(|(n, _)| n.as_str()).collect();
                    eprintln!(
                        "✖ Không tìm thấy sheet '{sel}'. Các sheet hiện có: {}",
                        avail.join(", ")
                    );
                    return EXIT_INVALID_ARGS;
                }
                found
            }
        }
        None => vec![(0, &sheets[0])],
    };

    let mut json_sheets = Vec::new();
    if !as_json {
        let names: Vec<String> = sheets
            .iter()
            .enumerate()
            .map(|(i, (n, _))| format!("{}:{}", i + 1, n))
            .collect();
        println!("File: {} | Sheets: [{}]", path.display(), names.join(", "));
    }

    for (idx, (name, target)) in selected {
        let sheet_xml = match unzip_entry(path, target) {
            Ok(Some(x)) => x,
            Ok(None) => {
                eprintln!("✖ Không tìm thấy `{target}` cho sheet '{name}'.");
                return EXIT_FAIL;
            }
            Err(e) => {
                eprintln!("✖ {e}");
                return EXIT_FAIL;
            }
        };
        let rows = parse_sheet_rows(&sheet_xml, &shared);
        let total = rows.len();
        let slice: Vec<&Vec<String>> = rows.iter().skip(offset).take(limit).collect();
        if as_json {
            json_sheets.push(json!({
                "index": idx + 1,
                "name": name,
                "totalRows": total,
                "offset": offset,
                "returnedRows": slice.len(),
                "rows": slice,
            }));
        } else {
            println!(
                "\n--- Sheet {}: {} (hiển thị {}/{} dòng, offset={}) ---",
                idx + 1,
                name,
                slice.len(),
                total,
                offset
            );
            for (r_i, row) in slice.iter().enumerate() {
                println!("{:>4}\t{}", offset + r_i + 1, row.join("\t"));
            }
            if offset + slice.len() < total {
                println!(
                    "... (còn {} dòng; dùng `--offset {} --limit {}` để đọc tiếp)",
                    total - offset - slice.len(),
                    offset + slice.len(),
                    limit
                );
            }
        }
    }

    if as_json {
        println!(
            "{}",
            json!({
                "file": path.display().to_string(),
                "totalSheets": sheets.len(),
                "sheets": json_sheets,
            })
        );
    }
    EXIT_OK
}

fn run_docx(
    path: &Path,
    headings_only: bool,
    offset: usize,
    limit: usize,
    as_json: bool,
) -> i32 {
    let doc_xml = match unzip_entry(path, "word/document.xml") {
        Ok(Some(x)) => x,
        Ok(None) => {
            eprintln!("✖ Không tìm thấy `word/document.xml` trong {}.", path.display());
            return EXIT_FAIL;
        }
        Err(e) => {
            eprintln!("✖ {e}");
            return EXIT_FAIL;
        }
    };
    let mut lines = parse_docx_lines(&doc_xml);
    if headings_only {
        lines.retain(|l| l.level.is_some());
    }
    let total = lines.len();
    let slice: Vec<&DocxLine> = lines.iter().skip(offset).take(limit).collect();

    if as_json {
        let items: Vec<_> = slice
            .iter()
            .enumerate()
            .map(|(i, l)| json!({ "index": offset + i + 1, "headingLevel": l.level, "text": l.text }))
            .collect();
        println!(
            "{}",
            json!({
                "file": path.display().to_string(),
                "totalBlocks": total,
                "offset": offset,
                "returnedBlocks": slice.len(),
                "blocks": items,
            })
        );
    } else {
        println!(
            "File: {} (hiển thị {}/{} đoạn{}, offset={})",
            path.display(),
            slice.len(),
            total,
            if headings_only { ", chỉ Heading" } else { "" },
            offset
        );
        for (i, line) in slice.iter().enumerate() {
            if let Some(lvl) = line.level {
                let hashes = "#".repeat(lvl as usize);
                println!("{:>4}  {} {}", offset + i + 1, hashes, line.text);
            } else {
                println!("{:>4}  {}", offset + i + 1, line.text);
            }
        }
        if offset + slice.len() < total {
            println!(
                "... (còn {} đoạn; dùng `--offset {} --limit {}` để đọc tiếp)",
                total - offset - slice.len(),
                offset + slice.len(),
                limit
            );
        }
    }
    EXIT_OK
}

pub fn run(args: &[String]) -> i32 {
    if args.is_empty() || args.iter().any(|a| a == "-h" || a == "--help") {
        print_help();
        return EXIT_OK;
    }
    let mut file_arg: Option<String> = None;
    let mut sheets_only = false;
    let mut sheet_sel: Option<String> = None;
    let mut headings_only = false;
    let mut offset: usize = 0;
    let mut limit_opt: Option<usize> = None;
    let mut as_json = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--sheets" => sheets_only = true,
            "--headings" => headings_only = true,
            "--json" => as_json = true,
            "--sheet" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("✖ Thiếu giá trị cho `--sheet`.");
                    return EXIT_INVALID_ARGS;
                }
                sheet_sel = Some(args[i].clone());
            }
            "--offset" => {
                i += 1;
                match args.get(i).and_then(|v| v.parse::<usize>().ok()) {
                    Some(v) => offset = v,
                    None => {
                        eprintln!("✖ `--offset` phải là số nguyên không âm.");
                        return EXIT_INVALID_ARGS;
                    }
                }
            }
            "--limit" => {
                i += 1;
                match args.get(i).and_then(|v| v.parse::<usize>().ok()) {
                    Some(v) => limit_opt = Some(v),
                    None => {
                        eprintln!("✖ `--limit` phải là số nguyên không âm.");
                        return EXIT_INVALID_ARGS;
                    }
                }
            }
            other if other.starts_with('-') => {
                eprintln!("✖ Tham số không hợp lệ: `{other}`. Dùng `--help` để xem hướng dẫn.");
                return EXIT_INVALID_ARGS;
            }
            other => {
                if file_arg.is_none() {
                    file_arg = Some(other.to_string());
                } else {
                    eprintln!("✖ Chỉ hỗ trợ 1 tệp mỗi lượt gọi (thừa `{other}`).");
                    return EXIT_INVALID_ARGS;
                }
            }
        }
        i += 1;
    }

    let Some(file_str) = file_arg else {
        eprintln!("✖ Thiếu đường dẫn tệp .xlsx hoặc .docx.");
        return EXIT_INVALID_ARGS;
    };
    let path = Path::new(&file_str);
    if !path.is_file() {
        eprintln!("✖ Không tìm thấy tệp: {}", path.display());
        return EXIT_FAIL;
    }

    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    match ext.as_str() {
        "xlsx" | "xlsm" => run_xlsx(
            path,
            sheets_only,
            sheet_sel.as_deref(),
            offset,
            limit_opt.unwrap_or(100),
            as_json,
        ),
        "docx" => run_docx(
            path,
            headings_only,
            offset,
            limit_opt.unwrap_or(200),
            as_json,
        ),
        "xls" | "doc" => {
            eprintln!(
                "✖ Định dạng nhị phân cũ `.{ext}` chưa được hỗ trợ trực tiếp; hãy chuyển sang `.xlsx`/`.docx` (ví dụ `soffice --headless --convert-to xlsx`)."
            );
            EXIT_INVALID_ARGS
        }
        _ => {
            eprintln!("✖ Chỉ hỗ trợ `.xlsx`, `.xlsm`, `.docx` (nhận `.{ext}`).");
            EXIT_INVALID_ARGS
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_shared_strings_and_xml_entities() {
        let xml = r#"<sst><si><t>Mã &amp; Tên</t></si><si><r><t>Phòng </t></r><r><t>&lt;HR&gt;</t></r></si></sst>"#;
        assert_eq!(parse_shared_strings(xml), vec!["Mã & Tên", "Phòng <HR>"]);
    }

    #[test]
    fn parses_xlsx_rows_with_sparse_columns_and_types() {
        let shared = vec!["NV001".to_string(), "Nguyễn A".to_string()];
        let xml = r#"<worksheet><sheetData>
            <row r="1">
                <c r="A1" t="s"><v>0</v></c>
                <c r="C1" t="s"><v>1</v></c>
                <c r="D1"><v>1.25</v></c>
                <c r="E1" t="inlineStr"><is><t>Ghi chú</t></is></c>
                <c r="F1" t="b"><v>1</v></c>
            </row>
        </sheetData></worksheet>"#;
        let rows = parse_sheet_rows(xml, &shared);
        assert_eq!(
            rows,
            vec![vec!["NV001", "", "Nguyễn A", "1.25", "Ghi chú", "TRUE"]]
        );
    }

    #[test]
    fn parses_workbook_sheet_targets_from_rels() {
        let wb = r#"<workbook><sheets><sheet name="Hệ số" sheetId="1" r:id="rId2"/></sheets></workbook>"#;
        let rels = r#"<Relationships><Relationship Id="rId2" Target="worksheets/sheet3.xml"/></Relationships>"#;
        assert_eq!(
            parse_workbook_sheets(wb, Some(rels)),
            vec![("Hệ số".to_string(), "xl/worksheets/sheet3.xml".to_string())]
        );
    }

    #[test]
    fn parses_docx_headings_paragraphs_and_tables() {
        let xml = r#"<w:document><w:body>
            <w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>1. Tổng quan</w:t></w:r></w:p>
            <w:p><w:r><w:t>Nội dung &amp; quy trình</w:t></w:r></w:p>
            <w:tbl><w:tr><w:tc><w:p><w:r><w:t>Cột A</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>Cột B</w:t></w:r></w:p></w:tc></w:tr></w:tbl>
        </w:body></w:document>"#;
        let lines = parse_docx_lines(xml);
        assert_eq!(
            lines,
            vec![
                DocxLine { level: Some(1), text: "1. Tổng quan".to_string() },
                DocxLine { level: None, text: "Nội dung & quy trình".to_string() },
                DocxLine { level: None, text: "| Cột A | Cột B |".to_string() },
            ]
        );
    }
}
