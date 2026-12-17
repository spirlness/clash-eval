//! 纯 Rust 只读 MaxMind DB (MMDB v2.0) 国家库解析器。
//!
//! 用于 `geo` 模块离线内存查询 IP 所属国家/地区，避免向外部 HTTP 服务明文批量发送节点 IP。

use std::net::IpAddr;
use std::path::Path;

use anyhow::{bail, Context, Result};
use serde_json::{Map, Value};

const METADATA_MARKER: &[u8] = b"\xab\xcd\xefMaxMind.com";
const METADATA_SEARCH_WINDOW: usize = 131_072;
const DATA_SEPARATOR_BYTES: usize = 16;
const MAX_DECODE_DEPTH: usize = 32;

/// 内存中的只读 MMDB 国家数据库。
#[derive(Debug, Clone)]
pub struct CountryDb {
    bytes: Vec<u8>,
    node_count: usize,
    record_size: u16,
    ip_version: u16,
    node_byte_size: usize,
    tree_size: usize,
    data_start: usize,
    data_end: usize,
    ipv4_start_node: usize,
}

impl CountryDb {
    /// 从磁盘读取并校验 MMDB 文件。
    pub fn open(path: &Path) -> Result<Self> {
        let bytes = std::fs::read(path)
            .with_context(|| format!("读取 MMDB 文件失败：{}", path.display()))?;
        Self::from_bytes(bytes).with_context(|| format!("解析 MMDB 文件失败：{}", path.display()))
    }

    /// 从内存字节切片解析并校验 MMDB v2.0 数据库。
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self> {
        let search_start = bytes.len().saturating_sub(METADATA_SEARCH_WINDOW);
        let rel_marker = bytes[search_start..]
            .windows(METADATA_MARKER.len())
            .rposition(|window| window == METADATA_MARKER)
            .ok_or_else(|| anyhow::anyhow!("未找到 MaxMind.com 元数据标记"))?;
        let marker_pos = search_start + rel_marker;
        let meta_start = marker_pos + METADATA_MARKER.len();

        let (meta_val, _) = decode_value(&bytes, meta_start, bytes.len(), meta_start, 0)
            .context("解析 MMDB 元数据失败")?;
        let meta = meta_val
            .as_object()
            .ok_or_else(|| anyhow::anyhow!("MMDB 元数据不是映射对象"))?;

        let major = meta
            .get("binary_format_major_version")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        if major != 2 {
            bail!("不支持的 MMDB 主版本：{major}");
        }

        let node_count = meta
            .get("node_count")
            .and_then(Value::as_u64)
            .and_then(|v| usize::try_from(v).ok())
            .filter(|&v| v > 0)
            .ok_or_else(|| anyhow::anyhow!("MMDB node_count 无效"))?;
        let record_size = meta
            .get("record_size")
            .and_then(Value::as_u64)
            .and_then(|v| u16::try_from(v).ok())
            .filter(|v| matches!(v, 24 | 28 | 32))
            .ok_or_else(|| anyhow::anyhow!("MMDB record_size 无效"))?;
        let ip_version = meta
            .get("ip_version")
            .and_then(Value::as_u64)
            .and_then(|v| u16::try_from(v).ok())
            .filter(|v| matches!(v, 4 | 6))
            .ok_or_else(|| anyhow::anyhow!("MMDB ip_version 无效"))?;

        let node_byte_size = usize::from(record_size) * 2 / 8;
        let tree_size = node_count
            .checked_mul(node_byte_size)
            .ok_or_else(|| anyhow::anyhow!("MMDB 搜索树尺寸溢出"))?;
        let data_start = tree_size
            .checked_add(DATA_SEPARATOR_BYTES)
            .ok_or_else(|| anyhow::anyhow!("MMDB 数据区起始位置溢出"))?;
        if data_start > marker_pos {
            bail!("MMDB 搜索树与元数据区重叠");
        }

        let mut db = Self {
            bytes,
            node_count,
            record_size,
            ip_version,
            node_byte_size,
            tree_size,
            data_start,
            data_end: marker_pos,
            ipv4_start_node: 0,
        };
        if ip_version == 6 {
            let mut node = 0usize;
            for _ in 0..96 {
                if node >= db.node_count {
                    break;
                }
                node = db.read_record(node, 0)?;
            }
            db.ipv4_start_node = node;
        }
        Ok(db)
    }

