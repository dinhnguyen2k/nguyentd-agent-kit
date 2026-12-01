use crate::common::{resolve_target_root, EXIT_FAIL, EXIT_OK};
use crate::ui_audit::{
    audit_tsx_ux_with_options, calculate_viewport_budget_pub, catalog_ui_primitives_pub,
    inspect_app_palette_pub, validate_ux_blueprint_pub,
};
use serde_json::{json, Value};
use std::fs;
use std::io::{self, BufRead, Write};
use std::path::Path;

fn tool_definitions() -> Value {
    json!([
        {
            "name": "inspect_app_palette",
            "description": "Đọc design token thực tế từ globals.css của frontend apps để phát hiện màu/biến và anomalies.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "app": { "type": "string", "description": "Tên app frontend (hrm, warehouse, portal, crm, core...) hoặc để trống cho tất cả." }
                }
            }
        },
        {
            "name": "catalog_ui_primitives",
            "description": "Liệt kê các shared UI primitives / tables / dialogs / layouts trong frontend/shared để tránh tạo lại component trùng.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "category": { "type": "string", "description": "Bộ lọc nhóm: all | layout | table | form | dialog | ui" }
                }
            }
        },
        {
            "name": "calculate_viewport_budget",
            "description": "Tính ngân sách chiều rộng/chiều cao viewport (bao gồm sidebar cha, sidebar con, zoom) để ngăn tràn ngang hoặc nghẹt bảng.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "layout": { "type": "string" },
                    "viewportWidth": { "type": "number" },
                    "viewportHeight": { "type": "number" },
                    "zoomPercent": { "type": "number" },
                    "parentSidebarExpanded": { "type": "boolean" },
                    "childSidebarOpen": { "type": "boolean" },
                    "hasApprovalTree": { "type": "boolean" }
                }
            }
        },
        {
            "name": "audit_tsx_ux",
            "description": "Quét tĩnh AST UI-UX trên các tệp .tsx/.jsx bằng oxc_parser.",
            "inputSchema": {
                "type": "object",
                "required": ["paths"],
                "properties": {
                    "paths": { "type": "array", "items": { "type": "string" } },
                    "confirmedOnly": { "type": "boolean" },
                    "maxFindings": { "type": "number" }
                }
            }
        },
        {
            "name": "validate_ux_blueprint",
            "description": "Thẩm định thiết kế/blueprint UX so với app palette, shared primitives và viewport budget.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "blueprint": { "type": "object" }
                }
            }
        }
    ])
}

fn install_schemas(schema_dir: &Path) -> Result<(), String> {
    fs::create_dir_all(schema_dir).map_err(|e| e.to_string())?;
    let defs = tool_definitions();
    for item in defs.as_array().into_iter().flatten() {
        let Some(name) = item.get("name").and_then(|v| v.as_str()) else {
            continue;
        };
        let p = schema_dir.join(format!("{name}.json"));
        fs::write(&p, format!("{}\n", serde_json::to_string_pretty(item).unwrap()))
            .map_err(|e| e.to_string())?;
    }
    let instructions = "# ui-ux MCP Server (Cogain Rust Native)\n\nDùng các tool `inspect_app_palette`, `catalog_ui_primitives`, `calculate_viewport_budget`, `audit_tsx_ux`, `validate_ux_blueprint` để kiểm tra UI/UX trực tiếp trên token & shared primitives của repo.\n";
    fs::write(schema_dir.join("instructions.md"), instructions).map_err(|e| e.to_string())?;
    Ok(())
}

fn handle_tool_call(root: &Path, name: &str, args: &Value) -> Result<Value, String> {
    let out = match name {
        "inspect_app_palette" => {
            let app = args.get("app").and_then(|v| v.as_str());
            inspect_app_palette_pub(app, root)
        }
        "catalog_ui_primitives" => {
            let cat = args.get("category").and_then(|v| v.as_str()).unwrap_or("all");
            catalog_ui_primitives_pub(cat, root)
        }
        "calculate_viewport_budget" => calculate_viewport_budget_pub(args, root),
        "audit_tsx_ux" => {
            let paths: Vec<String> = args
                .get("paths")
                .and_then(|v| v.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            let confirmed_only = args
                .get("confirmedOnly")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let max_findings = args
                .get("maxFindings")
                .and_then(|v| v.as_u64())
                .unwrap_or(25) as usize;
            audit_tsx_ux_with_options(root, &paths, None, confirmed_only, max_findings)
        }
        "validate_ux_blueprint" => {
            let bp = args.get("blueprint");
            validate_ux_blueprint_pub(bp, root)
        }
        _ => return Err(format!("Unknown ui-ux tool: {name}")),
    };
    Ok(out)
}

pub fn run(args: &[String]) -> i32 {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!(
            "cogain-fast ui-mcp - MCP server stdio JSON-RPC 2.0 cho UI/UX tools\n\nDùng:\n  cogain-fast ui-mcp [--root <dir>] [--install-schemas <dir>]"
        );
        return EXIT_OK;
    }

    let mut root_arg: Option<String> = None;
    let mut install_dir: Option<String> = None;
    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--root" if i + 1 < args.len() => {
                i += 1;
                root_arg = Some(args[i].clone());
            }
            "--install-schemas" if i + 1 < args.len() => {
                i += 1;
                install_dir = Some(args[i].clone());
            }
            _ => {}
        }
        i += 1;
    }

    if let Some(dir) = install_dir {
        match install_schemas(Path::new(&dir)) {
            Ok(()) => return EXIT_OK,
            Err(e) => {
                eprintln!("✖ Lỗi cài ui-ux schemas: {e}");
                return EXIT_FAIL;
            }
        }
    }

    let root = resolve_target_root(root_arg.as_deref())
        .unwrap_or_else(|_| std::env::current_dir().unwrap_or_else(|_| Path::new(".").to_path_buf()));

    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = stdout.lock();

    for line_res in stdin.lock().lines() {
        let Ok(line) = line_res else { break };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(req) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let id = req.get("id").cloned();
        let method = req.get("method").and_then(|v| v.as_str()).unwrap_or("");
        if id.is_none() || method.starts_with("notifications/") {
            continue;
        }
        let req_id = id.unwrap();

        let resp = match method {
            "initialize" => {
                let pv = req
                    .pointer("/params/protocolVersion")
                    .and_then(|v| v.as_str())
                    .unwrap_or("2024-11-05");
                json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "protocolVersion": pv,
                        "capabilities": { "tools": {} },
                        "serverInfo": { "name": "cogain-ui-ux", "version": "2.0.0" }
                    }
                })
            }
            "ping" => json!({ "jsonrpc": "2.0", "id": req_id, "result": {} }),
            "tools/list" => json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": { "tools": tool_definitions() }
            }),
            "tools/call" => {
                let tname = req.pointer("/params/name").and_then(|v| v.as_str()).unwrap_or("");
                let targs = req
                    .pointer("/params/arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                match handle_tool_call(&root, tname, &targs) {
                    Ok(res) => json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": {
                            "content": [{
                                "type": "text",
                                "text": serde_json::to_string_pretty(&res).unwrap()
                            }],
                            "isError": false
                        }
                    }),
                    Err(err) => json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": {
                            "content": [{ "type": "text", "text": err }],
                            "isError": true
                        }
                    }),
                }
            }
            _ => json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "error": { "code": -32601, "message": format!("Method not found: {method}") }
            }),
        };
        let _ = writeln!(out, "{}", serde_json::to_string(&resp).unwrap());
        let _ = out.flush();
    }
    EXIT_OK
}
