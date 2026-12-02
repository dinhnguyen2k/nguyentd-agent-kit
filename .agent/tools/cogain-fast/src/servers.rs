use crate::common::{EXIT_INVALID_ARGS, EXIT_OK, SCHEMA_VERSION};
use serde::Serialize;
use serde_json::json;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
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

const BACKEND_HOSTS: &[(&str, [u8; 4], u16)] = &[
    ("OcelotApiGw", [127, 0, 0, 1], 5000),
    ("HR.API", [127, 0, 0, 1], 5001),
    ("WorkFlow.API", [127, 0, 0, 1], 5002),
    ("MasterData.API", [127, 0, 0, 1], 5003),
    ("ServiceDesk.API", [127, 0, 0, 2], 5004),
    ("ERP.API", [127, 0, 0, 1], 5006),
    ("CRM.API", [127, 0, 0, 1], 5007),
];

#[derive(Serialize)]
struct ServerProbe {
    app: &'static str,
    port: u16,
    url: String,
    status: &'static str,
}

#[derive(Serialize)]
struct BackendProbe {
    name: &'static str,
    host: String,
    port: u16,
    listening: bool,
    healthy: bool,
    ready: bool,
    health_status: Option<u16>,
    ready_status: Option<u16>,
}

fn probe_fe_port(port: u16, timeout: Duration) -> bool {
    let v4 = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    if TcpStream::connect_timeout(&v4, timeout).is_ok() {
        return true;
    }
    let v6 = SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), port);
    TcpStream::connect_timeout(&v6, timeout).is_ok()
}

fn probe_http_status(ip: [u8; 4], port: u16, path: &str, timeout: Duration) -> Option<u16> {
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::from(ip)), port);
    let mut stream = TcpStream::connect_timeout(&addr, timeout).ok()?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: {}.{}.{}.{}\r\nConnection: close\r\n\r\n",
        ip[0], ip[1], ip[2], ip[3]
    );
    stream.write_all(req.as_bytes()).ok()?;
    let mut buf = [0u8; 96];
    let n = stream.read(&mut buf).ok()?;
    if n == 0 {
        return None;
    }
    let head = String::from_utf8_lossy(&buf[..n]);
    head.lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
}

pub fn run(args: &[String]) -> i32 {
    let want_json = args.iter().any(|a| a == "--json");
    let want_all = args.iter().any(|a| a == "--all");
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!(
            "cogain-fast detect-servers - Dò song song dev server frontend (3001..3007) và tùy chọn backend (5000..5007)\n\nDùng:\n  cogain-fast detect-servers [--all] [--json]"
        );
        return EXIT_OK;
    }
    for a in args {
        if a != "--json" && a != "--all" {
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
                    if probe_fe_port(port, timeout) {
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
    if !want_all {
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
        return EXIT_OK;
    }

    let be_timeout = Duration::from_millis(500);
    let be_hosts: Vec<BackendProbe> = std::thread::scope(|s| {
        let handles: Vec<_> = BACKEND_HOSTS
            .iter()
            .map(|&(name, ip, port)| {
                s.spawn(move || {
                    let health_status = probe_http_status(ip, port, "/health", be_timeout);
                    let ready_status = probe_http_status(ip, port, "/health/ready", be_timeout);
                    let listening = health_status.is_some() || ready_status.is_some();
                    let healthy = health_status.map(|c| (200..300).contains(&c)).unwrap_or(false);
                    let ready = ready_status.map(|c| (200..300).contains(&c)).unwrap_or(false);
                    BackendProbe {
                        name,
                        host: format!("{}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3]),
                        port,
                        listening,
                        healthy,
                        ready,
                        health_status,
                        ready_status,
                    }
                })
            })
            .collect();
        handles.into_iter().filter_map(|h| h.join().ok()).collect()
    });
    let listening_count = be_hosts.iter().filter(|h| h.listening).count();
    let total_count = be_hosts.len();
    let all_healthy = be_hosts.iter().all(|h| h.healthy);
    let all_ready = be_hosts.iter().all(|h| h.ready);

    let payload = json!({
        "schema_version": SCHEMA_VERSION,
        "status": "ok",
        "scope": {
            "command": "detect-servers",
            "all": true,
            "ports": APP_PORTS.iter().map(|p| p.1).collect::<Vec<_>>(),
            "backend_ports": BACKEND_HOSTS.iter().map(|p| p.2).collect::<Vec<_>>()
        },
        "findings": [{
            "frontend": active,
            "backend": {
                "all_healthy": all_healthy,
                "all_ready": all_ready,
                "listening_count": listening_count,
                "total_count": total_count,
                "hosts": be_hosts
            }
        }],
        "changes": [],
        "skipped": [],
        "verification": { "status": "verified_port_and_health_probe" }
    });
    if want_json {
        println!("{}", serde_json::to_string_pretty(&payload).unwrap());
    } else {
        println!("Frontend ({}):", active.len());
        for fe in &active {
            println!("  {} -> {}", fe.app, fe.url);
        }
        println!("Backend ({listening_count}/{total_count} listening, all_ready={all_ready}):");
        for be in &be_hosts {
            println!(
                "  {} ({}:{}) -> health={:?} ready={:?}",
                be.name, be.host, be.port, be.health_status, be.ready_status
            );
        }
    }
    EXIT_OK
}
