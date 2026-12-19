// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! CLI entry point for `tidefs-pool-scan`.
//!
//! Usage:
//!   tidefs-pool-scan scan                    # scan all block devices
//!   tidefs-pool-scan scan --devices /dev/sda,/dev/sdb  # scan only these paths
//!   tidefs-pool-scan scan --include-virtual   # include loop/ram devices
//!   tidefs-pool-scan scan --json              # JSON output
//!   tidefs-pool-scan assemble                 # assemble from scan report
//!   tidefs-pool-scan assemble --pool-uuid <hex>
//!   tidefs-pool-scan assemble --json

use std::path::PathBuf;
use std::process;

use tidefs_pool_scan::{scan_devices, PoolAssembler};

fn main() {
    let args: Vec<String> = std::env::args().collect();

    if args.len() < 2 {
        eprintln!("usage: tidefs-pool-scan <scan|assemble> [flags]");
        process::exit(1);
    }

    match args[1].as_str() {
        "scan" => cmd_scan(&args),
        "assemble" => cmd_assemble(&args),
        other => {
            eprintln!("unknown command: {other}");
            eprintln!("usage: tidefs-pool-scan <scan|assemble> [flags]");
            process::exit(1);
        }
    }
}

fn cmd_scan(args: &[String]) {
    let mut device_paths = None;
    let mut include_virtual = false;
    let mut json_output = false;

    let mut i = 2;
    while i < args.len() {
        match args[i].as_str() {
            "--devices" => {
                if device_paths.is_some() {
                    eprintln!("--devices can be supplied only once");
                    process::exit(1);
                }
                i += 1;
                let Some(list) = args.get(i).filter(|arg| !arg.starts_with("--")) else {
                    eprintln!("--devices requires a comma-separated list of paths");
                    process::exit(1);
                };
                let mut paths = Vec::new();
                for path in list.split(',').map(str::trim) {
                    if path.is_empty() {
                        eprintln!("--devices must not contain empty paths");
                        process::exit(1);
                    }
                    paths.push(PathBuf::from(path));
                }
                device_paths = Some(paths);
            }
            "--include-virtual" => {
                include_virtual = true;
            }
            "--json" => {
                json_output = true;
            }
            other => {
                eprintln!("unknown flag: {other}");
                process::exit(1);
            }
        }
        i += 1;
    }

    // An empty slice means discovery. Never let a failed open change the scope.
    let report = match scan_devices(device_paths.as_deref().unwrap_or(&[]), include_virtual) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("scan failed: {e}");
            process::exit(1);
        }
    };

    if json_output {
        match serde_json::to_string_pretty(&report) {
            Ok(json) => println!("{json}"),
            Err(e) => {
                eprintln!("json serialization failed: {e}");
                process::exit(1);
            }
        }
    } else {
        report.print_summary();
    }
}

fn parse_pool_uuid(value: &str) -> Option<[u8; 16]> {
    let hex = value.trim();
    if hex.len() != 32 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let mut uuid = [0; 16];
    for (index, byte) in uuid.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[2 * index..2 * index + 2], 16).ok()?;
    }
    Some(uuid)
}

fn cmd_assemble(args: &[String]) {
    let mut pool_uuid: Option<[u8; 16]> = None;
    let mut json_output = false;

    let mut i = 2;
    while i < args.len() {
        match args[i].as_str() {
            "--pool-uuid" => {
                if pool_uuid.is_some() {
                    eprintln!("--pool-uuid can be supplied only once");
                    process::exit(1);
                }
                i += 1;
                let Some(uuid) = args.get(i).and_then(|value| parse_pool_uuid(value)) else {
                    eprintln!("--pool-uuid requires 32 hexadecimal digits (16 bytes)");
                    process::exit(1);
                };
                pool_uuid = Some(uuid);
            }
            "--json" => {
                json_output = true;
            }
            other => {
                eprintln!("unknown flag: {other}");
                process::exit(1);
            }
        }
        i += 1;
    }

    // For the assemble command, we first scan all devices, then
    // assemble from the scan results.
    let report = match scan_devices(&[], false) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("scan failed: {e}");
            process::exit(1);
        }
    };

    let entries: Vec<_> = report.devices.values().cloned().collect();
    let config = match PoolAssembler::assemble(&entries, pool_uuid) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("assembly failed: {e}");
            process::exit(1);
        }
    };

    if json_output {
        match serde_json::to_string_pretty(&config) {
            Ok(json) => println!("{json}"),
            Err(e) => {
                eprintln!("json serialization failed: {e}");
                process::exit(1);
            }
        }
    } else {
        println!("=== Pool Configuration ===");
        println!("Pool name:    {}", config.pool_name);
        println!("Pool UUID:    {:02x?}", config.pool_uuid);
        println!("State:        {}", config.state);
        println!("Health:       {}", config.health);
        println!("Topology gen: {}", config.topology_generation);
        println!(
            "Devices:      {}/{} ({} missing)",
            config
                .device_count
                .saturating_sub(config.missing_indices.len() as u32),
            config.device_count,
            config.missing_indices.len(),
        );
        if !config.missing_indices.is_empty() {
            println!("Missing:      {:?}", config.missing_indices);
        }
        println!(
            "Capacity:     {} MiB",
            config.total_capacity_bytes / (1024 * 1024)
        );
        println!(
            "Importable:   {}",
            if config.is_importable() { "yes" } else { "no" }
        );
    }
}
