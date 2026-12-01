use crate::common::{resolve_target_root, EXIT_FAIL, EXIT_INVALID_ARGS, EXIT_OK};
use regex::Regex;
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::thread;

fn html_tag_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"<[^>]+>").unwrap())
}

fn item_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?s)<item\b[^>]*>(.*?)</item>").unwrap())
}

struct FeedSpec {
    id: &'static str,
    label: &'static str,
    url: &'static str,
    fallback_url: Option<&'static str>,
    output_file: &'static str,
    max_items: usize,
    keywords: &'static [&'static str],
    header_markdown: &'static str,
    footer_header: &'static str,
    empty_note: &'static str,
}

const FEEDS: &[FeedSpec] = &[
    FeedSpec {
        id: "dotnet",
        label: ".NET & C# RSS",
        url: "https://devblogs.microsoft.com/dotnet/feed/",
        fallback_url: None,
        output_file: "csharp-whats-new.md",
        max_items: 15,
        keywords: &[
            "c#", "csharp", ".net", "dotnet", "ef core", "entity framework", "asp.net", "grpc",
            "performance", "linq", "roslyn", "source generator", "minimal api", "blazor",
            "docker", "container", "kubernetes", "memory", "span", "frozen", "collection",
            "pattern matching", "primary constructor", "record", "async", "cancellation",
        ],
        header_markdown: "# Microsoft .NET & C# Latest Updates\n<!-- last_synced: {DATE} -->\n<!-- source: devblogs.microsoft.com/dotnet/feed/ -->\n\n> **Tự động cập nhật**: {DATETIME}\n> **Nguồn**: [Microsoft .NET Blog](https://devblogs.microsoft.com/dotnet/)\n\n---\n\n## TL;DR\n1. **Primary Constructors (C# 12)**: Khai báo tham số constructor trên tên class/struct.\n2. **Collection Expressions `[...]` (C# 12)**: Cú pháp đồng nhất cho mảng, List, Span.\n3. **Extension Members (C# 14)**: Extension properties, operators - không chỉ methods.\n4. **`field` keyword (C# 14)**: Truy cập backing field trong auto-property accessors.\n5. **`?.=` Null-conditional assignment (C# 14)**: Gán giá trị chỉ khi object != null.\n6. **FrozenDictionary/FrozenSet (.NET 8+)**: Tra cứu immutable $O(1)$ read-only.\n\n---\n",
        footer_header: "## 📰 Bài Viết Mới Nhất (Filtered: C#/.NET)\n",
        empty_note: "*Không có bài viết C#/.NET mới hoặc không thể tải RSS feed.*\n",
    },
    FeedSpec {
        id: "efcore",
        label: "EF Core feed",
        url: "https://devblogs.microsoft.com/dotnet/category/ef-core/feed/",
        fallback_url: Some("https://devblogs.microsoft.com/dotnet/feed/"),
        output_file: "efcore-best-practices.md",
        max_items: 10,
        keywords: &[
            "ef core", "entity framework", "query", "performance", "interceptor", "migration",
            "compiled query",
        ],
        header_markdown: "# EF Core Best Practices & Performance Guide\n<!-- last_synced: {DATE} -->\n\n> **Tự động cập nhật**: {DATETIME}\n> **Nguồn**: [Microsoft EF Core Documentation](https://learn.microsoft.com/ef/core/)\n\n---\n\n## ⚡ Standard EF Core Rules for Cogain\n1. **AsNoTracking() cho Read-Only**: Tất cả truy vấn xem danh sách/chi tiết không sửa dữ liệu BẮT BUỘC dùng `AsNoTracking()`.\n2. **Avoid N+1 Queries**: Luôn dùng `.Include()` hoặc Projection (`.Select()`) hợp lý.\n3. **Soft Delete Filter**: Tự động lọc `DeletedDate == null` qua Query Filter hoặc `FilterSoftDeletedItems`.\n4. **PostgreSQL 23505 (Duplicate Key)**: Bắt lỗi trùng khóa qua `HandleDuplicateKeyAsync` của `BaseService`.\n\n---\n",
        footer_header: "## 📰 Bài Viết Mới Nhất về EF Core\n",
        empty_note: "*Tài liệu EF Core hiện tại đã đạt trạng thái mới nhất.*\n",
    },
    FeedSpec {
        id: "csharp",
        label: "C# Language feed",
        url: "https://devblogs.microsoft.com/dotnet/category/csharp/feed/",
        fallback_url: Some("https://devblogs.microsoft.com/dotnet/feed/"),
        output_file: "csharp-14-features.md",
        max_items: 10,
        keywords: &[
            "c# 12", "c# 13", "c# 14", "c#", "field", "primary constructor",
            "collection expression", "extension", "null-conditional", "pattern matching",
            "params collections",
        ],
        header_markdown: "# Modern C# Language Features (C# 12 -> 14)\n<!-- last_synced: {DATE} -->\n\n> **Tự động cập nhật**: {DATETIME}\n> **Nguồn**: [Microsoft Learn - What's new in C#](https://learn.microsoft.com/dotnet/csharp/whats-new/)\n\n---\n\n## 🚀 C# 12 Key Features\n- **Primary Constructors**: `public class Service(ILogger logger)` (Không dùng cho `BaseService` con).\n- **Collection Expressions**: `int[] arr = [1, 2, 3];` và spread operator `[..listA, ..listB]`.\n- **Ref Readonly Parameters**: Tối ưu hiệu năng truyền tham số struct lớn.\n\n## 🚀 C# 13 Key Features\n- **`params` Collections**: Hỗ trợ `params IEnumerable<T>` và `params ReadOnlySpan<T>`.\n- **New Lock Object**: `System.Threading.Lock` giúp khóa luồng nhanh và an toàn hơn.\n- **Field-backed properties preview**: Bắt đầu thử nghiệm từ khóa `field`.\n\n## 🚀 C# 14 Key Features (Preview)\n- **`field` Keyword**: Truy cập trực tiếp backing field trong property accessor.\n- **`?.=` Null-conditional Assignment**: Gán giá trị an toàn khi target không null.\n- **Extension Members**: Định nghĩa extension properties và operators.\n\n---\n",
        footer_header: "## 📰 Tin Tức & Bài Viết Mới về Ngôn Ngữ C#\n",
        empty_note: "*Tài liệu tính năng ngôn ngữ C# hiện tại đã ở trạng thái mới nhất.*\n",
    },
    FeedSpec {
        id: "aspnet",
        label: "ASP.NET Core feed",
        url: "https://devblogs.microsoft.com/dotnet/category/asp-net/feed/",
        fallback_url: Some("https://devblogs.microsoft.com/dotnet/feed/"),
        output_file: "aspnet-core-patterns.md",
        max_items: 10,
        keywords: &[
            "asp.net", "api", "minimal api", "controller", "middleware", "authentication",
            "rate limiting", "openapi", "swagger",
        ],
        header_markdown: "# ASP.NET Core API Design & Architecture Patterns\n<!-- last_synced: {DATE} -->\n\n> **Tự động cập nhật**: {DATETIME}\n> **Nguồn**: [Microsoft ASP.NET Core Docs](https://learn.microsoft.com/aspnet/core/)\n\n---\n\n## 📌 Cogain BaseController Rules\n- **Route Convention**: `api/v{version:apiVersion}/[controller]`\n- **Authorization**: Yêu cầu thuộc tính `[Authorize]` hoặc `[HasPermission]` trên Controller.\n- **Standard Response**: Dùng `Result<T>` / `PagedResult<T>` chuẩn hóa kết quả và mã lỗi.\n- **Built-in CRUD**: Tận dụng endpoint CRUD từ `BaseController<>`. Chỉ bổ sung endpoint custom.\n\n---\n",
        footer_header: "## 📰 Bài Viết Mới Nhất về ASP.NET Core\n",
        empty_note: "*Tài liệu ASP.NET Core hiện tại đã ở trạng thái mới nhất.*\n",
    },
    FeedSpec {
        id: "azure",
        label: "Cloud Architecture feed",
        url: "https://devblogs.microsoft.com/dotnet/category/cloud/feed/",
        fallback_url: Some("https://devblogs.microsoft.com/dotnet/feed/"),
        output_file: "azure-well-architected.md",
        max_items: 10,
        keywords: &[
            "azure", "cloud", "architecture", "security", "reliability", "cost", "resilience",
            "containers", "aspire",
        ],
        header_markdown: "# Azure Well-Architected Framework for .NET Microservices\n<!-- last_synced: {DATE} -->\n\n> **Tự động cập nhật**: {DATETIME}\n> **Nguồn**: [Microsoft Azure Architecture Center](https://learn.microsoft.com/azure/architecture/)\n\n---\n\n## 🛡️ Core Pillars for Cogain Architecture\n1. **Reliability**: Tích hợp Polly Circuit Breaker, Retry Policy cho gRPC & DB calls.\n2. **Security**: Không lưu secrets trong code; sử dụng Environment Variables / Vault.\n3. **Performance Efficiency**: Tận dụng Redis Caching, Async/Await non-blocking I/O.\n4. **Operational Excellence**: Cấu hình Telemetry & Health Check Endpoints.\n\n---\n",
        footer_header: "## 📰 Bài Viết Mới Nhất về Cloud & .NET Architecture\n",
        empty_note: "*Tài liệu Cloud Architecture hiện tại đã ở trạng thái mới nhất.*\n",
    },
];

