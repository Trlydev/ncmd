//! Monitor input-source names (MCCS VCP 0x60 codes) — shared by Windows and Linux so
//! `ncmd monitor input hdmi1` means the same everywhere.

use anyhow::{Context, Result};

/// MCCS input-source codes. Monitors vary (USB-C especially); a raw number always works.
const INPUTS: &[(u32, &str, &[&str])] = &[
    (0x01, "vga1", &["vga"]),
    (0x02, "vga2", &[]),
    (0x03, "dvi1", &["dvi"]),
    (0x04, "dvi2", &[]),
    (0x05, "composite1", &["composite"]),
    (0x07, "svideo1", &["svideo"]),
    (0x0C, "component1", &["component"]),
    (0x0F, "dp1", &["dp", "displayport", "displayport1"]),
    (0x10, "dp2", &["displayport2"]),
    (0x11, "hdmi1", &["hdmi"]),
    (0x12, "hdmi2", &[]),
    (0x13, "hdmi3", &[]),
    (0x1B, "usbc1", &["usbc", "usb-c", "typec", "thunderbolt"]),
    (0x1C, "usbc2", &["usb-c2"]),
];

pub fn input_name(code: u32) -> String {
    INPUTS.iter().find(|(c, ..)| *c == code).map_or_else(|| format!("0x{code:02X}"), |(_, n, _)| n.to_string())
}

pub fn parse_input(spec: &str) -> Result<u32> {
    let s = spec.trim().to_lowercase().replace([' ', '_'], "");
    if let Some((c, ..)) = INPUTS.iter().find(|(_, n, alias)| *n == s || alias.contains(&s.as_str())) {
        return Ok(*c);
    }
    match s.strip_prefix("0x") {
        Some(h) => u32::from_str_radix(h, 16).ok(),
        None => s.parse().ok(),
    }
    .with_context(|| {
        format!(
            "unknown input '{spec}'; use {} or a number",
            INPUTS.iter().map(|(_, n, _)| *n).collect::<Vec<_>>().join(", ")
        )
    })
}

