//! Minimal GGUF metadata reader: just enough to plan a model split
//! (architecture, layer count, expert count, total size across shards).

use std::{
    collections::HashMap,
    fs::File,
    io::{BufReader, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

use anyhow::{bail, Context, Result};

#[derive(Debug, Clone, serde::Serialize)]
pub struct GgufInfo {
    pub architecture: String,
    pub name: String,
    pub layers: Option<u32>,
    pub experts: Option<u32>,
    pub context_length: Option<u64>,
    pub tensor_count: u64,
    pub shards: Vec<PathBuf>,
    pub total_bytes: u64,
}

impl GgufInfo {
    pub fn total_mb(&self) -> u64 {
        self.total_bytes / (1024 * 1024)
    }
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
enum Val {
    U(u64),
    I(i64),
    F(f64),
    B(bool),
    S(String),
    Arr,
}

struct R<T: Read + Seek>(T);

impl<T: Read + Seek> R<T> {
    fn bytes<const N: usize>(&mut self) -> Result<[u8; N]> {
        let mut b = [0u8; N];
        self.0.read_exact(&mut b)?;
        Ok(b)
    }
    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.bytes()?))
    }
    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.bytes()?))
    }
    fn string(&mut self) -> Result<String> {
        let len = self.u64()?;
        if len > 16 * 1024 * 1024 {
            bail!("unreasonable string length {len}");
        }
        let mut b = vec![0u8; len as usize];
        self.0.read_exact(&mut b)?;
        Ok(String::from_utf8_lossy(&b).into_owned())
    }
    fn skip(&mut self, n: u64) -> Result<()> {
        self.0.seek(SeekFrom::Current(n as i64))?;
        Ok(())
    }

    fn value(&mut self, ty: u32) -> Result<Val> {
        Ok(match ty {
            0 => Val::U(self.bytes::<1>()?[0] as u64),
            1 => Val::I(self.bytes::<1>()?[0] as i8 as i64),
            2 => Val::U(u16::from_le_bytes(self.bytes()?) as u64),
            3 => Val::I(i16::from_le_bytes(self.bytes()?) as i64),
            4 => Val::U(self.u32()? as u64),
            5 => Val::I(i32::from_le_bytes(self.bytes()?) as i64),
            6 => Val::F(f32::from_le_bytes(self.bytes()?) as f64),
            7 => Val::B(self.bytes::<1>()?[0] != 0),
            8 => Val::S(self.string()?),
            9 => {
                let et = self.u32()?;
                let n = self.u64()?;
                match elem_size(et) {
                    Some(sz) => self.skip(sz * n)?,
                    None if et == 8 => {
                        for _ in 0..n {
                            let l = self.u64()?;
                            self.skip(l)?;
                        }
                    }
                    None => {
                        for _ in 0..n {
                            self.value(et)?;
                        }
                    }
                }
                Val::Arr
            }
            10 => Val::U(self.u64()?),
            11 => Val::I(i64::from_le_bytes(self.bytes()?)),
            12 => Val::F(f64::from_le_bytes(self.bytes()?)),
            t => bail!("unknown gguf value type {t}"),
        })
    }
}

fn elem_size(t: u32) -> Option<u64> {
    match t {
        0 | 1 | 7 => Some(1),
        2 | 3 => Some(2),
        4..=6 => Some(4),
        10..=12 => Some(8),
        _ => None,
    }
}

fn read_kv(path: &Path) -> Result<(HashMap<String, Val>, u64)> {
    let f = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut r = R(BufReader::with_capacity(1 << 20, f));
    if &r.bytes::<4>()? != b"GGUF" {
        bail!("{} is not a GGUF file", path.display());
    }
    let version = r.u32()?;
    if version < 2 {
        bail!("GGUF v{version} is too old");
    }
    let tensor_count = r.u64()?;
    let kv_count = r.u64()?;
    let mut kv = HashMap::new();
    for _ in 0..kv_count {
        let key = r.string()?;
        let ty = r.u32()?;
        let v = r.value(ty)?;
        kv.insert(key, v);
    }
    Ok((kv, tensor_count))
}