    /// 查询单个 IP 的 ISO 3166-1 两位国家/地区代码（大写）。
    pub fn lookup_country(&self, ip: IpAddr) -> Result<Option<String>> {
        let addr = match ip {
            IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
                Some(v4) => IpAddr::V4(v4),
                None => IpAddr::V6(v6),
            },
            IpAddr::V4(v4) => IpAddr::V4(v4),
        };

        let node = match addr {
            IpAddr::V4(v4) => self.traverse(self.ipv4_start_node, &v4.octets())?,
            IpAddr::V6(v6) => {
                if self.ip_version == 4 {
                    return Ok(None);
                }
                self.traverse(0, &v6.octets())?
            }
        };

        if node == self.node_count {
            return Ok(None);
        }
        if node < self.node_count {
            bail!("MMDB 搜索树未收敛：node={node}");
        }
        let rel = node - self.node_count;
        if rel < DATA_SEPARATOR_BYTES {
            bail!("MMDB 数据偏移落在分隔区内：{rel}");
        }
        let pos = self
            .tree_size
            .checked_add(rel)
            .ok_or_else(|| anyhow::anyhow!("MMDB 数据偏移溢出"))?;
        if pos >= self.data_end {
            bail!("MMDB 数据偏移越界：{pos} >= {}", self.data_end);
        }
        let (value, _) = decode_value(&self.bytes, self.data_start, self.data_end, pos, 0)?;
        Ok(extract_country_code(&value))
    }

    fn traverse(&self, start_node: usize, octets: &[u8]) -> Result<usize> {
        let mut node = start_node;
        'bits: for &byte in octets {
            for shift in (0..8).rev() {
                if node >= self.node_count {
                    break 'bits;
                }
                let bit = (byte >> shift) & 1;
                node = self.read_record(node, bit)?;
            }
        }
        Ok(node)
    }

    fn read_record(&self, node: usize, bit: u8) -> Result<usize> {
        let offset = node
            .checked_mul(self.node_byte_size)
            .ok_or_else(|| anyhow::anyhow!("MMDB 节点偏移溢出"))?;
        let slice = self
            .bytes
            .get(offset..offset + self.node_byte_size)
            .ok_or_else(|| anyhow::anyhow!("MMDB 节点读取越界"))?;
        let val = match self.record_size {
            24 => {
                let s = if bit == 0 { &slice[0..3] } else { &slice[3..6] };
                (usize::from(s[0]) << 16) | (usize::from(s[1]) << 8) | usize::from(s[2])
            }
            28 => {
                let mid = usize::from(slice[3]);
                if bit == 0 {
                    ((mid >> 4) << 24)
                        | (usize::from(slice[0]) << 16)
                        | (usize::from(slice[1]) << 8)
                        | usize::from(slice[2])
                } else {
                    ((mid & 0x0f) << 24)
                        | (usize::from(slice[4]) << 16)
                        | (usize::from(slice[5]) << 8)
                        | usize::from(slice[6])
                }
            }
            32 => {
                let s = if bit == 0 { &slice[0..4] } else { &slice[4..8] };
                u32::from_be_bytes([s[0], s[1], s[2], s[3]]) as usize
            }
            other => bail!("不支持的 MMDB record_size：{other}"),
        };
        Ok(val)
    }
}

fn extract_country_code(val: &Value) -> Option<String> {
    let candidates = [
        val.get("country").and_then(|c| c.get("iso_code")),
        val.get("registered_country")
            .and_then(|c| c.get("iso_code")),
        val.get("represented_country")
            .and_then(|c| c.get("iso_code")),
        val.get("iso_code"),
        Some(val).filter(|v| v.is_string()),
    ];
    for candidate in candidates.into_iter().flatten() {
        if let Some(code) = candidate.as_str() {
            let normalized = code.trim().to_ascii_uppercase();
            if normalized.len() == 2 && normalized.bytes().all(|b| b.is_ascii_alphabetic()) {
                return Some(normalized);
            }
        }
    }
    None
}

