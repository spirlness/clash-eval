//! 只读 MaxMind DB (`Country.mmdb`) 国家库查询。
//!
//! 基于 `maxminddb` 读取 MMDB v2.0 文件，供 `geo` 模块离线内存查询 IP 所属
//! 国家/地区，避免向外部 HTTP 服务明文批量发送节点 IP。

use std::net::IpAddr;
use std::path::Path;

use anyhow::{Context, Result};
use maxminddb::{LookupResult, MaxMindDbError, PathElement, Reader};

/// 内存中的只读 MMDB 国家数据库。
#[derive(Debug)]
pub struct CountryDb {
    reader: Reader<Vec<u8>>,
}

impl CountryDb {
    /// 从磁盘读取并校验 MMDB 文件。
    pub fn open(path: &Path) -> Result<Self> {
        let bytes = std::fs::read(path)
            .with_context(|| format!("读取 MMDB 文件失败：{}", path.display()))?;
        Self::from_bytes(bytes).with_context(|| format!("解析 MMDB 文件失败：{}", path.display()))
    }

    /// 从内存字节解析并校验 MMDB v2.0 数据库。
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self> {
        Ok(Self {
            reader: Reader::from_source(bytes)?,
        })
    }

    /// 查询单个 IP 的 ISO 3166-1 两位国家/地区代码（大写）。
    pub fn lookup_country(&self, ip: IpAddr) -> Result<Option<String>> {
        let addr = match ip {
            // IPv4-mapped IPv6 先归一成 IPv4，IPv4 库与 IPv6 库都按 IPv4 查。
            IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
            IpAddr::V4(v4) => IpAddr::V4(v4),
        };
        let record = match self.reader.lookup(addr) {
            Ok(record) => record,
            // IPv4 库不接受 IPv6 查询，按未命中处理。
            Err(MaxMindDbError::InvalidInput { .. }) => return Ok(None),
            Err(err) => return Err(err).context("查询 MMDB 失败"),
        };
        if !record.has_data() {
            return Ok(None);
        }

        let nested = [
            maxminddb::path!["country", "iso_code"],
            maxminddb::path!["registered_country", "iso_code"],
            maxminddb::path!["represented_country", "iso_code"],
        ];
        for path in &nested {
            if let Some(code) = country_code_at(&record, path)? {
                return Ok(Some(code));
            }
        }
        if let Some(code) = country_code_at(&record, &maxminddb::path!["iso_code"])? {
            return Ok(Some(code));
        }
        // 记录本身就是字符串（只存国家码的精简库）。
        if let Some(code) = country_code_at(&record, &[])? {
            return Ok(Some(code));
        }
        Ok(None)
    }
}