/// `model-00001-of-00003.gguf` -> all three shard paths (that exist).
pub fn shard_paths(first: &Path) -> Vec<PathBuf> {
    let name = first
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    if let Some(pos) = name.rfind("-of-") {
        let (head, tail) = name.split_at(pos);
        let total_digits: String = tail[4..]
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect();
        let idx_start = head.rfind('-').map(|i| i + 1);
        if let (Ok(total), Some(is)) = (total_digits.parse::<u32>(), idx_start) {
            let width = head.len() - is;
            let prefix = &head[..is];
            let suffix = &tail[4 + total_digits.len()..];
            let dir = first.parent().unwrap_or(Path::new(""));
            return (1..=total)
                .map(|i| dir.join(format!("{prefix}{i:0width$}-of-{total_digits}{suffix}")))
                .filter(|p| p.exists())
                .collect();
        }
    }
    vec![first.to_path_buf()]
}

pub fn inspect(path: &Path) -> Result<GgufInfo> {
    let (kv, tensor_count) = read_kv(path)?;
    let s = |k: &str| match kv.get(k) {
        Some(Val::S(s)) => Some(s.clone()),
        _ => None,
    };
    let u = |k: &str| match kv.get(k) {
        Some(Val::U(v)) => Some(*v),
        Some(Val::I(v)) if *v >= 0 => Some(*v as u64),
        _ => None,
    };
    let arch = s("general.architecture").unwrap_or_else(|| "unknown".into());
    let shards = shard_paths(path);
    let total_bytes = shards
        .iter()
        .filter_map(|p| std::fs::metadata(p).ok())
        .map(|m| m.len())
        .sum();
    Ok(GgufInfo {
        name: s("general.name").unwrap_or_default(),
        layers: u(&format!("{arch}.block_count")).map(|v| v as u32),
        experts: u(&format!("{arch}.expert_count")).map(|v| v as u32),
        context_length: u(&format!("{arch}.context_length")),
        architecture: arch,
        tensor_count,
        shards,
        total_bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn put_str(b: &mut Vec<u8>, s: &str) {
        b.extend((s.len() as u64).to_le_bytes());
        b.extend(s.as_bytes());
    }

    #[test]
    fn reads_synthetic_header_and_shards() {
        let dir =
            std::env::temp_dir().join(format!("lanmesh-gguf-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut b = Vec::new();
        b.extend(b"GGUF");
        b.extend(3u32.to_le_bytes());
        b.extend(7u64.to_le_bytes()); // tensors
        b.extend(5u64.to_le_bytes()); // kvs
        put_str(&mut b, "general.architecture");
        b.extend(8u32.to_le_bytes());
        put_str(&mut b, "deepseek4");
        put_str(&mut b, "tokenizer.ggml.tokens");
        b.extend(9u32.to_le_bytes());
        b.extend(8u32.to_le_bytes());
        b.extend(2u64.to_le_bytes());
        put_str(&mut b, "<s>");
        put_str(&mut b, "</s>");
        put_str(&mut b, "deepseek4.scores");
        b.extend(9u32.to_le_bytes());
        b.extend(6u32.to_le_bytes());
        b.extend(3u64.to_le_bytes());
        b.extend([0u8; 12]);
        put_str(&mut b, "deepseek4.block_count");
        b.extend(4u32.to_le_bytes());
        b.extend(61u32.to_le_bytes());
        put_str(&mut b, "deepseek4.expert_count");
        b.extend(4u32.to_le_bytes());
        b.extend(256u32.to_le_bytes());

        let p1 = dir.join("m-00001-of-00002.gguf");
        std::fs::File::create(&p1).unwrap().write_all(&b).unwrap();
        std::fs::write(dir.join("m-00002-of-00002.gguf"), vec![0u8; 1000]).unwrap();

        let info = inspect(&p1).unwrap();
        assert_eq!(info.architecture, "deepseek4");
        assert_eq!(info.layers, Some(61));
        assert_eq!(info.experts, Some(256));
        assert_eq!(info.tensor_count, 7);
        assert_eq!(info.shards.len(), 2);
        assert_eq!(info.total_bytes, b.len() as u64 + 1000);
        std::fs::remove_dir_all(dir).ok();
    }
}