struct FeedItem {
    title: String,
    link: String,
    pub_date: String,
    description: String,
}

fn print_help() {
    println!(
        "Fetch C#/.NET official feed proposals into .agent/scratch/csharp-standards-proposals/ (parallel curl).

Cách dùng:
  bash .agent/scripts/cogain-fast.sh csharp-docs-sync [--only dotnet|efcore|csharp|aspnet|azure] [--out-dir <dir>] [-h|--help]"
    );
}

fn fetch_url(url: &str) -> Option<String> {
    let out = Command::new("curl")
        .args([
            "-fsSL",
            "--max-time",
            "10",
            "-A",
            "Antigravity-CSharp-DocSync/2.0",
            url,
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn decode_xml_entities(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&#39;", "'")
        .replace("&#8217;", "'")
        .replace("&#8220;", "\"")
        .replace("&#8221;", "\"")
        .replace("&nbsp;", " ")
}

fn extract_tag(block: &str, tag: &str) -> String {
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let Some(start) = block.find(&open) else {
        return String::new();
    };
    let rest = &block[start + open.len()..];
    let Some(gt) = rest.find('>') else {
        return String::new();
    };
    let after_open = &rest[gt + 1..];
    let Some(end) = after_open.find(&close) else {
        return String::new();
    };
    let inner = after_open[..end].trim();
    let stripped_cdata = inner
        .strip_prefix("<![CDATA[")
        .and_then(|x| x.strip_suffix("]]>"))
        .unwrap_or(inner);
    decode_xml_entities(stripped_cdata).trim().to_string()
}

fn parse_feed(xml: &str, keywords: &[&str]) -> Vec<FeedItem> {
    let mut items = Vec::new();
    for caps in item_re().captures_iter(xml) {
        let block = &caps[1];
        let title = extract_tag(block, "title");
        let link = extract_tag(block, "link");
        let pub_date = extract_tag(block, "pubDate");
        let raw_desc = extract_tag(block, "description");
        let clean = html_tag_re().replace_all(&raw_desc, "");
        let clean_chars: Vec<char> = clean.trim().chars().collect();
        let desc = if clean_chars.len() > 200 {
            format!("{}...", clean_chars[..200].iter().collect::<String>())
        } else {
            clean.trim().to_string()
        };
        let hay = format!("{} {}", title, desc).to_ascii_lowercase();
        if keywords.iter().any(|kw| hay.contains(kw)) {
            items.push(FeedItem {
                title,
                link,
                pub_date,
                description: desc,
            });
        }
    }
    items
}

fn local_now_pair() -> (String, String) {
    if let Ok(out) = Command::new("date")
        .arg("+%Y-%m-%d %H:%M:%S")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    {
        if out.status.success() {
            let dt = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if dt.len() >= 10 {
                return (dt[..10].to_string(), dt);
            }
        }
    }
    ("2026-01-01".to_string(), "2026-01-01 00:00:00".to_string())
}

pub fn run(args: &[String]) -> i32 {
    if args.iter().any(|a| a == "--help" || a == "-h") {
        print_help();
        return EXIT_OK;
    }

    let mut only: Option<String> = None;
    let mut out_dir_arg: Option<String> = None;
    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--only" if i + 1 < args.len() => {
                i += 1;
                only = Some(args[i].clone());
            }
            "--out-dir" if i + 1 < args.len() => {
                i += 1;
                out_dir_arg = Some(args[i].clone());
            }
            other => {
                eprintln!("✖ Tham số không hợp lệ: {other}");
                return EXIT_INVALID_ARGS;
            }
        }
        i += 1;
    }

    let selected: Vec<&FeedSpec> = match only {
        Some(ref id) => {
            let list: Vec<&FeedSpec> = FEEDS.iter().filter(|f| f.id == id.as_str()).collect();
            if list.is_empty() {
                eprintln!("✖ --only không hợp lệ '{id}'. Hợp lệ: dotnet, efcore, csharp, aspnet, azure");
                return EXIT_INVALID_ARGS;
            }
            list
        }
        None => FEEDS.iter().collect(),
    };

    let out_dir = match out_dir_arg {
        Some(p) => PathBuf::from(p),
        None => match resolve_target_root(None) {
            Ok(root) => root
                .join(".agent")
                .join("scratch")
                .join("csharp-standards-proposals"),
            Err((e, code)) => {
                eprintln!("✖ {e}");
                return code;
            }
        },
    };
    if let Err(e) = fs::create_dir_all(&out_dir) {
        eprintln!("✖ Không tạo được thư mục {}: {e}", out_dir.display());
        return EXIT_FAIL;
    }

    let (date_str, datetime_str) = local_now_pair();
    println!("==================================================");
    println!("  .NET Knowledge Proposal Sync - {datetime_str}");
    println!("==================================================");

    let results: Vec<(&str, Result<PathBuf, String>)> = thread::scope(|s| {
        let handles: Vec<_> = selected
            .iter()
            .map(|spec| {
                let out_dir_ref = &out_dir;
                let date_ref = &date_str;
                let datetime_ref = &datetime_str;
                s.spawn(move || {
                    let xml = fetch_url(spec.url)
                        .or_else(|| spec.fallback_url.and_then(fetch_url));
                    let Some(xml_text) = xml else {
                        return (
                            spec.id,
                            Err(format!("[ERROR] {} offline or fetch failed", spec.label)),
                        );
                    };
                    let items = parse_feed(&xml_text, spec.keywords);
                    let mut md = spec
                        .header_markdown
                        .replace("{DATE}", date_ref)
                        .replace("{DATETIME}", datetime_ref);
                    md.push('\n');
                    md.push_str(spec.footer_header);
                    if items.is_empty() {
                        md.push_str(spec.empty_note);
                    } else {
                        for (idx, item) in items.iter().take(spec.max_items).enumerate() {
                            md.push_str(&format!("### {}. [{}]({})\n", idx + 1, item.title, item.link));
                            md.push_str(&format!("- **Ngày**: {}\n", item.pub_date));
                            md.push_str(&format!("- **Tóm tắt**: {}\n\n", item.description));
                        }
                    }
                    let target_path = out_dir_ref.join(spec.output_file);
                    match fs::write(&target_path, md) {
                        Ok(_) => (spec.id, Ok(target_path)),
                        Err(e) => (spec.id, Err(format!("write failed: {e}"))),
                    }
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });

    let mut ok_count = 0usize;
    let mut fail_count = 0usize;
    for (id, res) in results {
        match res {
            Ok(p) => {
                ok_count += 1;
                println!("  [OK]   {id} -> {}", p.display());
            }
            Err(err) => {
                fail_count += 1;
                eprintln!("  [FAIL] {id}: {err}");
            }
        }
    }
    println!("==================================================");
    println!("  Results: {ok_count} OK | {fail_count} FAILED");
    println!("==================================================");

    if fail_count > 0 {
        EXIT_FAIL
    } else {
        EXIT_OK
    }
}