fn decode_value(
    bytes: &[u8],
    base: usize,
    end: usize,
    pos: usize,
    depth: usize,
) -> Result<(Value, usize)> {
    if depth > MAX_DECODE_DEPTH {
        bail!("MMDB 数据嵌套过深或存在环形指针");
    }
    if pos < base || pos >= end {
        bail!("MMDB 数据读取位置越界：{pos}");
    }
    let ctrl = bytes[pos];
    let raw_type = ctrl >> 5;
    let raw_size = usize::from(ctrl & 0x1f);
    let mut cursor = pos + 1;

    if raw_type == 1 {
        let ptr_size = raw_size >> 3;
        let low = raw_size & 0x07;
        let offset = match ptr_size {
            0 => {
                let b0 = read_u8(bytes, end, &mut cursor)?;
                (low << 8) | usize::from(b0)
            }
            1 => {
                let b0 = read_u8(bytes, end, &mut cursor)?;
                let b1 = read_u8(bytes, end, &mut cursor)?;
                ((low << 16) | (usize::from(b0) << 8) | usize::from(b1)) + 2048
            }
            2 => {
                let b0 = read_u8(bytes, end, &mut cursor)?;
                let b1 = read_u8(bytes, end, &mut cursor)?;
                let b2 = read_u8(bytes, end, &mut cursor)?;
                ((low << 24) | (usize::from(b0) << 16) | (usize::from(b1) << 8) | usize::from(b2))
                    + 526_336
            }
            3 => {
                let slice = read_slice(bytes, end, &mut cursor, 4)?;
                u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]) as usize
            }
            _ => unreachable!(),
        };
        let target = base
            .checked_add(offset)
            .ok_or_else(|| anyhow::anyhow!("MMDB 指针偏移溢出"))?;
        let (val, _) = decode_value(bytes, base, end, target, depth + 1)?;
        return Ok((val, cursor));
    }

    let type_num = if raw_type == 0 {
        usize::from(read_u8(bytes, end, &mut cursor)?) + 7
    } else {
        usize::from(raw_type)
    };

    if type_num == 14 {
        return Ok((Value::Bool(raw_size != 0), cursor));
    }

    let size = match raw_size {
        0..=28 => raw_size,
        29 => 29 + usize::from(read_u8(bytes, end, &mut cursor)?),
        30 => {
            let s = read_slice(bytes, end, &mut cursor, 2)?;
            285 + usize::from(u16::from_be_bytes([s[0], s[1]]))
        }
        31 => {
            let s = read_slice(bytes, end, &mut cursor, 3)?;
            65_821 + ((usize::from(s[0]) << 16) | (usize::from(s[1]) << 8) | usize::from(s[2]))
        }
        _ => unreachable!(),
    };

    match type_num {
        // UTF-8 String
        2 => {
            let s = read_slice(bytes, end, &mut cursor, size)?;
            let text = std::str::from_utf8(s).context("MMDB UTF-8 字符串非法")?;
            Ok((Value::String(text.to_string()), cursor))
        }
        // Double (8 bytes)
        3 => {
            if size != 8 {
                bail!("MMDB double 长度非法：{size}");
            }
            let s = read_slice(bytes, end, &mut cursor, 8)?;
            let f = f64::from_be_bytes(s.try_into().expect("8字节切片"));
            let num = serde_json::Number::from_f64(f)
                .map(Value::Number)
                .unwrap_or(Value::Null);
            Ok((num, cursor))
        }
        // Bytes
        4 => {
            let _ = read_slice(bytes, end, &mut cursor, size)?;
            Ok((Value::Null, cursor))
        }
        // uint16 / uint32 / uint64
        5 | 6 | 9 => {
            let s = read_slice(bytes, end, &mut cursor, size)?;
            if s.len() > 8 {
                bail!("MMDB uint 长度超出 8 字节：{size}");
            }
            let mut acc = 0u64;
            for &b in s {
                acc = (acc << 8) | u64::from(b);
            }
            Ok((Value::from(acc), cursor))
        }
        // Map
        7 => {
            let mut map = Map::new();
            for _ in 0..size {
                let (key_val, next) = decode_value(bytes, base, end, cursor, depth + 1)?;
                cursor = next;
                let (val, next) = decode_value(bytes, base, end, cursor, depth + 1)?;
                cursor = next;
                if let Some(key) = key_val.as_str() {
                    map.insert(key.to_string(), val);
                }
            }
            Ok((Value::Object(map), cursor))
        }
        // int32
        8 => {
            let s = read_slice(bytes, end, &mut cursor, size)?;
            if s.len() > 4 {
                bail!("MMDB int32 长度超出 4 字节：{size}");
            }
            let mut buf = [0u8; 4];
            let start = 4 - s.len();
            buf[start..].copy_from_slice(s);
            let n = if s.len() == 4 {
                i32::from_be_bytes(buf)
            } else {
                u32::from_be_bytes(buf) as i32
            };
            Ok((Value::from(n), cursor))
        }
        // uint128
        10 => {
            let s = read_slice(bytes, end, &mut cursor, size)?;
            if s.len() > 16 {
                bail!("MMDB uint128 长度超出 16 字节：{size}");
            }
            let mut acc = 0u128;
            for &b in s {
                acc = (acc << 8) | u128::from(b);
            }
            Ok((Value::String(acc.to_string()), cursor))
        }
        // Array
        11 => {
            let mut items = Vec::with_capacity(size.min(1024));
            for _ in 0..size {
                let (item, next) = decode_value(bytes, base, end, cursor, depth + 1)?;
                cursor = next;
                items.push(item);
            }
            Ok((Value::Array(items), cursor))
        }
        // Data cache container / End marker
        12 | 13 => Ok((Value::Null, cursor)),
        // Float (4 bytes)
        15 => {
            if size != 4 {
                bail!("MMDB float 长度非法：{size}");
            }
            let s = read_slice(bytes, end, &mut cursor, 4)?;
            let f = f64::from(f32::from_be_bytes(s.try_into().expect("4字节切片")));
            let num = serde_json::Number::from_f64(f)
                .map(Value::Number)
                .unwrap_or(Value::Null);
            Ok((num, cursor))
        }
        other => bail!("未知 MMDB 数据类型：{other}"),
    }
}

