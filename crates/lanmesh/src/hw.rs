//! Hardware discovery: CPU, RAM and GPUs (NVIDIA, AMD/ROCm, Apple Metal, Windows registry).

use std::process::Command;

use lanmesh_proto::{Capabilities, GpuInfo, GpuVendor};
use sysinfo::System;

use crate::config::GpuOverride;

const MIB: u64 = 1024 * 1024;

/// `Command` that never pops a console window on Windows.
pub fn quiet_command(program: impl AsRef<std::ffi::OsStr>) -> Command {
    #[allow(unused_mut)]
    let mut c = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    c
}

fn run(program: &str, args: &[&str]) -> Option<String> {
    let out = quiet_command(program).args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

pub struct HwProbe {
    sys: System,
    overrides: Vec<GpuOverride>,
}

impl HwProbe {
    pub fn new(overrides: Vec<GpuOverride>) -> Self {
        let mut sys = System::new().expect("sysinfo supports this platform");
        sys.refresh_cpu_all();
        Self { sys, overrides }
    }

    /// CPU utilisation since the previous call, percent.
    pub fn cpu_load(&mut self) -> f32 {
        self.sys.refresh_cpu_usage();
        self.sys.global_cpu_usage()
    }

    pub fn detect(&mut self) -> Capabilities {
        self.sys.refresh_memory();
        self.sys.refresh_cpu_all();
        let ram_total_mb = self.sys.total_memory() / MIB;
        let mut gpus = detect_gpus(ram_total_mb);
        for o in &self.overrides {
            gpus.retain(|g| !g.name.eq_ignore_ascii_case(&o.name));
            gpus.push(GpuInfo {
                name: o.name.clone(),
                vendor: vendor_of(&o.vendor),
                vram_total_mb: o.vram_mb,
                vram_free_mb: o.vram_mb,
                unified_memory: false,
            });
        }
        Capabilities {
            os: format!(
                "{} {}",
                System::name().unwrap_or_default(),
                System::os_version().unwrap_or_default()
            )
            .trim()
            .to_owned(),
            arch: std::env::consts::ARCH.to_owned(),
            cpu_brand: self
                .sys
                .cpus()
                .first()
                .map(|c| c.brand().trim().to_owned())
                .unwrap_or_default(),
            cpu_cores: System::physical_core_count().unwrap_or(self.sys.cpus().len()),
            cpu_threads: self.sys.cpus().len(),
            ram_total_mb,
            ram_available_mb: self.sys.available_memory() / MIB,
            gpus,
        }
    }
}

fn vendor_of(s: &str) -> GpuVendor {
    let s = s.to_lowercase();
    if s.contains("nvidia")
        || s.contains("geforce")
        || s.contains("rtx")
        || s.contains("quadro")
        || s.contains("tesla")
    {
        GpuVendor::Nvidia
    } else if s.contains("amd") || s.contains("radeon") {
        GpuVendor::Amd
    } else if s.contains("intel") || s.contains("arc") {
        GpuVendor::Intel
    } else if s.contains("apple") {
        GpuVendor::Apple
    } else {
        GpuVendor::Other
    }
}

fn detect_gpus(ram_total_mb: u64) -> Vec<GpuInfo> {
    let mut gpus = nvidia();
    gpus.extend(rocm());
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        // Metal can wire roughly 2/3 (≤36 GB) to 3/4 of unified memory.
        let frac = if ram_total_mb > 36 * 1024 { 0.75 } else { 0.66 };
        let v = (ram_total_mb as f64 * frac) as u64;
        gpus.push(GpuInfo {
            name: "Apple Silicon GPU (Metal)".into(),
            vendor: GpuVendor::Apple,
            vram_total_mb: v,
            vram_free_mb: v,
            unified_memory: true,
        });
    }
    if cfg!(windows) {
        for g in windows_registry_gpus() {
            if !gpus
                .iter()
                .any(|x| x.vendor == g.vendor && x.vendor != GpuVendor::Other)
            {
                gpus.push(g);
            }
        }
    }
    gpus
}

fn nvidia() -> Vec<GpuInfo> {
    let Some(out) = run(
        "nvidia-smi",
        &[
            "--query-gpu=name,memory.total,memory.free",
            "--format=csv,noheader,nounits",
        ],
    ) else {
        return vec![];
    };
    parse_nvidia_smi(&out)
}

pub fn parse_nvidia_smi(out: &str) -> Vec<GpuInfo> {
    out.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split(',').map(str::trim).collect();
            if f.len() < 3 {
                return None;
            }
            Some(GpuInfo {
                name: f[0].to_owned(),
                vendor: GpuVendor::Nvidia,
                vram_total_mb: f[1].parse().ok()?,
                vram_free_mb: f[2].parse().ok()?,
                unified_memory: false,
            })
        })
        .collect()
}

fn rocm() -> Vec<GpuInfo> {
    let Some(out) = run("rocm-smi", &["--showmeminfo", "vram", "--json"]) else {
        return vec![];
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&out) else {
        return vec![];
    };
    let Some(cards) = v.as_object() else {
        return vec![];
    };
    cards
        .iter()
        .filter_map(|(card, info)| {
            let num = |k: &str| -> Option<u64> {
                info.get(k).and_then(|x| {
                    x.as_str()
                        .and_then(|s| s.parse().ok())
                        .or_else(|| x.as_u64())
                })
            };
            let total = num("VRAM Total Memory (B)")? / MIB;
            let used = num("VRAM Total Used Memory (B)").unwrap_or(0) / MIB;
            Some(GpuInfo {
                name: format!("AMD {card}"),
                vendor: GpuVendor::Amd,
                vram_total_mb: total,
                vram_free_mb: total.saturating_sub(used),
                unified_memory: false,
            })
        })
        .collect()
}

/// Windows: `Win32_VideoController.AdapterRAM` is capped at 4 GB, so read the
/// 64-bit `HardwareInformation.qwMemorySize` from the display class registry key.
fn windows_registry_gpus() -> Vec<GpuInfo> {
    let script = r"Get-ItemProperty 'HKLM:\SYSTEM\ControlSet001\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}\0*' -ErrorAction SilentlyContinue | ForEach-Object { [pscustomobject]@{ n = $_.DriverDesc; m = $_.'HardwareInformation.qwMemorySize' } } | ConvertTo-Json -Compress";
    let Some(out) = run(
        "powershell",
        &["-NoProfile", "-NonInteractive", "-Command", script],
    ) else {
        return vec![];
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(out.trim()) else {
        return vec![];
    };
    let items = match v {
        serde_json::Value::Array(a) => a,
        o @ serde_json::Value::Object(_) => vec![o],
        _ => vec![],
    };
    items
        .into_iter()
        .filter_map(|i| {
            let name = i.get("n")?.as_str()?.to_owned();
            if name.contains("Basic") || name.contains("Remote") || name.contains("Virtual") {
                return None;
            }
            let mb = i.get("m").and_then(|m| m.as_u64()).unwrap_or(0) / MIB;
            let vendor = vendor_of(&name);
            // Intel iGPUs share system RAM; don't count them as extra VRAM.
            let unified = vendor == GpuVendor::Intel && !name.to_lowercase().contains("arc");
            Some(GpuInfo {
                name,
                vendor,
                vram_total_mb: mb,
                vram_free_mb: mb,
                unified_memory: unified || mb == 0,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nvidia_smi_parse() {
        let g =
            parse_nvidia_smi("NVIDIA GeForce RTX 3060, 12288, 11800\nTesla P40, 24576, 24000\n");
        assert_eq!(g.len(), 2);
        assert_eq!(g[1].vram_free_mb, 24000);
    }
}
