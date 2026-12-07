// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use std::fmt::Display;
use std::sync::OnceLock;
use tidefs_vfs_engine::{ByteSize, ByteUnits};

#[derive(Clone, Copy, Debug, clap::ValueEnum, PartialEq, Eq)]
pub(crate) enum UnitsArg {
    /// Use exact, unscaled byte counts
    Raw,
    /// Scale by powers of 1024 (KiB, MiB, GiB)
    Binary,
    /// Scale by powers of 1000 (kB, MB, GB)
    Decimal,
}

impl From<UnitsArg> for ByteUnits {
    fn from(value: UnitsArg) -> Self {
        match value {
            UnitsArg::Raw => Self::Raw,
            UnitsArg::Binary => Self::Binary,
            UnitsArg::Decimal => Self::Decimal,
        }
    }
}

static UNITS: OnceLock<ByteUnits> = OnceLock::new();

pub(crate) fn configure(units: UnitsArg) {
    UNITS.set(units.into()).expect("output units configured once");
}

pub(crate) fn units() -> ByteUnits {
    UNITS.get().copied().unwrap_or_default()
}

pub(crate) fn bytes(value: u64) -> impl Display {
    units().display(value)
}

/// Resolve an argument after clap has selected the final global units.
pub(crate) fn size_or_exit(flag: &str, value: ByteSize) -> u64 {
    value.resolve(units()).unwrap_or_else(|error| {
        clap::Error::raw(clap::error::ErrorKind::ValueValidation, format!("invalid {flag}: {error}")).exit()
    })
}

/// Property values keep their typed representation on the admin and JSON paths.
pub(crate) fn property(value: &tidefs_dataset_properties::PropertyValue) -> String {
    match value {
        tidefs_dataset_properties::PropertyValue::Size(value) => bytes(*value).to_string(),
        value => value.to_string(),
    }
}

/// Keep the established target-first syntax, including reads on a pool named
/// `all`. Accept selector-first `get all TARGET` for unambiguous operands.
pub(crate) fn property_operands<'a>(
    target: &'a str,
    property: &'a str,
    known_property: impl FnOnce(&str) -> bool,
) -> (&'a str, &'a str) {
    if target == "all" && property != "all" && !known_property(property) {
        (property, target)
    } else {
        (target, property)
    }
}

/// Print an offline property response in the same shape as the live route.
pub(crate) fn print_property_report(response: tidefs_vfs_engine::LivePoolAdminResponse, json: bool) {
    use tidefs_vfs_engine::LivePoolAdminResponseBody::{Error, MachineJson, Text};
    match response.body {
        Text(text) => println!("{text}"),
        MachineJson(value) => {
            let value: serde_json::Value = serde_json::from_str(&value).expect("valid property JSON");
            println!("{}", serde_json::to_string_pretty(&value).expect("property JSON serializes"));
        }
        Error { message, .. } => {
            if json {
                println!("{}", serde_json::json!({"ok": false, "operation": "get", "error": message}));
            } else {
                eprintln!("tidefsctl: {message}");
            }
            std::process::exit(response.exit_code);
        }
        _ => unreachable!("property report has text, JSON, or an error"),
    }
}
