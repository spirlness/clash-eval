use super::*;
/// UDP 传输协议：没有 TCP 握手，固定进入验证样本。
const UDP_TYPES: [&str; 2] = ["hysteria2", "tuic"];

/// 缺 `_best` 时的排序/阈值默认值（与 Python `p.get("_best", 99999)` 一致）。
const UNMEASURED_MS: f64 = 99999.0;

// ---------------------------------------------------------------------------
// 抽样
// ---------------------------------------------------------------------------

/// 按地区/UDP/最快样本抽样。
///
/// 顺序与 Python 一致：先取 `_exit ∈ want` 且 `_best ≤ verify.max_ms` 的节点
/// （扫描顺序），再取 UDP 协议节点（扫描顺序），最后按 `_best` 取
/// `verify.top_extra` 条最快样本；全程按连接身份去重，`limit` 非零时截断。
pub fn select(cfg: &Config, scan: &[Node], limit: usize) -> Vec<Node> {
    let mut want: HashSet<String> = HashSet::new();
    for key in ["pc.regions", "phone.regions", "phone.extra_regions"] {
        want.extend(cfg.get_string_list(key));
    }
    let max_ms = cfg.get_i64("verify.max_ms", 4000) as f64;
    let top_extra = cfg.get_i64("verify.top_extra", 14);

    let mut sel: Vec<Node> = Vec::new();
    let mut seen = HashSet::new();

    for node in scan {
        let wanted = util::nstr(node, "_exit")
            .map(|cc| want.contains(cc))
            .unwrap_or(false);
        if wanted && util::nf64_or(node, "_best", UNMEASURED_MS) <= max_ms {
            add_unique(&mut sel, &mut seen, node);
        }
    }
    for node in scan {
        if util::nstr(node, "type").is_some_and(|kind| UDP_TYPES.contains(&kind)) {
            add_unique(&mut sel, &mut seen, node);
        }
    }

    let mut ranked: Vec<&Node> = scan.iter().collect();
    ranked.sort_by(|a, b| {
        util::nf64_or(a, "_best", UNMEASURED_MS).total_cmp(&util::nf64_or(
            b,
            "_best",
            UNMEASURED_MS,
        ))
    });
    // Python `sorted(scan, key=...)[: int(top_extra)]`：负值表示「除最慢 N 条
    // 外全部」（切片 `[:-N]`），与 Python 保持一致。
    let take = if top_extra >= 0 {
        top_extra as usize
    } else {
        ranked
            .len()
            .saturating_sub(top_extra.unsigned_abs() as usize)
    };
    for node in ranked.into_iter().take(take) {
        add_unique(&mut sel, &mut seen, node);
    }

    if limit > 0 {
        sel.truncate(limit);
    }
    sel
}

/// 相同端点的不同配置必须各自验证。
fn add_unique(sel: &mut Vec<Node>, seen: &mut HashSet<String>, node: &Node) {
    let key = util::identity_key(node);
    if seen.insert(key) {
        sel.push(node.clone());
    }
}