fn read_u8(bytes: &[u8], end: usize, cursor: &mut usize) -> Result<u8> {
    if *cursor >= end {
        bail!("MMDB 读取单字节越界");
    }
    let val = bytes[*cursor];
    *cursor += 1;
    Ok(val)
}

fn read_slice<'a>(bytes: &'a [u8], end: usize, cursor: &mut usize, len: usize) -> Result<&'a [u8]> {
    let next = cursor
        .checked_add(len)
        .ok_or_else(|| anyhow::anyhow!("MMDB 切片长度溢出"))?;
    if next > end {
        bail!("MMDB 读取切片越界：{next} > {end}");
    }
    let slice = &bytes[*cursor..next];
    *cursor = next;
    Ok(slice)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr};
    use std::path::PathBuf;

    fn encode_ctrl(type_num: usize, size: usize) -> Vec<u8> {
        let mut out = Vec::new();
        let (base_type, ext) = if type_num <= 7 {
            (type_num as u8, None)
        } else {
            (0u8, Some((type_num - 7) as u8))
        };
        if size < 29 {
            out.push((base_type << 5) | (size as u8));
            if let Some(ext_byte) = ext {
                out.push(ext_byte);
            }
        } else {
            out.push((base_type << 5) | 29);
            if let Some(ext_byte) = ext {
                out.push(ext_byte);
            }
            out.push((size - 29) as u8);
        }
        out
    }

    fn encode_str(s: &str) -> Vec<u8> {
        let mut out = encode_ctrl(2, s.len());
        out.extend_from_slice(s.as_bytes());
        out
    }

    fn encode_uint(type_num: usize, val: u64) -> Vec<u8> {
        let bytes = val.to_be_bytes();
        let first_nz = bytes.iter().position(|&b| b != 0).unwrap_or(bytes.len());
        let payload = &bytes[first_nz..];
        let mut out = encode_ctrl(type_num, payload.len());
        out.extend_from_slice(payload);
        out
    }

    /// 构造一个仅支持 IPv4（`ip_version=4`, `record_size=24`）的合法微型 MMDB 字节流：
    /// 仅匹配 `1.2.3.4` -> `country.iso_code = "HK"`（通过指针与 0 字节 Boolean 验证编码）。
    fn build_synthetic_ipv4_mmdb(target: Ipv4Addr, cc: &str) -> Vec<u8> {
        let bits = u32::from(target);
        // 32 个树节点（0..31），除 bit 31 外全部沿对应 bit 指向 node+1，其余方向指向 node_count=32（未命中）。
        let node_count = 32usize;
        let mut tree = Vec::with_capacity(node_count * 6);
        let data_offset = 16usize; // 第一条数据紧跟在 16 字节零分隔区之后
        let data_record = node_count + data_offset;
        for depth in 0..32 {
            let bit = ((bits >> (31 - depth)) & 1) as usize;
            let next = if depth == 31 { data_record } else { depth + 1 };
            let left = if bit == 0 { next } else { node_count };
            let right = if bit == 1 { next } else { node_count };
            tree.extend_from_slice(&[
                ((left >> 16) & 0xff) as u8,
                ((left >> 8) & 0xff) as u8,
                (left & 0xff) as u8,
                ((right >> 16) & 0xff) as u8,
                ((right >> 8) & 0xff) as u8,
                (right & 0xff) as u8,
            ]);
        }

        // Data section：先放一个可被指针引用的字符串 "HK"（偏移 0）
        let mut data = Vec::new();
        let cc_ptr_offset = data.len(); // 0
        data.extend_from_slice(&encode_str(cc));
        // 在偏移 `data_offset - 16` 不行，因为 data_record 直接指向 data[0]！
        // 所以把完整 record 放在 data[0] 处，内部用 Pointer 指向前面写好的键值或把字符串放前面但 node 指向 record_offset。
        let record_offset = data.len();
        data.extend_from_slice(&encode_ctrl(7, 2)); // Map(2)
        data.extend_from_slice(&encode_str("is_test"));
        data.extend_from_slice(&encode_ctrl(14, 1)); // Boolean(true), 0 payload bytes
        data.extend_from_slice(&encode_str("country"));
        data.extend_from_slice(&encode_ctrl(7, 1)); // Map(1)
        data.extend_from_slice(&encode_str("iso_code"));
        // Pointer type=1, size=0 (2-byte pointer) -> cc_ptr_offset
        data.push((1 << 5) | ((cc_ptr_offset >> 8) as u8 & 0x07));
        data.push((cc_ptr_offset & 0xff) as u8);

        // 重新构造第 31 个节点的记录值，使其指向 `record_offset`
        let real_record = node_count + DATA_SEPARATOR_BYTES + record_offset;
        let bit31 = (bits & 1) as usize;
        let left31 = if bit31 == 0 { real_record } else { node_count };
        let right31 = if bit31 == 1 { real_record } else { node_count };
        let last_off = 31 * 6;
        tree[last_off..last_off + 6].copy_from_slice(&[
            ((left31 >> 16) & 0xff) as u8,
            ((left31 >> 8) & 0xff) as u8,
            (left31 & 0xff) as u8,
            ((right31 >> 16) & 0xff) as u8,
            ((right31 >> 8) & 0xff) as u8,
            (right31 & 0xff) as u8,
        ]);

        // Metadata map
        let mut meta = Vec::new();
        meta.extend_from_slice(&encode_ctrl(7, 4));
        meta.extend_from_slice(&encode_str("binary_format_major_version"));
        meta.extend_from_slice(&encode_uint(5, 2));
        meta.extend_from_slice(&encode_str("node_count"));
        meta.extend_from_slice(&encode_uint(6, node_count as u64));
        meta.extend_from_slice(&encode_str("record_size"));
        meta.extend_from_slice(&encode_uint(5, 24));
        meta.extend_from_slice(&encode_str("ip_version"));
        meta.extend_from_slice(&encode_uint(5, 4));

        let mut out = Vec::new();
        out.extend_from_slice(&tree);
        out.extend_from_slice(&[0u8; DATA_SEPARATOR_BYTES]);
        out.extend_from_slice(&data);
        out.extend_from_slice(METADATA_MARKER);
        out.extend_from_slice(&meta);
        out
    }

    #[test]
    fn synthetic_mmdb_lookup_supports_ipv4_ipv4_mapped_v6_and_miss() {
        let bytes = build_synthetic_ipv4_mmdb(Ipv4Addr::new(1, 2, 3, 4), "hk");
        let db = CountryDb::from_bytes(bytes).expect("解析合成 MMDB");

        assert_eq!(
            db.lookup_country(IpAddr::V4(Ipv4Addr::new(1, 2, 3, 4)))
                .unwrap(),
            Some("HK".to_string())
        );
        assert_eq!(
            db.lookup_country(IpAddr::V6(Ipv4Addr::new(1, 2, 3, 4).to_ipv6_mapped()))
                .unwrap(),
            Some("HK".to_string())
        );
        assert_eq!(
            db.lookup_country(IpAddr::V4(Ipv4Addr::new(1, 2, 3, 5)))
                .unwrap(),
            None
        );
        assert_eq!(
            db.lookup_country(IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1)))
                .unwrap(),
            None
        );
    }

    #[test]
    fn corrupted_mmdb_and_cyclic_pointer_fail_safely() {
        assert!(CountryDb::from_bytes(b"not an mmdb".to_vec()).is_err());

        // 构造指向自身的环形指针数据记录
        let _node_count = 1usize;
        let tree = vec![0, 0, 17, 0, 0, 1]; // left -> data[0] (1 + 16 = 17), right -> miss
        let data = vec![1 << 5, 0]; // Pointer offset 0 -> self-loop
        let mut meta = Vec::new();
        meta.extend_from_slice(&encode_ctrl(7, 4));
        meta.extend_from_slice(&encode_str("binary_format_major_version"));
        meta.extend_from_slice(&encode_uint(5, 2));
        meta.extend_from_slice(&encode_str("node_count"));
        meta.extend_from_slice(&encode_uint(6, 1));
        meta.extend_from_slice(&encode_str("record_size"));
        meta.extend_from_slice(&encode_uint(5, 24));
        meta.extend_from_slice(&encode_str("ip_version"));
        meta.extend_from_slice(&encode_uint(5, 4));

        let mut bytes = Vec::new();
        bytes.extend_from_slice(&tree);
        bytes.extend_from_slice(&[0u8; DATA_SEPARATOR_BYTES]);
        bytes.extend_from_slice(&data);
        bytes.extend_from_slice(METADATA_MARKER);
        bytes.extend_from_slice(&meta);

        let db = CountryDb::from_bytes(bytes).expect("元数据合法应加载");
        let err = db
            .lookup_country(IpAddr::V4(Ipv4Addr::new(0, 0, 0, 0)))
            .expect_err("环形指针必须终止并报错");
        assert!(err.to_string().contains("环形指针"), "{err}");
    }

    #[test]
    fn workspace_real_country_mmdb_parses_if_present() {
        let mmdb_path = std::env::var_os("CNODES_TEST_COUNTRY_MMDB")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../coretest/Country.mmdb")
            });
        if !mmdb_path.is_file() {
            return;
        }
        let db = CountryDb::open(&mmdb_path).expect("应能打开工作区 Country.mmdb");
        // 标准国家 IP 应返回 2 字母 ISO 国家码；MetaCubeX 等增强库中 1.1.1.1/8.8.8.8
        // 可能标注为 CLOUDFLARE/GOOGLE（非 2 字母国家码会被过滤为 None，不应报错）。
        for ip in ["114.114.114.114", "223.5.5.5"] {
            let cc = db
                .lookup_country(ip.parse().unwrap())
                .expect("查询应成功")
                .unwrap_or_else(|| panic!("{ip} 应返回国家代码"));
            assert_eq!(cc.len(), 2, "{ip} -> {cc}");
            assert!(cc.bytes().all(|b| b.is_ascii_uppercase()));
        }
        for ip in ["1.1.1.1", "8.8.8.8", "2001:4860:4860::8888"] {
            let res = db
                .lookup_country(ip.parse().unwrap())
                .expect("特殊标签 IP 查询也不应报错");
            if let Some(cc) = res {
                assert_eq!(cc.len(), 2);
            }
        }
    }
}
