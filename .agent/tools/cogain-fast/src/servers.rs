use crate::common::{EXIT_INVALID_ARGS, EXIT_OK, SCHEMA_VERSION};
use serde::Serialize;
use serde_json::json;
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

const APP_PORTS: &[(&str, u16)] = &[
    ("interactive", 3001),
    ("helpdesk", 3002),
    ("bizdoc", 3003),
    ("hrm", 3004),
    ("erp", 3005),
    ("crm", 3006),
    ("workflow", 3007),
];

#[derive(Serialize)]
struct ServerProbe {
    app: &'static str,
    port: u16,
    url: String,
    status: &'static str,
}

pub fn run(args: &[String]) -> i32 {
    let want_json = args.iter().any(|a| a == "--json");
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!(
            "cogain-fast detect-servers - Dò song song các dev server frontend (3001..3007)\n\nDùng:\n  cogain-fast detect-servers [--json]"
        );
        return EXIT_OK;
    }
    for a in args {
        if a != "--json" {
            let err = format!("Tham số không hợp lệ cho detect-servers: {a}");
            if want_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "schema_version": SCHEMA_VERSION,
                        "status": "invalid_args",
                        "error": err,
                        "scope": {},
                        "findings": [],
                        "changes": [],
                        "skipped": [],
                        "verification": { "status": "not_run" }
                    }))
                    .unwrap()
                );
            } else {
                eprintln!("✖ {err}");
            }
            return EXIT_INVALID_ARGS;
        }
    }

    let timeout = Duration::from_millis(150);
    let results: Vec<Option<ServerProbe>> = std::thread::scope(|s| {
        let handles: Vec<_> = APP_PORTS
            .iter()
            .map(|&(app, port)| {
                s.spawn(move || {
                    let addr = SocketAddr::from(([127, 0, 0, 1], port));
                    if TcpStream::connect_timeout(&addr, timeout).is_ok() {
                        Some(ServerProbe {
                            app,
                            port,
                            url: format!("http://127.0.0.1:{port}"),
                            status: "listening",
                        })
                    } else {
                        None
                    }
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap_or(None)).collect()
    });

    let active: Vec<ServerProbe> = results.into_iter().flatten().collect();
    let payload = json!({
        "schema_version": SCHEMA_VERSION,
        "status": "ok",
        "scope": { "command": "detect-servers", "ports": APP_PORTS.iter().map(|p| p.1).collect::<Vec<_>>() },
        "findings": active,
        "changes": [],
        "skipped": [],
        "verification": { "status": "verified_port_probe" }
    });
    if want_json {
        println!("{}", serde_json::to_string_pretty(&payload).unwrap());
    } else if active.is_empty() {
        println!("Không có dev server nào đang lắng nghe trên 127.0.0.1:3001..3007.");
    } else {
        for item in payload["findings"].as_array().unwrap() {
            println!("  {} -> {}", item["app"].as_str().unwrap(), item["url"].as_str().unwrap());
        }
    }
    EXIT_OK
}