/// 按路径取候选国家码。
///
/// 路径不存在或形状不符（不是映射、值不是字符串）时返回 `None`，由调用方继续
/// 尝试下一个候选；库结构损坏等真正的错误原样上抛。
fn country_code_at<S: AsRef<[u8]>>(
    record: &LookupResult<'_, S>,
    path: &[PathElement<'_>],
) -> Result<Option<String>> {
    match record.decode_path::<&str>(path) {
        Ok(code) => Ok(code.and_then(normalize_country_code)),
        Err(MaxMindDbError::Decoding { .. }) => Ok(None),
        Err(err) => Err(err).context("解码 MMDB 记录失败"),
    }
}

/// 只接受恰好两位 ASCII 字母的国家码（去空白并转大写），其余标签（如 `CLOUDFLARE`）视为无效。
fn normalize_country_code(code: &str) -> Option<String> {
    let normalized = code.trim().to_ascii_uppercase();
    if normalized.len() == 2 && normalized.bytes().all(|b| b.is_ascii_alphabetic()) {
        Some(normalized)
    } else {
        None
    }
}

#[doc(hidden)]
pub mod testing {
    //! 测试夹具：手工编码满足 `maxminddb` 元数据校验的微型 MMDB 字节流。

    use std::net::Ipv4Addr;

    /// 元数据起始标记。
    const METADATA_MARKER: &[u8] = b"\xab\xcd\xefMaxMind.com";
    /// 搜索树与数据区之间的零分隔区长度。
    const DATA_SEPARATOR_BYTES: usize = 16;
    /// 一条 `/32` 路径正好消耗 32 位，因此逐位建 32 个节点。
    #[cfg(test)]
    pub(crate) const PATH_NODE_COUNT: usize = 32;
    #[cfg(not(test))]
    const PATH_NODE_COUNT: usize = 32;

    /// 控制字节（类型 + 长度）；类型号大于 7 时追加扩展字节。
    fn encode_ctrl(type_num: usize, size: usize) -> Vec<u8> {
        let (base_type, extended) = if type_num <= 7 {
            (type_num as u8, None)
        } else {
            (0u8, Some((type_num - 7) as u8))
        };
        let mut out = Vec::new();
        if size < 29 {
            out.push((base_type << 5) | size as u8);
            if let Some(byte) = extended {
                out.push(byte);
            }
        } else {
            out.push((base_type << 5) | 29);
            if let Some(byte) = extended {
                out.push(byte);
            }
            out.push((size - 29) as u8);
        }
        out
    }

    /// 去掉前导零的大端无符号整数。
    fn encode_uint(type_num: usize, value: u64) -> Vec<u8> {
        let bytes = value.to_be_bytes();
        let first_nz = bytes.iter().position(|&b| b != 0).unwrap_or(bytes.len());
        let mut out = encode_ctrl(type_num, bytes.len() - first_nz);
        out.extend_from_slice(&bytes[first_nz..]);
        out
    }

    pub(crate) fn encode_str(value: &str) -> Vec<u8> {
        let mut out = encode_ctrl(2, value.len());
        out.extend_from_slice(value.as_bytes());
        out
    }

    /// Boolean 没有负载字节，值直接写进长度字段。
    #[cfg(test)]
    pub(crate) fn encode_bool(value: bool) -> Vec<u8> {
        encode_ctrl(14, usize::from(value))
    }

    pub(crate) fn encode_map(entries: &[(&str, Vec<u8>)]) -> Vec<u8> {
        let mut out = encode_ctrl(7, entries.len());
        for (key, value) in entries {
            out.extend_from_slice(&encode_str(key));
            out.extend_from_slice(value);
        }
        out
    }

    /// 1 字节负载的指针（目标偏移必须小于 2048）。
    #[cfg(test)]
    pub(crate) fn encode_pointer(target: usize) -> Vec<u8> {
        assert!(target < 2048, "测试指针只覆盖 1 字节负载形式");
        vec![
            (1 << 5) | ((target >> 8) as u8 & 0x07),
            (target & 0xff) as u8,
        ]
    }

    /// 搜索树记录指向数据区 `data_offset` 时应写入的指针值。
    pub(crate) fn record_pointer(node_count: usize, data_offset: usize) -> usize {
        node_count + DATA_SEPARATOR_BYTES + data_offset
    }

    /// 24 位记录的 IPv4 搜索树：只有 `target` 沿位路径走到 `pointer`，
    /// 其余记录都指向 `PATH_NODE_COUNT`（未命中）。
    pub(crate) fn ipv4_tree(target: Ipv4Addr, pointer: usize) -> Vec<u8> {
        let bits = u32::from(target);
        let mut tree = Vec::with_capacity(PATH_NODE_COUNT * 6);
        for depth in 0..PATH_NODE_COUNT {
            let bit = (bits >> (31 - depth)) & 1;
            let next = if depth + 1 == PATH_NODE_COUNT {
                pointer
            } else {
                depth + 1
            };
            let (left, right) = if bit == 0 {
                (next, PATH_NODE_COUNT)
            } else {
                (PATH_NODE_COUNT, next)
            };
            for record in [left, right] {
                // 24 位记录：只取 32 位大端的低三字节。
                let bytes = u32::try_from(record)
                    .expect("测试记录值必须落在 24 位内")
                    .to_be_bytes();
                tree.extend_from_slice(&bytes[1..]);
            }
        }
        tree
    }

    /// 搜索树 + 分隔区 + 数据区 + 元数据标记 + 元数据。
    pub(crate) fn assemble(tree: &[u8], data: &[u8], node_count: usize) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(tree);
        out.extend_from_slice(&[0u8; DATA_SEPARATOR_BYTES]);
        out.extend_from_slice(data);
        out.extend_from_slice(METADATA_MARKER);
        out.extend_from_slice(&metadata(node_count));
        out
    }

    /// IPv4、`record_size=24` 的元数据；`maxminddb` 要求这些字段全部存在且数值类型精确。
    fn metadata(node_count: usize) -> Vec<u8> {
        encode_map(&[
            ("binary_format_major_version", encode_uint(5, 2)),
            ("binary_format_minor_version", encode_uint(5, 0)),
            ("build_epoch", encode_uint(9, 1_700_000_000)),
            ("database_type", encode_str("GeoLite2-Country")),
            (
                "description",
                encode_map(&[("en", encode_str("synthetic test database"))]),
            ),
            ("ip_version", encode_uint(5, 4)),
            ("node_count", encode_uint(6, node_count as u64)),
            ("record_size", encode_uint(5, 24)),
        ])
    }

    /// 仅用于「文件是否合法」判定的最小库：单节点、两个记录都未命中、数据区为空。
    pub fn minimal_database() -> Vec<u8> {
        assemble(&[0, 0, 1, 0, 0, 1], &[], 1)
    }

    /// 仅匹配单个 IPv4 地址并返回指定 `country.iso_code` 的最小合法库。
    pub fn single_ipv4_country_database(target: Ipv4Addr, country: &str) -> Vec<u8> {
        let data = encode_map(&[("country", encode_map(&[("iso_code", encode_str(country))]))]);
        let ptr = record_pointer(PATH_NODE_COUNT, 0);
        let tree = ipv4_tree(target, ptr);
        assemble(&tree, &data, PATH_NODE_COUNT)
    }
}

#[cfg(test)]
mod tests {
    use super::testing::{
        assemble, encode_bool, encode_map, encode_pointer, encode_str, ipv4_tree, record_pointer,
        PATH_NODE_COUNT,
    };
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr};
    use std::path::PathBuf;

    const TARGET: Ipv4Addr = Ipv4Addr::new(1, 2, 3, 4);

    /// 仅 `TARGET` 命中的库：`country.iso_code` 通过指针指向共享字符串，
    /// 并带一个 0 字节负载的 Boolean 以覆盖扩展类型编码。
    fn pointer_record_db(cc: &str) -> CountryDb {
        let mut data = Vec::new();
        let cc_offset = data.len();
        data.extend_from_slice(&encode_str(cc));
        let record_offset = data.len();
        data.extend_from_slice(&encode_map(&[
            ("is_test", encode_bool(true)),
            (
                "country",
                encode_map(&[("iso_code", encode_pointer(cc_offset))]),
            ),
        ]));
        let tree = ipv4_tree(TARGET, record_pointer(PATH_NODE_COUNT, record_offset));
        CountryDb::from_bytes(assemble(&tree, &data, PATH_NODE_COUNT)).expect("解析合成 MMDB")
    }

    /// 仅 `TARGET` 命中、记录体就是 `record` 的库。
    fn single_record_db(record: &[u8]) -> CountryDb {
        let tree = ipv4_tree(TARGET, record_pointer(PATH_NODE_COUNT, 0));
        CountryDb::from_bytes(assemble(&tree, record, PATH_NODE_COUNT)).expect("解析合成 MMDB")
    }

    fn iso(code: &str) -> Vec<u8> {
        encode_map(&[("iso_code", encode_str(code))])
    }

    #[test]
    fn synthetic_mmdb_lookup_supports_ipv4_ipv4_mapped_v6_and_miss() {
        let db = pointer_record_db("hk");

        assert_eq!(
            db.lookup_country(IpAddr::V4(TARGET)).unwrap(),
            Some("HK".to_string())
        );
        assert_eq!(
            db.lookup_country(IpAddr::V6(TARGET.to_ipv6_mapped()))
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
    fn country_code_falls_through_to_first_valid_two_letter_candidate() {
        let ip = IpAddr::V4(TARGET);

        // 非 2 字母标签（如 CLOUDFLARE）被过滤后继续尝试下一个候选；命中值去空白并转大写。
        let db = single_record_db(&encode_map(&[
            ("country", iso("CLOUDFLARE")),
            ("registered_country", iso(" us ")),
            ("represented_country", iso("JP")),
        ]));
        assert_eq!(db.lookup_country(ip).unwrap(), Some("US".to_string()));

        // `country` 不是映射时跳过，不影响后续候选。
        let db = single_record_db(&encode_map(&[
            ("country", encode_str("HK")),
            ("represented_country", iso("jp")),
        ]));
        assert_eq!(db.lookup_country(ip).unwrap(), Some("JP".to_string()));

        // 顶层 `iso_code` 与「记录本身是字符串」两种回退。
        let db = single_record_db(&encode_map(&[("iso_code", encode_str("de"))]));
        assert_eq!(db.lookup_country(ip).unwrap(), Some("DE".to_string()));
        let db = single_record_db(&encode_str("sg"));
        assert_eq!(db.lookup_country(ip).unwrap(), Some("SG".to_string()));

        // 没有任何 2 字母候选时返回 None 而不是报错。
        let db = single_record_db(&encode_map(&[("country", iso("CLOUDFLARE"))]));
        assert_eq!(db.lookup_country(ip).unwrap(), None);
    }

    #[test]
    fn corrupted_mmdb_and_cyclic_pointer_fail_safely() {
        assert!(CountryDb::from_bytes(b"not an mmdb".to_vec()).is_err());

        // 记录是指向自身的指针：必须报错终止，不 panic 也不无限递归。
        let tree = [0u8, 0, 17, 0, 0, 1]; // 左记录 -> 数据区偏移 0，右记录 -> 未命中
        let data = [1u8 << 5, 0];
        let db = CountryDb::from_bytes(assemble(&tree, &data, 1)).expect("元数据合法应加载");
        db.lookup_country(IpAddr::V4(Ipv4Addr::UNSPECIFIED))
            .expect_err("指向自身的指针必须报错");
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
